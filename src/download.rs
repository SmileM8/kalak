//! Chapter downloads.
//!
//! Pages are written into a staging folder next to the final target
//! (`<chapter>.parts/`). Because each page is its own file, a download that was
//! interrupted — by a network error, the app closing, or a cancel — resumes by
//! skipping the pages already on disk instead of re-fetching the whole chapter.
//! The `.cbz` (or the final folder) only appears once every page is present.

use crate::api::Api;
use crate::store::{self, LocalChapter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
pub struct DownloadRequest {
    pub manga_id: i64,
    /// Explicit page URLs (native scraper). Empty means "ask the backend".
    pub pages: Vec<String>,
    /// Referer required by some image CDNs.
    pub referer: Option<String>,
    pub title: String,
    pub source_name: String,
    pub chapter_id: i64,
    pub chapter_name: String,
    pub chapter_number: f32,
    pub as_cbz: bool,
}

pub enum DlEvent {
    Progress { done: usize, total: usize },
    Paused,
    Cancelled,
    Done(LocalChapter),
    Failed(String),
}

/// Why an in-flight download stopped before completion. A paused download can
/// be resumed from its staged pages; a cancelled one is finished from the
/// caller's point of view until the user starts it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    Paused,
    Cancelled,
}

/// Shared pause/cancel switches for one chapter download attempt. The task
/// polls these while waiting on the network, so pausing or stopping does not
/// have to wait for a slow request to finish.
#[derive(Clone)]
pub struct DownloadControl {
    pause: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

impl Default for DownloadControl {
    fn default() -> Self {
        Self::new()
    }
}

impl DownloadControl {
    pub fn new() -> Self {
        Self {
            pause: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn pause(&self) {
        self.pause.store(true, Ordering::Relaxed);
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Clear both switches before starting a fresh attempt for the same job.
    pub fn reset(&self) {
        self.pause.store(false, Ordering::Relaxed);
        self.cancel.store(false, Ordering::Relaxed);
    }

    pub fn stop_reason(&self) -> Option<StopReason> {
        if self.cancel.load(Ordering::Relaxed) {
            Some(StopReason::Cancelled)
        } else if self.pause.load(Ordering::Relaxed) {
            Some(StopReason::Paused)
        } else {
            None
        }
    }

    /// Resolves as soon as either switch is set. Short sleeps keep the check
    /// cheap while still noticing a click almost immediately.
    pub async fn stopped(&self) -> StopReason {
        loop {
            if let Some(reason) = self.stop_reason() {
                return reason;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
}

enum DownloadError {
    Stopped(StopReason),
    Failed(String),
}

impl From<String> for DownloadError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for DownloadError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_string())
    }
}

fn check_stop(control: &DownloadControl) -> Result<(), DownloadError> {
    match control.stop_reason() {
        Some(reason) => Err(DownloadError::Stopped(reason)),
        None => Ok(()),
    }
}

fn extension_for(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "png",
        "webp" => "webp",
        "gif" => "gif",
        "avif" => "avif",
        _ => "jpg",
    }
}

fn page_file_name(index: usize, url: &str) -> String {
    format!("{:04}.{}", index + 1, extension_for(url))
}

/// Where partial pages live while a chapter is downloading.
pub fn staging_dir(req: &DownloadRequest) -> PathBuf {
    let base = store::manga_dir(&req.source_name, &req.title, req.manga_id);
    base.join(format!("{}.parts", store::sanitize(&req.chapter_name, 80)))
}

/// Number of pages already fetched (used for progress and resume checks).
pub fn staged_pages(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| {
                    e.path().is_file()
                        && e.file_name()
                            .to_str()
                            .map(crate::cbz::is_image_name)
                            .unwrap_or(false)
                        && e.metadata().map(|m| m.len() > 0).unwrap_or(false)
                })
                .count()
        })
        .unwrap_or(0)
}

pub async fn run(
    api: Api,
    native: crate::native::NativeHttp,
    req: DownloadRequest,
    control: DownloadControl,
    on: impl Fn(DlEvent) + Send + Sync + 'static,
) {
    let result = download_inner(&api, &native, &req, &control, &on).await;
    match result {
        Ok(ch) => on(DlEvent::Done(ch)),
        Err(DownloadError::Stopped(StopReason::Paused)) => on(DlEvent::Paused),
        Err(DownloadError::Stopped(StopReason::Cancelled)) => on(DlEvent::Cancelled),
        Err(DownloadError::Failed(message)) => match control.stop_reason() {
            Some(StopReason::Paused) => on(DlEvent::Paused),
            Some(StopReason::Cancelled) => on(DlEvent::Cancelled),
            None => on(DlEvent::Failed(message)),
        },
    }
}

async fn fetch_page(
    api: &Api,
    native: &crate::native::NativeHttp,
    url: &str,
    referer: Option<&str>,
    control: &DownloadControl,
) -> Result<Vec<u8>, DownloadError> {
    check_stop(control)?;
    // Pages already fetched while reading live in the persistent page cache.
    // Reuse them so a chapter that was read completely downloads from disk
    // without re-downloading a single image. Partially read chapters only hit
    // the network for the pages that are still missing.
    if let Some(bytes) = crate::page_cache::read_url(url).await {
        return Ok(bytes);
    }
    let mut last = String::from("page fetch failed");
    for attempt in 0..3u32 {
        if attempt > 0 {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(400u64 << attempt)) => {}
                reason = control.stopped() => return Err(DownloadError::Stopped(reason)),
            }
        }
        check_stop(control)?;
        let fetched = if let Some(r) = referer {
            tokio::select! {
                result = native.get_bytes(url, Some(r)) => result,
                reason = control.stopped() => return Err(DownloadError::Stopped(reason)),
            }
        } else {
            tokio::select! {
                result = api.fetch_bytes(url) => result,
                reason = control.stopped() => return Err(DownloadError::Stopped(reason)),
            }
        };
        match fetched {
            Ok(b) if !b.is_empty() => {
                check_stop(control)?;
                // Validate by decoding: a 200 HTML error page or truncated
                // body must never be packed into a chapter or cached.
                if image::load_from_memory(&b).is_ok() {
                    let _ = crate::page_cache::store_url(url, &b).await;
                    return Ok(b);
                }
                last = "the server returned invalid image data".to_string();
            }
            Ok(_) => last = "page came back empty".to_string(),
            Err(e) => last = e,
        }
    }
    // A pause/stop may arrive while the last attempt is failing. Never turn
    // that into a scary "download failed" toast after the user asked to stop.
    check_stop(control)?;
    Err(DownloadError::Failed(last))
}

async fn download_inner(
    api: &Api,
    native: &crate::native::NativeHttp,
    req: &DownloadRequest,
    control: &DownloadControl,
    on: &impl Fn(DlEvent),
) -> Result<LocalChapter, DownloadError> {
    check_stop(control)?;
    let pages = if req.pages.is_empty() {
        tokio::select! {
            result = api.chapter_pages(req.chapter_id) => result?,
            reason = control.stopped() => return Err(DownloadError::Stopped(reason)),
        }
    } else {
        req.pages.clone()
    };
    let total = pages.len();
    let staging = staging_dir(req);
    std::fs::create_dir_all(&staging).map_err(|e| format!("cannot create staging dir: {e}"))?;

    let mut done = staged_pages(&staging);
    on(DlEvent::Progress { done, total });

    for (i, url) in pages.iter().enumerate() {
        check_stop(control)?;
        let page = staging.join(page_file_name(i, url));
            // Resume: only trust a staged page that is non-empty *and* still
            // decodes as an image. A crash mid-write leaves a truncated file
            // that must be fetched again instead of being packed.
            if let Ok(existing) = std::fs::read(&page) {
                if !existing.is_empty() && image::load_from_memory(&existing).is_ok() {
                    continue;
                }
                let _ = std::fs::remove_file(&page);
            }
            let bytes = fetch_page(api, native, url, req.referer.as_deref(), control).await?;
            check_stop(control)?;
            // Atomic per-page write: a crash cannot leave a half-written file
            // under the final page name (and stray .part files are ignored).
            let tmp = staging.join(format!(".page-{}.part", i + 1));
            if let Err(e) = std::fs::write(&tmp, &bytes) {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("write failed: {e}").into());
            }
            std::fs::rename(&tmp, &page).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("write failed: {e}")
            })?;
        done = done.max(i + 1);
        on(DlEvent::Progress {
            done: done.min(total),
            total,
        });
    }

    check_stop(control)?;

    let target = store::chapter_target(
        &req.source_name,
        &req.title,
        req.manga_id,
        &req.chapter_name,
        req.as_cbz,
    );

    if req.as_cbz {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let tmp = crate::net::part_path(&target);
        let mut writer =
            crate::cbz::CbzWriter::create(&tmp).map_err(|e| format!("cannot create cbz: {e}"))?;
        // Pack exactly the current page set in index order, never leftovers
        // from a previous URL extension, fewer pages, or stray temp files.
        let mut files: Vec<PathBuf> = (0..total)
            .map(|i| staging.join(page_file_name(i, &pages[i])))
            .filter(|p| p.is_file())
            .collect();
        if files.len() != total {
            return Err(format!(
                "chapter is incomplete ({} of {total} pages)",
                files.len()
            )
            .into());
        }
        files.sort_by(|a, b| {
            let an = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let bn = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
            crate::cbz::natural_cmp(an, bn)
        });
        for f in &files {
            let name = f
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("page.jpg")
                .to_string();
            writer
                .add_file(&name, f)
                .map_err(|e| format!("packing page failed: {e}"))?;
        }
        let written = writer.len();
        writer.finish().map_err(|e| format!("cbz finish failed: {e}"))?;
        if target.exists() {
            let _ = std::fs::remove_file(&target);
        }
        std::fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(&staging);
        return Ok(LocalChapter {
            id: req.chapter_id,
            name: req.chapter_name.clone(),
            number: req.chapter_number,
            path: store::relative_to_root(&target),
            is_cbz: true,
            pages: written,
        });
    }

    if target.exists() {
        let _ = std::fs::remove_dir_all(&target);
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&staging, &target).map_err(|e| format!("cannot finalise chapter: {e}"))?;

    Ok(LocalChapter {
        id: req.chapter_id,
        name: req.chapter_name.clone(),
        number: req.chapter_number,
        path: store::relative_to_root(&target),
        is_cbz: false,
        pages: total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_names_sort_naturally() {
        let names: Vec<String> = (0..12).map(|i| page_file_name(i, "https://x/p.jpg")).collect();
        let mut shuffled = names.clone();
        shuffled.reverse();
        shuffled.sort_by(|a, b| crate::cbz::natural_cmp(a, b));
        assert_eq!(shuffled, names);
    }

    #[test]
    fn staging_dir_is_inside_the_manga_folder() {
        let req = DownloadRequest {
            manga_id: 42,
            pages: Vec::new(),
            referer: None,
            title: "Some: Manga".into(),
            source_name: "Src".into(),
            chapter_id: 1,
            chapter_name: "Ch 1".into(),
            chapter_number: 1.0,
            as_cbz: true,
        };
        let d = staging_dir(&req);
        let s = d.to_string_lossy().replace('\\', "/");
        assert!(s.contains("library/Src/Some_ Manga [42]/Ch 1.parts"), "{s}");
    }

    #[tokio::test]
    async fn pause_and_cancel_signals_are_distinct_resettable_and_wake_waiters() {
        let control = DownloadControl::new();
        assert_eq!(control.stop_reason(), None);

        let signalling = control.clone();
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            signalling.pause();
        });
        let reason = tokio::time::timeout(Duration::from_secs(1), control.stopped())
            .await
            .expect("pause should wake the waiting download");
        assert_eq!(reason, StopReason::Paused);
        task.await.unwrap();

        // Cancel wins over pause so Stop works while a Pausing request is
        // still being acknowledged.
        control.cancel();
        assert_eq!(control.stop_reason(), Some(StopReason::Cancelled));
        control.reset();
        assert_eq!(control.stop_reason(), None);
    }

    #[tokio::test]
    async fn stopped_attempts_return_events_without_touching_network_or_disk() {
        let request = || DownloadRequest {
            manga_id: 42,
            pages: vec!["http://127.0.0.1:9/never-fetched.png".into()],
            referer: None,
            title: "Never Written".into(),
            source_name: "test".into(),
            chapter_id: 9,
            chapter_name: "Chapter 9".into(),
            chapter_number: 9.0,
            as_cbz: true,
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let pause = DownloadControl::new();
        pause.pause();
        let tx_pause = tx.clone();
        run(
            Api::new("http://127.0.0.1:9"),
            crate::native::NativeHttp::new(),
            request(),
            pause,
            move |event| {
                if matches!(event, DlEvent::Paused) {
                    let _ = tx_pause.send(StopReason::Paused);
                }
            },
        )
        .await;
        assert_eq!(rx.try_recv().ok(), Some(StopReason::Paused));

        let cancel = DownloadControl::new();
        cancel.cancel();
        run(
            Api::new("http://127.0.0.1:9"),
            crate::native::NativeHttp::new(),
            request(),
            cancel,
            move |event| {
                if matches!(event, DlEvent::Cancelled) {
                    let _ = tx.send(StopReason::Cancelled);
                }
            },
        )
        .await;
        assert_eq!(rx.try_recv().ok(), Some(StopReason::Cancelled));
    }

    /// End-to-end proof of the cache-reuse requirement. Run in an isolated
    /// home so it never touches the real library:
    /// `KALAK_HOME=<temp dir> cargo test --offline download_reuses_cached_pages -- --ignored`.
    /// The page URLs point at an unreachable port: the download can only
    /// succeed by reading the bytes the reader cached.
    #[tokio::test]
    #[ignore]
    async fn download_reuses_cached_pages_without_network() {
        let home = std::env::var_os("KALAK_HOME")
            .map(PathBuf::from)
            .expect("set KALAK_HOME to a throw-away directory for this test");
        assert!(
            home.to_string_lossy().to_ascii_lowercase().contains("kalak-cachetest"),
            "refusing to run outside a throw-away kalak-cachetest home"
        );
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();

        // Two valid PNG pages stored in the persistent page cache under URLs
        // that cannot be fetched (port 9 is discard/closed).
        let urls = [
            "http://127.0.0.1:9/chapter-1/01.png",
            "http://127.0.0.1:9/chapter-1/02.png",
        ];
        for (i, url) in urls.iter().enumerate() {
            let mut img = image::RgbaImage::new(4, 4);
            img.put_pixel(i as u32, 0, image::Rgba([255, 0, 0, 255]));
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            crate::page_cache::store_url(url, out.get_ref()).await.unwrap();
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let req = DownloadRequest {
            manga_id: 77,
            pages: urls.iter().map(|u| u.to_string()).collect(),
            referer: None,
            title: "Cached Test".into(),
            source_name: "CacheTest".into(),
            chapter_id: 5,
            chapter_name: "Chapter 1".into(),
            chapter_number: 1.0,
            as_cbz: true,
        };
        let api = Api::new("http://127.0.0.1:9");
        let native = crate::native::NativeHttp::new();
        let control = DownloadControl::new();
        let tx2 = tx.clone();
        let started = std::time::Instant::now();
        crate::download::run(api, native, req, control, move |ev| match ev {
            DlEvent::Done(ch) => {
                let _ = tx2.send(Ok(ch));
            }
            DlEvent::Failed(e) => {
                let _ = tx2.send(Err(e));
            }
            DlEvent::Progress { .. } | DlEvent::Paused | DlEvent::Cancelled => {}
        })
        .await;
        let result = rx.recv_timeout(std::time::Duration::from_secs(10));
        let elapsed = started.elapsed();
        match result {
            Ok(Ok(ch)) => {
                assert_eq!(ch.pages, 2);
                assert!(elapsed < std::time::Duration::from_secs(5), "took {elapsed:?}");
                let abs = home.join(&ch.path);
                assert!(abs.is_file(), "cbz should exist at {abs:?}");
                let archive = crate::cbz::CbzArchive::open(&abs).unwrap();
                assert_eq!(archive.page_count(), 2);
                for i in 0..2 {
                    let bytes = archive.read_page(i).unwrap();
                    assert!(image::load_from_memory(&bytes).is_ok());
                }
            }
            other => panic!("cached download should succeed without network: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
