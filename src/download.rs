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
    Done(LocalChapter),
    Failed(String),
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
    cancel: Arc<AtomicBool>,
    on: impl Fn(DlEvent) + Send + Sync + 'static,
) {
    let result = download_inner(&api, &native, &req, &cancel, &on).await;
    match result {
        Ok(ch) => on(DlEvent::Done(ch)),
        Err(e) => on(DlEvent::Failed(e)),
    }
}

async fn fetch_page(
    api: &Api,
    native: &crate::native::NativeHttp,
    url: &str,
    referer: Option<&str>,
) -> Result<Vec<u8>, String> {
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
            tokio::time::sleep(std::time::Duration::from_millis(400u64 << attempt)).await;
        }
        let fetched = match referer {
            Some(r) => native.get_bytes(url, Some(r)).await,
            None => api.fetch_bytes(url).await,
        };
        match fetched {
            Ok(b) if !b.is_empty() => {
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
    Err(last)
}

async fn download_inner(
    api: &Api,
    native: &crate::native::NativeHttp,
    req: &DownloadRequest,
    cancel: &Arc<AtomicBool>,
    on: &impl Fn(DlEvent),
) -> Result<LocalChapter, String> {
    let pages = if req.pages.is_empty() {
        api.chapter_pages(req.chapter_id).await?
    } else {
        req.pages.clone()
    };
    let total = pages.len();
    let staging = staging_dir(req);
    std::fs::create_dir_all(&staging).map_err(|e| format!("cannot create staging dir: {e}"))?;

    let mut done = staged_pages(&staging);
    on(DlEvent::Progress { done, total });

    for (i, url) in pages.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled — press Download again to resume".to_string());
        }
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
            let bytes = fetch_page(api, native, url, req.referer.as_deref()).await?;
            // Atomic per-page write: a crash cannot leave a half-written file
            // under the final page name (and stray .part files are ignored).
            let tmp = staging.join(format!(".page-{}.part", i + 1));
            if let Err(e) = std::fs::write(&tmp, &bytes) {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("write failed: {e}"));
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

    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled — press Download again to resume".to_string());
    }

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
            ));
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
        let cancel = Arc::new(AtomicBool::new(false));
        let tx2 = tx.clone();
        let started = std::time::Instant::now();
        crate::download::run(api, native, req, cancel, move |ev| match ev {
            DlEvent::Done(ch) => {
                let _ = tx2.send(Ok(ch));
            }
            DlEvent::Failed(e) => {
                let _ = tx2.send(Err(e));
            }
            DlEvent::Progress { .. } => {}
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
