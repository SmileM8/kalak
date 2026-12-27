//! The Keiyoushi extension index.
//!
//! kalak keeps its own copy of `index.json` so the extension catalogue is
//! available offline and independent of the backend. On startup the file is
//! fingerprinted (ETag / Last-Modified, else a hash of the head of the body);
//! when it changed the archive is re-downloaded, swapped in atomically and the
//! catalogue is re-parsed.

use crate::store;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub const INDEX_URL: &str = "https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.json";
/// Suwayomi/store users paste this; it is the protobuf variant of the same data.
pub const STORE_URL: &str = "https://github.com/keiyoushi/extensions/raw/repo/index.pb";

static LAST_PROGRESS: AtomicU64 = AtomicU64::new(0);

pub fn cache_path() -> PathBuf {
    store::root().join("data").join("keiyoushi_index.json")
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreSource {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub home_url: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreExtension {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub package_name: String,
    #[serde(default)]
    pub version_name: String,
    #[serde(default)]
    pub content_warning: String,
    #[serde(default)]
    pub extension_lib: String,
    #[serde(default)]
    pub sources: Vec<StoreSource>,
    #[serde(default)]
    pub resources: StoreResources,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreResources {
    #[serde(default)]
    pub apk_url: String,
    #[serde(default)]
    pub icon_url: String,
}

impl StoreExtension {
    pub fn lang(&self) -> String {
        let mut langs: Vec<String> = self
            .sources
            .iter()
            .map(|s| s.language.clone())
            .filter(|l| !l.is_empty())
            .collect();
        langs.sort();
        langs.dedup();
        langs.join(", ")
    }

    pub fn is_nsfw(&self) -> bool {
        self.content_warning.to_ascii_uppercase().contains("NSFW")
    }

    pub fn is_mixed(&self) -> bool {
        self.content_warning.to_ascii_uppercase().contains("MIXED")
    }

    pub fn short_pkg(&self) -> String {
        self.package_name
            .rsplit('.')
            .next()
            .unwrap_or(&self.package_name)
            .to_string()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIndex {
    #[serde(default)]
    extension_list: RawList,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawList {
    #[serde(default)]
    extensions: Vec<StoreExtension>,
}

/// Parse the raw `index.json` payload.
pub fn parse(bytes: &[u8]) -> Option<Vec<StoreExtension>> {
    let raw: RawIndex = serde_json::from_slice(bytes).ok()?;
    if raw.extension_list.extensions.is_empty() {
        return None;
    }
    Some(raw.extension_list.extensions)
}

/// Read the cached copy, if any.
pub fn load_cached() -> Option<Vec<StoreExtension>> {
    let bytes = std::fs::read(cache_path()).ok()?;
    parse(&bytes)
}

/// Fingerprint the index. Cheap when the CDN exposes validators.
pub async fn fingerprint(http: &reqwest::Client) -> Result<String, String> {
    if let Ok(resp) = http.head(INDEX_URL).send().await {
        if resp.status().is_success() {
            let get = |name: reqwest::header::HeaderName| {
                resp.headers()
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string()
            };
            let etag = get(reqwest::header::ETAG);
            let modified = get(reqwest::header::LAST_MODIFIED);
            let len = get(reqwest::header::CONTENT_LENGTH);
            if !etag.is_empty() || !modified.is_empty() {
                return Ok(format!("{etag}|{modified}|{len}"));
            }
        }
    }
    Err("no validators".to_string())
}

/// Download the index (resumable) and swap it in. Returns the parsed catalogue.
pub async fn download(
    http: &reqwest::Client,
    on_progress: impl Fn(u8) + Send + Sync + 'static,
) -> Result<(Vec<StoreExtension>, String), String> {
    let path = cache_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let fp = fingerprint(http).await.unwrap_or_default();
    let body = crate::net::resume_bytes(http, INDEX_URL, on_progress).await?;

    let extensions = parse(&body).ok_or_else(|| "index.json did not parse".to_string())?;

    let tmp = path.with_extension("json.part");
    std::fs::write(&tmp, &body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;

    let fp = if fp.is_empty() {
        format!("len:{}", body.len())
    } else {
        fp
    };
    Ok((extensions, fp))
}

/// Skip redundant progress callbacks (a 1.7 MB file at 2 % steps is plenty).
pub fn progress_allowed(pct: u8) -> bool {
    let last = LAST_PROGRESS.load(Ordering::Relaxed);
    if pct == 100 || pct as u64 >= last + 4 {
        LAST_PROGRESS.store(pct as u64, Ordering::Relaxed);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_index_shape() {
        let sample = br#"{
            "name": "Keiyoushi",
            "extensionList": { "extensions": [
                { "name": "AchyManga", "packageName": "eu.kanade.tachiyomi.extension.all.achymanga",
                  "versionName": "1.6.1", "contentWarning": "CONTENT_WARNING_MIXED",
                  "extensionLib": "1.6",
                  "resources": { "apkUrl": "https://x/a.apk", "iconUrl": "https://x/i.png", "jarUrl": "https://x/a.jar" },
                  "sources": [ { "id": "1", "name": "AchyManga", "language": "en", "homeUrl": "https://a" },
                               { "id": "2", "name": "AchyManga", "language": "es", "homeUrl": "https://a" } ] }
            ] }
        }"#;
        let list = parse(sample).expect("parsed");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].lang(), "en, es");
        assert!(list[0].is_mixed());
        assert!(!list[0].is_nsfw());
        assert_eq!(list[0].sources.len(), 2);
        assert_eq!(list[0].short_pkg(), "achymanga");
    }

    #[test]
    fn rejects_empty_index() {
        assert!(parse(br#"{"extensionList":{"extensions":[]}}"#).is_none());
    }
}
