//! Resumable HTTP downloads.
//!
//! Everything that fetches a large file (extension index, server jar, JRE) goes
//! through here so an interrupted transfer continues from where it stopped
//! instead of starting over. A `.part` file next to the destination holds the
//! partial bytes; the real file only appears once the transfer is complete.

use futures_util::StreamExt;
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(".part");
    PathBuf::from(s)
}

fn backoff(attempt: u32) -> std::time::Duration {
    std::time::Duration::from_millis(600u64.saturating_mul(1 << attempt.min(4)))
}

/// Download `url` to `dest`, resuming a previous partial transfer.
///
/// Retries up to five times, each time continuing from the bytes already on
/// disk. `on_progress` receives 0..=100.
pub async fn resume_download(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    on_progress: impl Fn(u8) + Send + Sync,
) -> Result<u64, String> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let part = part_path(dest);
    let mut last_err = String::new();

    for attempt in 0..5u32 {
        if attempt > 0 {
            tokio::time::sleep(backoff(attempt)).await;
        }
        match attempt_once(http, url, &part, &on_progress).await {
            Ok(len) => {
                std::fs::rename(&part, dest).map_err(|e| e.to_string())?;
                return Ok(len);
            }
            Err(e) => last_err = e,
        }
    }
    Err(format!("{last_err} (resume point kept at {})", part.display()))
}

async fn attempt_once(
    http: &reqwest::Client,
    url: &str,
    part: &Path,
    on_progress: impl Fn(u8) + Send + Sync,
) -> Result<u64, String> {
    let existing = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);

    let mut req = http.get(url).header("Accept-Encoding", "identity");
    if existing > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={existing}-"));
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    if !(status.is_success() || status == reqwest::StatusCode::PARTIAL_CONTENT) {
        return Err(format!("http {status}"));
    }

    // A server that ignores Range replies 200 with the whole body.
    let resuming = status == reqwest::StatusCode::PARTIAL_CONTENT && existing > 0;
    let start = if resuming { existing } else { 0 };
    let remaining = resp.content_length().unwrap_or(0);
    let total = if resuming { start + remaining } else { remaining };

    let mut file = if resuming {
        std::fs::OpenOptions::new()
            .append(true)
            .open(part)
            .map_err(|e| e.to_string())?
    } else {
        std::fs::File::create(part).map_err(|e| e.to_string())?
    };

    let mut written = start;
    let mut last_pct = 255u8;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        file.write_all(&chunk).map_err(|e| e.to_string())?;
        written += chunk.len() as u64;
        if total > 0 {
            let pct = ((written * 100) / total).min(100) as u8;
            if pct != last_pct {
                last_pct = pct;
                on_progress(pct);
            }
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    drop(file);

    if total > 0 && written != total {
        return Err(format!("short transfer: {written}/{total} bytes"));
    }
    Ok(written)
}

/// Fetch a small document into memory with the same retry policy.
pub async fn resume_bytes(
    http: &reqwest::Client,
    url: &str,
    on_progress: impl Fn(u8) + Send + Sync + 'static,
) -> Result<Vec<u8>, String> {
    let tmp = std::env::temp_dir().join(format!("kalak-fetch-{}.part", std::process::id()));
    let res = resume_download(http, url, &tmp, on_progress).await;
    let out = match res {
        Ok(_) => std::fs::read(&tmp).map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    let _ = std::fs::remove_file(&tmp);
    out
}
