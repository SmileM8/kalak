//! Suwayomi GraphQL client.
//!
//! Only the handful of operations kalak needs are implemented. Everything is
//! lenient: a missing field degrades one list row, never the whole session.

use crate::model::{Chapter, Extension, Manga, Source};
use serde_json::{json, Value};

#[derive(Clone)]
pub struct Api {
    pub http: reqwest::Client,
    pub base: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BrowseKind {
    Popular,
    Latest,
    Search,
}

impl BrowseKind {
    pub fn as_gql(&self) -> &'static str {
        match self {
            BrowseKind::Popular => "POPULAR",
            BrowseKind::Latest => "LATEST",
            BrowseKind::Search => "SEARCH",
        }
    }
}

const Q_EXTENSIONS: &str = r#"
query KalakExtensions {
  extensions {
    nodes {
      pkgName name lang versionName iconUrl
      isInstalled hasUpdate isObsolete contentWarning
    }
  }
}"#;

const M_FETCH_EXTENSIONS: &str = r#"
mutation KalakFetchExtensions {
  fetchExtensions {
    extensions { pkgName }
  }
}"#;

const M_INSTALL_EXTERNAL: &str = r#"
mutation KalakInstallExternal($file: Upload!) {
  installExternalExtension(input: { extensionFile: $file }) {
    extension { pkgName isInstalled }
  }
}"#;

const M_ADD_STORE: &str = r#"
mutation KalakAddStore($input: AddExtensionStoreInput!) {
  addExtensionStore(input: $input) { extensionStore { indexUrl name } }
}"#;

const M_UPDATE_EXTENSION: &str = r#"
mutation KalakUpdateExtension($input: UpdateExtensionInput!) {
  updateExtension(input: $input) {
    extension { pkgName isInstalled hasUpdate }
  }
}"#;

const Q_SOURCES: &str = r#"
query KalakSources {
  sources {
    nodes { id name lang iconUrl supportsLatest }
  }
}"#;

const M_FETCH_SOURCE_MANGA: &str = r#"
mutation KalakFetchSourceManga($input: FetchSourceMangaInput!) {
  fetchSourceManga(input: $input) {
    hasNextPage
    mangas {
      id sourceId title thumbnailUrl author artist description
      genre status inLibrary
    }
  }
}"#;

const Q_CHAPTERS: &str = r#"
query KalakChapters($mangaId: Int!) {
  chapters(condition: { mangaId: $mangaId }) {
    nodes {
      id name chapterNumber pageCount scanlator sourceOrder isRead
    }
  }
}"#;

const M_FETCH_PAGES: &str = r#"
mutation KalakFetchPages($input: FetchChapterPagesInput!) {
  fetchChapterPages(input: $input) {
    pages
  }
}"#;

impl Api {
    pub fn new(base: &str) -> Self {
        let http = reqwest::Client::builder()
            // Pooled keep-alive connections: every page/thumbnail reuses a socket.
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .timeout(std::time::Duration::from_secs(45))
            .connect_timeout(std::time::Duration::from_secs(8))
            .user_agent(concat!("kalak/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default();
        Self {
            http,
            base: normalize_base(base),
        }
    }

    pub fn endpoint(&self) -> String {
        format!("{}/api/graphql", self.base)
    }

    /// Turn a server-relative path (`/api/v1/...`) into an absolute URL.
    pub fn abs(&self, url: &str) -> String {
        if url.starts_with("http://") || url.starts_with("https://") {
            url.to_string()
        } else if let Some(rest) = url.strip_prefix('/') {
            format!("{}/{rest}", self.base)
        } else {
            url.to_string()
        }
    }

    async fn gql(&self, query: &str, vars: Value) -> Result<Value, String> {
        let resp = self
            .http
            .post(self.endpoint())
            .json(&json!({ "query": query, "variables": vars }))
            .send()
            .await
            .map_err(|e| format!("server unreachable: {e}"))?;

        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("bad response: {e}"))?;

        if let Some(errs) = body.get("errors") {
            if let Some(arr) = errs.as_array() {
                if !arr.is_empty() {
                    let msg = arr
                        .iter()
                        .filter_map(|e| e.get("message").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("; ");
                    return Err(if msg.is_empty() {
                        format!("graphql error (http {status})")
                    } else {
                        msg
                    });
                }
            }
        }
        if !status.is_success() {
            return Err(format!("http {status}"));
        }
        body.get("data")
            .cloned()
            .ok_or_else(|| "empty graphql response".to_string())
    }

    /// Cheap liveness probe used by the supervisor.
    pub async fn health(&self) -> bool {
        self.gql("query { __typename }", json!({})).await.is_ok()
    }

    pub async fn extensions(&self) -> Result<Vec<Extension>, String> {
        let data = self.gql(Q_EXTENSIONS, json!({})).await?;
        Ok(parse_list::<Extension>(&data, "/extensions/nodes"))
    }

    /// Ask the server to re-read every configured extension store.
    pub async fn fetch_extensions(&self) -> Result<(), String> {
        self.gql(M_FETCH_EXTENSIONS, json!({})).await.map(|_| ())
    }

    pub async fn install_extension(&self, pkg: &str) -> Result<(), String> {
        self.patch_extension(pkg, json!({ "install": true })).await
    }

    pub async fn uninstall_extension(&self, pkg: &str) -> Result<(), String> {
        self.patch_extension(pkg, json!({ "uninstall": true })).await
    }

    async fn patch_extension(&self, pkg: &str, patch: Value) -> Result<(), String> {
        let input = json!({ "id": pkg, "patch": patch });
        self.gql(M_UPDATE_EXTENSION, json!({ "input": input }))
            .await
            .map(|_| ())
    }

    /// Install an APK straight from the Keiyoushi index (GraphQL multipart
    /// upload). The body is assembled by hand so no extra crate features are
    /// needed.
    pub async fn install_external_extension(
        &self,
        file_name: &str,
        apk: Vec<u8>,
    ) -> Result<(), String> {
        let boundary = format!("----kalak{:x}", fnv(file_name) ^ apk.len() as u64);
        let operations = json!({
            "query": M_INSTALL_EXTERNAL,
            "variables": { "file": null }
        })
        .to_string();
        let map = json!({ "0": ["variables.file"] }).to_string();
        let crlf = char::from(13).to_string() + &char::from(10).to_string();

        let mut body: Vec<u8> = Vec::with_capacity(apk.len() + 2048);
        let push_field = |body: &mut Vec<u8>, name: &str, value: &str| {
            body.extend_from_slice(format!("--{boundary}").as_bytes());
            body.extend_from_slice(crlf.as_bytes());
            body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"").as_bytes(),
            );
            body.extend_from_slice(crlf.as_bytes());
            body.extend_from_slice(crlf.as_bytes());
            body.extend_from_slice(value.as_bytes());
            body.extend_from_slice(crlf.as_bytes());
        };
        push_field(&mut body, "operations", &operations);
        push_field(&mut body, "map", &map);

        body.extend_from_slice(format!("--{boundary}").as_bytes());
        body.extend_from_slice(crlf.as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"0\"; filename=\"{file_name}\"")
                .as_bytes(),
        );
        body.extend_from_slice(crlf.as_bytes());
        body.extend_from_slice(b"Content-Type: application/vnd.android.package-archive");
        body.extend_from_slice(crlf.as_bytes());
        body.extend_from_slice(crlf.as_bytes());
        body.extend_from_slice(&apk);
        body.extend_from_slice(crlf.as_bytes());
        body.extend_from_slice(format!("--{boundary}--").as_bytes());
        body.extend_from_slice(crlf.as_bytes());

        let resp = self
            .http
            .post(self.endpoint())
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await
            .map_err(|e| format!("upload failed: {e}"))?;
        let status = resp.status();
        let v: Value = resp.json().await.map_err(|e| e.to_string())?;
        if let Some(errs) = v.get("errors").and_then(Value::as_array) {
            if !errs.is_empty() {
                let msg = errs
                    .iter()
                    .filter_map(|e| e.get("message").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(format!("install rejected: {msg}"));
            }
        }
        if !status.is_success() {
            return Err(format!("install failed: http {status}"));
        }
        Ok(())
    }

    /// Register an extension store with the backend (safe to call repeatedly).
    pub async fn add_store(&self, index_url: &str) -> Result<(), String> {
        self.gql(M_ADD_STORE, json!({ "input": { "indexUrl": index_url } }))
            .await
            .map(|_| ())
    }

    pub async fn sources(&self) -> Result<Vec<Source>, String> {
        let data = self.gql(Q_SOURCES, json!({})).await?;
        let mut list = parse_list::<Source>(&data, "/sources/nodes");
        list.sort_by(|a, b| {
            a.lang
                .to_ascii_lowercase()
                .cmp(&b.lang.to_ascii_lowercase())
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });
        Ok(list)
    }

    /// Suwayomi 2.3 types `source` as String, 2.4 types it as Long: try the
    /// string form first, then retry numerically if the server complains.
    pub async fn browse(
        &self,
        source_id: i64,
        kind: &BrowseKind,
        page: i64,
        query: &str,
    ) -> Result<(Vec<Manga>, bool), String> {
        match self
            .browse_as(source_id, kind, page, query, true)
            .await
        {
            Ok(v) => Ok(v),
            Err(e) if e.contains("String input") || e.contains("invalid value") => {
                self.browse_as(source_id, kind, page, query, false).await
            }
            Err(e) => Err(e),
        }
    }

    async fn browse_as(
        &self,
        source_id: i64,
        kind: &BrowseKind,
        page: i64,
        query: &str,
        id_as_string: bool,
    ) -> Result<(Vec<Manga>, bool), String> {
        let source = if id_as_string {
            json!(source_id.to_string())
        } else {
            json!(source_id)
        };
        let mut input = json!({
            "source": source,
            "type": kind.as_gql(),
            "page": page,
        });
        if matches!(kind, BrowseKind::Search) {
            input["query"] = json!(query);
        }
        let data = self
            .gql(M_FETCH_SOURCE_MANGA, json!({ "input": input }))
            .await?;
        let mangas = parse_list::<Manga>(&data, "/fetchSourceManga/mangas");
        let has_next = data
            .pointer("/fetchSourceManga/hasNextPage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok((mangas, has_next))
    }

    pub async fn chapters(&self, manga_id: i64) -> Result<Vec<Chapter>, String> {
        let data = self.gql(Q_CHAPTERS, json!({ "mangaId": manga_id })).await?;
        let mut list = parse_list::<Chapter>(&data, "/chapters/nodes");
        // Newest chapter first; `sourceOrder` is the source's own ordering.
        list.sort_by(|a, b| b.source_order.cmp(&a.source_order));
        Ok(list)
    }

    /// Page image URLs for a chapter (server-relative or absolute).
    pub async fn chapter_pages(&self, chapter_id: i64) -> Result<Vec<String>, String> {
        let data = self
            .gql(
                M_FETCH_PAGES,
                json!({ "input": { "chapterId": chapter_id } }),
            )
            .await?;
        let pages = data
            .pointer("/fetchChapterPages/pages")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| self.abs(s))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if pages.is_empty() {
            return Err("chapter returned no pages".to_string());
        }
        Ok(pages)
    }

    /// Raw bytes for a page image.
    pub async fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
        let resp = self
            .http
            .get(self.abs(url))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("http {}", resp.status()));
        }
        Ok(resp.bytes().await.map_err(|e| e.to_string())?.to_vec())
    }

    /// Thumbnails sometimes point straight at the source site (which may refuse
    /// hotlinking), so fall back to Suwayomi's own proxy endpoint.
    pub async fn fetch_thumbnail(&self, manga_id: i64, thumb_url: &str) -> Result<Vec<u8>, String> {
        if !thumb_url.is_empty() {
            if let Ok(b) = self.fetch_bytes(thumb_url).await {
                if !b.is_empty() {
                    return Ok(b);
                }
            }
        }
        let proxy = format!("{}/api/v1/manga/{manga_id}/thumbnail", self.base);
        self.fetch_bytes(&proxy).await
    }
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn normalize_base(base: &str) -> String {
    let b = base.trim().trim_end_matches('/');
    if b.is_empty() {
        "http://127.0.0.1:4567".to_string()
    } else if b.starts_with("http://") || b.starts_with("https://") {
        b.to_string()
    } else {
        format!("http://{b}")
    }
}

/// Enumerate `.../nodes` with malformed rows skipped instead of failing.
fn parse_list<T: for<'de> serde::Deserialize<'de> + Default>(data: &Value, pointer: &str) -> Vec<T> {
    let Some(arr) = data.pointer(pointer).and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| serde_json::from_value::<T>(v.clone()).ok())
        .collect()
}
