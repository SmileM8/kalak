//! Persistent cache for online chapter page bytes.
//!
//! Reading a chapter fills `cache/pages` with the original image bytes. Opening
//! the chapter again (even after restarting kalak) decodes from disk instead of
//! hitting the network, and a later Download copies already-read pages straight
//! out of this cache. A fully read chapter therefore downloads without fetching
//! a single image again.
//!
//! Files are content-addressed by a hash of the page URL, written atomically,
//! and kept under a byte budget (oldest pages are pruned first). Only bytes
//! that decoded successfully are ever stored, so an HTML error page returned
//! with status 200 can never poison the cache.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// Upper bound for the on-disk page cache. Pages are already compressed, so
/// 2 GiB holds roughly 4,000–8,000 typical manga pages.
pub const DEFAULT_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// How often the (directory-scanning) prune pass runs, in cache writes.
const PRUNE_EVERY: u64 = 64;

static WRITES: AtomicU64 = AtomicU64::new(0);

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Directory holding cached page images.
pub fn dir() -> PathBuf {
    crate::store::root().join("cache").join("pages")
}

/// Stable cache file for one page URL. The URL is hashed so untrusted query
/// strings can never escape the cache directory or create invalid filenames.
pub fn file_for(dir: &Path, url: &str) -> PathBuf {
    let mut h = fnv1a(url.as_bytes());
    h ^= url.len() as u64;
    h = h.wrapping_mul(0x0000_0100_0000_01b3);
    dir.join(format!("{h:016x}.img"))
}

pub fn is_remote(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Async read from an explicit directory (used by tests as well as the app).
pub async fn read_from(dir: &Path, url: &str) -> Option<Vec<u8>> {
    if url.is_empty() {
        return None;
    }
    let path = file_for(dir, url);
    match tokio::fs::read(&path).await {
        Ok(bytes) if !bytes.is_empty() => Some(bytes),
        _ => None,
    }
}

/// Async write to an explicit directory. Existing non-empty entries are left
/// untouched (CDN URLs are immutable content keys).
pub async fn store_in(dir: &Path, url: &str, bytes: &[u8]) -> Result<(), String> {
    if url.is_empty() || bytes.is_empty() {
        return Ok(());
    }
    let path = file_for(dir, url);
    if let Ok(meta) = tokio::fs::metadata(&path).await {
        if meta.len() > 0 {
            return Ok(());
        }
    }
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| format!("page cache mkdir: {e}"))?;
    let n = WRITES.fetch_add(1, Ordering::Relaxed) + 1;
    let tmp = dir.join(format!(
        ".{:016x}.{}.{}.part",
        fnv1a(url.as_bytes()),
        std::process::id(),
        n
    ));
    tokio::fs::write(&tmp, bytes)
        .await
        .map_err(|e| format!("page cache write: {e}"))?;
    if let Err(e) = tokio::fs::rename(&tmp, &path).await {
        // Another worker may have won the race for this URL.
        let _ = tokio::fs::remove_file(&tmp).await;
        if !matches!(tokio::fs::metadata(&path).await, Ok(m) if m.len() > 0) {
            return Err(format!("page cache rename: {e}"));
        }
    }
    Ok(())
}

/// Read a cached online page, if present.
pub async fn read_url(url: &str) -> Option<Vec<u8>> {
    if !is_remote(url) {
        return None;
    }
    read_from(&dir(), url).await
}

/// Store original bytes for an online page and occasionally prune the cache.
pub async fn store_url(url: &str, bytes: &[u8]) -> Result<(), String> {
    if !is_remote(url) || bytes.is_empty() {
        return Ok(());
    }
    let dir = dir();
    store_in(&dir, url, bytes).await?;
    let n = WRITES.load(Ordering::Relaxed);
    if n == 1 || n % PRUNE_EVERY == 0 {
        // Directory enumeration + metadata calls are blocking work; never do
        // them on the UI thread or an async worker.
        let _ = tokio::task::spawn_blocking(move || prune_dir(&dir, DEFAULT_MAX_BYTES)).await;
    }
    Ok(())
}

/// Remove one cached page (used when an on-disk file turns out to be corrupt
/// so Retry fetches it again instead of decoding the same bad bytes forever).
pub async fn remove_url(url: &str) -> bool {
    if !is_remote(url) {
        return false;
    }
    tokio::fs::remove_file(file_for(&dir(), url))
        .await
        .is_ok()
}

/// Remove oldest cache entries until their combined size is at most
/// `max_bytes`. Returns the number of files removed. Missing directories are a
/// no-op. Only `*.img` files directly inside `dir` are considered.
pub fn prune_dir(dir: &Path, max_bytes: u64) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in rd.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("img") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        // Remove abandoned partials while we are here (only if they are old:
        // another worker might be writing its temp file right now).
        total = total.saturating_add(meta.len());
        entries.push((path, meta.len(), modified));
    }
    // Best-effort cleanup of stale `.part` files left by a crashed write.
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("part") {
                continue;
            }
            let stale = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| now.duration_since(t).ok())
                .map(|age| age > Duration::from_secs(3600))
                .unwrap_or(false);
            if stale {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    if total <= max_bytes {
        return 0;
    }
    entries.sort_by(|a, b| a.2.cmp(&b.2));
    let mut removed = 0usize;
    for (path, len, _) in entries {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kalak-page-cache-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn hashes_urls_deterministically_and_safely() {
        let d = Path::new("cache");
        let a = file_for(d, "https://cdn.example/../../1.jpg?token=x");
        let b = file_for(d, "https://cdn.example/1.jpg?token=y");
        assert_ne!(a, b);
        assert_eq!(a.parent(), Some(d));
        assert_eq!(a, file_for(d, "https://cdn.example/../../1.jpg?token=x"));
        assert!(a.file_name().unwrap().to_str().unwrap().ends_with(".img"));
    }

    #[tokio::test]
    async fn stores_reads_and_keeps_existing_entry() {
        let dir = temp_cache("roundtrip");
        let url = "https://cdn.example/page-1.jpg";
        assert_eq!(read_from(&dir, url).await, None);
        store_in(&dir, url, b"first-bytes").await.unwrap();
        assert_eq!(read_from(&dir, url).await.as_deref(), Some(&b"first-bytes"[..]));
        store_in(&dir, url, b"second").await.unwrap();
        assert_eq!(read_from(&dir, url).await.as_deref(), Some(&b"first-bytes"[..]));
        // Empty writes are ignored, not treated as cached content.
        store_in(&dir, "https://cdn.example/empty.jpg", b"").await.unwrap();
        assert_eq!(read_from(&dir, "https://cdn.example/empty.jpg").await, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_removes_oldest_until_under_budget() {
        let dir = temp_cache("prune");
        let f1 = dir.join("a.img");
        let f2 = dir.join("b.img");
        let f3 = dir.join("c.img");
        std::fs::write(&f1, vec![1u8; 60]).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(&f2, vec![2u8; 60]).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(&f3, vec![3u8; 60]).unwrap();
        std::fs::write(dir.join("notes.txt"), vec![0u8; 500]).unwrap();
        assert_eq!(prune_dir(&dir, 1000), 0);
        // 180 bytes total -> budget 100 keeps only the newest (60 bytes).
        assert_eq!(prune_dir(&dir, 100), 2);
        assert!(!f1.exists());
        assert!(!f2.exists());
        assert!(f3.exists());
        assert!(dir.join("notes.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
