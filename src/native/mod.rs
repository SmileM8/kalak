//! Native source engine (kalak 2.0): no JVM, no extensions — Rust scrapers.
//!
//! Each entry in [`registry`] is one site. Four use official/undocumented JSON
//! APIs, the rest are HTML driven by a theme engine (Madara / MangaStream) so a
//! site is a handful of path templates rather than bespoke code.

pub mod api;
pub mod html;
pub mod popular;
pub mod theme;

use crate::model::{Chapter, Manga};
use std::sync::OnceLock;

/// Listing mode requested by the UI.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Popular,
    Latest,
    Search,
}

/// HTML theme parameters for one site.
pub struct MadaraCfg {
    /// e.g. "/manga/page/{page}/?m_orderby=views"
    pub popular: &'static str,
    /// e.g. "/manga/page/{page}/?m_orderby=latest"
    pub latest: &'static str,
    /// e.g. "/?s={query}"
    pub search: &'static str,
}

pub struct StreamCfg {
    /// e.g. "/manga/page/{page}/?m_orderby=views"
    pub popular: &'static str,
    pub latest: &'static str,
    /// e.g. "/search/story/{query}"
    pub search: &'static str,
    /// class fragment that marks a listing item link
    pub item_hint: &'static str,
}

/// The "Nato" family (MangaNato / MangaKakalot / Natomanga).
///
/// Listing and detail pages are plain HTML, but the chapter list is rendered by
/// JavaScript from a small JSON endpoint, and reader pages carry their images in
/// `container-chapter-reader`.
pub struct NatoCfg {
    pub popular: &'static str,
    pub latest: &'static str,
    pub search: &'static str,
    /// e.g. "/api/manga/{slug}/chapters"
    pub chapters_api: &'static str,
    /// e.g. "/manga/{slug}/{chapter}"
    pub chapter_url: &'static str,
}

pub enum Kind {
    MangaDex,
    Comick,
    Nhentai,
    Comizy,
    Madara(&'static MadaraCfg),
    Stream(&'static StreamCfg),
    Nato(&'static NatoCfg),
    Asura,
    Flame,
    MangaDot,
    MangaK,
    MangaPlus,
    Tcb,
    Webtoons,
}

pub struct SourceDef {
    pub id: usize,
    /// "verified" = listing+chapters+pages passed the last self-test here.
    pub status: &'static str,
    pub name: &'static str,
    pub lang: &'static str,
    pub nsfw: bool,
    pub base: &'static str,
    pub kind: Kind,
}

impl SourceDef {
    /// Keiyoushi's TCB Scans extension has no Latest feed; the UI disables that
    /// tab for sources that cannot provide one.
    pub fn supports_latest(&self) -> bool {
        !matches!(self.kind, Kind::Tcb)
    }

    fn abs(&self, url: &str) -> String {
        if url.starts_with("http") {
            url.to_string()
        } else if let Some(rest) = url.strip_prefix('/') {
            format!("{}/{rest}", self.base.trim_end_matches('/'))
        } else {
            format!("{}/{}", self.base.trim_end_matches('/'), url)
        }
    }

    async fn listing_batch(
        &self,
        http: &NativeHttp,
        mode: Mode,
        page: u32,
        query: &str,
    ) -> Result<(Vec<Manga>, bool), String> {
        let (mut list, explicit_more): (Vec<Manga>, Option<bool>) = match &self.kind {
            Kind::MangaDex => (
                api::mangadex_listing(http, self, mode, page, query).await?,
                None,
            ),
            Kind::Comick => (
                api::comick_listing(http, self, mode, page, query).await?,
                None,
            ),
            Kind::Nhentai => (api::nhentai_listing(http, self, page, query).await?, None),
            Kind::Comizy => (
                api::comizy_listing(http, self, mode, page, query).await?,
                None,
            ),
            Kind::Madara(cfg) => (
                theme::madara_listing(http, self, cfg, mode, page, query).await?,
                None,
            ),
            Kind::Stream(cfg) => (
                theme::stream_listing(http, self, cfg, mode, page, query).await?,
                None,
            ),
            Kind::Nato(cfg) => (
                theme::nato_listing(http, self, cfg, mode, page, query).await?,
                None,
            ),
            Kind::Asura => {
                let (list, more) = popular::asura::listing(http, self, mode, page, query).await?;
                (list, Some(more))
            }
            Kind::Flame => {
                let (list, more) = popular::flame::listing(http, self, mode, page, query).await?;
                (list, Some(more))
            }
            Kind::MangaDot => {
                let (list, more) =
                    popular::mangadot::listing(http, self, mode, page, query).await?;
                (list, Some(more))
            }
            Kind::MangaK => {
                let (list, more) = popular::mangak::listing(http, self, mode, page, query).await?;
                (list, Some(more))
            }
            Kind::MangaPlus => {
                let (list, more) =
                    popular::mangaplus::listing(http, self, mode, page, query).await?;
                (list, Some(more))
            }
            Kind::Tcb => {
                let (list, more) = popular::tcb::listing(http, self, mode, page, query).await?;
                (list, Some(more))
            }
            Kind::Webtoons => {
                let (list, more) =
                    popular::webtoons::listing(http, self, mode, page, query).await?;
                (list, Some(more))
            }
        };
        for m in &mut list {
            m.source_id = self.id as i64;
            if m.thumbnail_url.starts_with('/') {
                m.thumbnail_url = self.abs(&m.thumbnail_url);
            }
        }
        // Older engines don't report a cursor; preserve their existing
        // page-length heuristic. New adapters return the real has-more flag.
        let has_more = explicit_more.unwrap_or(list.len() >= 20);
        Ok((list, has_more))
    }

    async fn listing(
        &self,
        http: &NativeHttp,
        mode: Mode,
        page: u32,
        query: &str,
    ) -> Result<Vec<Manga>, String> {
        self.listing_batch(http, mode, page, query)
            .await
            .map(|(list, _)| list)
    }

    async fn chapters(&self, http: &NativeHttp, url: &str) -> Result<Vec<Chapter>, String> {
        let mut list = match &self.kind {
            Kind::MangaDex => api::mangadex_chapters(http, self, url).await?,
            Kind::Comick => api::comick_chapters(http, self, url).await?,
            Kind::Nhentai => api::nhentai_chapters(http, self, url).await?,
            Kind::Comizy => api::comizy_chapters(http, self, url).await?,
            Kind::Madara(_) => theme::madara_chapters(http, self, url).await?,
            Kind::Stream(_) => theme::stream_chapters(http, self, url).await?,
            Kind::Nato(cfg) => theme::nato_chapters(http, self, cfg, url).await?,
            Kind::Asura => popular::asura::chapters(http, self, url).await?,
            Kind::Flame => popular::flame::chapters(http, self, url).await?,
            Kind::MangaDot => popular::mangadot::chapters(http, self, url).await?,
            Kind::MangaK => popular::mangak::chapters(http, self, url).await?,
            Kind::MangaPlus => popular::mangaplus::chapters(http, self, url).await?,
            Kind::Tcb => popular::tcb::chapters(http, self, url).await?,
            Kind::Webtoons => popular::webtoons::chapters(http, self, url).await?,
        };
        for c in &mut list {
            if !c.url.contains(':') {
                c.url = self.abs(&c.url);
            }
        }
        Ok(list)
    }

    async fn pages(&self, http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
        let pages = match &self.kind {
            Kind::MangaDex => api::mangadex_pages(http, url).await?,
            Kind::Comick => api::comick_pages(http, url).await?,
            Kind::Nhentai => api::nhentai_pages(http, url).await?,
            Kind::Comizy => api::comizy_pages(http, url).await?,
            Kind::Madara(_) => theme::madara_pages(http, url).await?,
            Kind::Stream(_) => theme::stream_pages(http, url).await?,
            Kind::Nato(_) => theme::nato_pages(http, url).await?,
            Kind::Asura => popular::asura::pages(http, url).await?,
            Kind::Flame => popular::flame::pages(http, url).await?,
            Kind::MangaDot => popular::mangadot::pages(http, url).await?,
            Kind::MangaK => popular::mangak::pages(http, url).await?,
            Kind::MangaPlus => popular::mangaplus::pages(http, url).await?,
            Kind::Tcb => popular::tcb::pages(http, url).await?,
            Kind::Webtoons => popular::webtoons::pages(http, url).await?,
        };
        Ok(pages
            .into_iter()
            .map(|p| {
                if p.starts_with("http") || p.contains("://") {
                    p
                } else {
                    self.abs(&p)
                }
            })
            .collect())
    }

    /// Details page, used to fill in description/genres after a listing click.
    async fn details(&self, http: &NativeHttp, url: &str) -> Result<Manga, String> {
        match &self.kind {
            Kind::MangaDex => api::mangadex_details(http, self, url).await,
            Kind::Comick => api::comick_details(http, self, url).await,
            Kind::Nhentai => api::nhentai_details(http, self, url).await,
            Kind::Comizy => api::comizy_details(http, self, url).await,
            Kind::Madara(_) => theme::madara_details(http, self, url).await,
            Kind::Stream(_) => theme::stream_details(http, self, url).await,
            Kind::Nato(_) => theme::nato_details(http, self, url).await,
            Kind::Asura => popular::asura::details(http, self, url).await,
            Kind::Flame => popular::flame::details(http, self, url).await,
            Kind::MangaDot => popular::mangadot::details(http, self, url).await,
            Kind::MangaK => popular::mangak::details(http, self, url).await,
            Kind::MangaPlus => popular::mangaplus::details(http, self, url).await,
            Kind::Tcb => popular::tcb::details(http, self, url).await,
            Kind::Webtoons => popular::webtoons::details(http, self, url).await,
        }
    }
}

// ---------------------------------------------------------------- http client

/// One UA everywhere: the browser window used for anti-bot checks must present
/// the same fingerprint as the scraper, or the clearance cookie is rejected.
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// MangaDex rejects browser-looking UAs from API clients with a bot challenge
/// page ("if this isn't a browser, don't send a browser UA"). A plain product
/// UA passes all API endpoints directly.
pub const MANGADEX_UA: &str = "kalak/2.2 (manga reader)";

#[derive(Clone)]
pub struct NativeHttp {
    pub client: reqwest::Client,
    /// Effective proxy (empty = direct). The browser-check window is given the
    /// same proxy so it exits through the same IP as these requests.
    pub proxy: String,
}

impl NativeHttp {
    pub fn new() -> Self {
        Self::with_proxy(None)
    }

    pub fn with_proxy(proxy: Option<&str>) -> Self {
        let effective = proxy.unwrap_or("").trim().to_string();
        let mut builder = reqwest::Client::builder()
            // HTTP/1.1 for everything: some Cloudflare-fronted JSON APIs
            // (api.comick.dev) answer h2 clients with a JS challenge.
            .http1_only()
            .pool_max_idle_per_host(12)
            .tcp_nodelay(true)
            .timeout(std::time::Duration::from_secs(30))
            .connect_timeout(std::time::Duration::from_secs(10))
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::limited(8));
        if let Some(url) = proxy.filter(|p| !p.trim().is_empty()) {
            if let Ok(p) = reqwest::Proxy::all(url.trim()) {
                builder = builder.proxy(p);
            }
        }
        let client = builder.build().unwrap_or_default();
        Self {
            client,
            proxy: effective,
        }
    }

    pub async fn get(&self, url: &str, referer: Option<&str>) -> Result<String, String> {
        let bytes = self.fetch(url, referer, true).await?;
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }

    pub async fn get_json(
        &self,
        url: &str,
        referer: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let text = self.get(url, referer).await?;
        serde_json::from_str(&text).map_err(|e| format!("bad json from {url}: {e}"))
    }

    /// Raw bytes (images, archives). Never opens a browser check window: those
    /// are only meaningful for document/API requests. If a solved browser
    /// session exists for this site, its bytes come from the browser instead
    /// (Cloudflare binds clearance to its TLS fingerprint).
    pub async fn get_bytes(&self, url: &str, referer: Option<&str>) -> Result<Vec<u8>, String> {
        self.get_bytes_with_progress(url, referer, |_, _| {}).await
    }

    /// Fetch image/archive bytes while reporting real download progress.
    ///
    /// Image requests deliberately use an image navigation profile instead of
    /// the document profile used for scrapers: several manga CDNs reject an
    /// `Accept: text/html` / `Sec-Fetch-Dest: document` request with 403 even
    /// when the page URL itself is fine. If reqwest is refused or returns a
    /// challenge, a hidden system-curl request is tried before giving up.
    ///
    /// The callback runs on the worker task: `(bytes_received, total_bytes)`.
    /// `total_bytes` is `None` when the server uses chunked transfer encoding.
    pub async fn get_bytes_with_progress<F>(
        &self,
        url: &str,
        referer: Option<&str>,
        mut on_progress: F,
    ) -> Result<Vec<u8>, String>
    where
        F: FnMut(u64, Option<u64>) + Send,
    {
        use futures_util::StreamExt;

        // MANGA Plus images are XOR-encrypted and need a viewer token header.
        // The page URL carries both pieces after `#`; handle it before the
        // generic CDN paths because a plain GET would return ciphertext.
        if let Some((clean, key, token)) = popular::mangaplus::image_marker(url) {
            return self
                .get_mangaplus_image(&clean, &key, &token, referer, &mut on_progress)
                .await;
        }

        if crate::challenge::has_session(url) {
            if let Some(Ok(bytes)) = browser_bytes(url).await {
                if !bytes.is_empty() {
                    let len = bytes.len() as u64;
                    on_progress(len, Some(len));
                    return Ok(bytes);
                }
            }
        }

        let resp = match self.request_with(url, referer, FetchKind::Image).await {
            Ok(resp) => resp,
            Err(first) => {
                // TLS/proxy transport failures never produce an HTTP response,
                // so try the system curl stack before surfacing the error.
                if let Ok(fetched) =
                    curl_fetch_kind(url, referer, &self.proxy, FetchKind::Image).await
                {
                    if !fetched.is_empty()
                        && (!looks_textual(&fetched)
                            || !crate::challenge::looks_like_challenge(&fetched))
                    {
                        let len = fetched.len() as u64;
                        on_progress(len, Some(len));
                        return Ok(fetched);
                    }
                }
                return Err(first);
            }
        };
        let status = resp.status();
        if status.is_success() {
            let total = resp.content_length().filter(|t| *t > 0);
            let mut bytes: Vec<u8> =
                Vec::with_capacity(total.unwrap_or(0).min(32 * 1024 * 1024) as usize);
            let mut stream = resp.bytes_stream();
            let mut emit_at = 0u64;
            let mut stream_err: Option<String> = None;
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(chunk) => {
                        bytes.extend_from_slice(&chunk);
                        let loaded = bytes.len() as u64;
                        // Throttle the UI channel: big pages arrive in many
                        // small chunks but the bar only needs smooth updates.
                        if loaded.saturating_sub(emit_at) >= 16 * 1024 || total == Some(loaded) {
                            on_progress(loaded, total);
                            emit_at = loaded;
                        }
                    }
                    Err(e) => {
                        stream_err = Some(e.to_string());
                        break;
                    }
                }
            }
            let challenged = looks_textual(&bytes) && crate::challenge::looks_like_challenge(&bytes);
            if stream_err.is_none() && !bytes.is_empty() && !challenged {
                let len = bytes.len() as u64;
                on_progress(len, total.or(Some(len)));
                return Ok(bytes);
            }
            // Interrupted / challenged / empty body: curl's TLS fingerprint
            // and HTTP stack often succeed where native-tls was refused.
            if let Ok(fetched) = curl_fetch_kind(url, referer, &self.proxy, FetchKind::Image).await
            {
                if !fetched.is_empty()
                    && (!looks_textual(&fetched)
                        || !crate::challenge::looks_like_challenge(&fetched))
                {
                    let len = fetched.len() as u64;
                    on_progress(len, Some(len));
                    return Ok(fetched);
                }
            }
            return Err(stream_err.unwrap_or_else(|| {
                if challenged {
                    format!("the image CDN asked for a browser check ({url})")
                } else {
                    format!("the image server returned an unusable response ({url})")
                }
            }));
        }

        // Non-2xx: let curl try for responses that can be fingerprint/rate/
        // origin blocks. Never spawn curl for permanent 400/404/410 answers —
        // a grid of dead covers would otherwise launch dozens of processes.
        let body = resp.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
        let worth_curl = matches!(
            status.as_u16(),
            401 | 403 | 405 | 406 | 408 | 409 | 425 | 429 | 451 | 500..=599
        );
        if worth_curl {
            if let Ok(fetched) = curl_fetch_kind(url, referer, &self.proxy, FetchKind::Image).await {
                if !fetched.is_empty()
                    && (!looks_textual(&fetched)
                        || !crate::challenge::looks_like_challenge(&fetched))
                {
                    let len = fetched.len() as u64;
                    on_progress(len, Some(len));
                    return Ok(fetched);
                }
            }
        }
        if looks_textual(&body) && crate::challenge::looks_like_challenge(&body) {
            return Err(format!("the image CDN is behind a browser check ({url})"));
        }
        Err(format!("http {status} for {url}"))
    }

    async fn get_mangaplus_image<F>(
        &self,
        url: &str,
        key: &[u8],
        token: &str,
        referer: Option<&str>,
        on_progress: &mut F,
    ) -> Result<Vec<u8>, String>
    where
        F: FnMut(u64, Option<u64>) + Send,
    {
        let mut req = self
            .client
            .get(url)
            .header(
                reqwest::header::ACCEPT,
                "image/avif,image/webp,image/png,image/jpeg,image/gif",
            )
            .header(reqwest::header::REFERER, referer.unwrap_or("https://mangaplus.shueisha.co.jp/"));
        if !token.is_empty() {
            req = req.header("Plus-Vw-Token", token);
        }
        let resp = req.send().await.map_err(|e| format!("MANGA Plus image: {e}"))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("MANGA Plus image: http {status} for {url}"));
        }
        let total = resp.content_length();
        let mut bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("MANGA Plus image: {e}"))?
            .to_vec();
        if bytes.is_empty() {
            return Err("MANGA Plus image: empty response".to_string());
        }
        popular::mangaplus::xor_decrypt(&mut bytes, key);
        let len = bytes.len() as u64;
        on_progress(len, total.or(Some(len)));
        Ok(bytes)
    }

    async fn request(&self, url: &str, referer: Option<&str>) -> Result<reqwest::Response, String> {
        self.request_with(url, referer, FetchKind::Document).await
    }

    async fn request_with(
        &self,
        url: &str,
        referer: Option<&str>,
        kind: FetchKind,
    ) -> Result<reqwest::Response, String> {
        let mut req = self
            .client
            .get(url)
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9");
        req = match kind {
            FetchKind::Document => req
                .header(
                    reqwest::header::ACCEPT,
                    "text/html,application/xhtml+xml,application/json;q=0.9,*/*;q=0.8",
                )
                .header("Sec-Fetch-Dest", "document")
                .header("Sec-Fetch-Mode", "navigate")
                .header("Sec-Fetch-Site", "same-origin")
                .header("Upgrade-Insecure-Requests", "1"),
            FetchKind::Image => req
                .header(
                    reqwest::header::ACCEPT,
                    "image/webp,image/png,image/jpeg,image/gif",
                )
                .header("Sec-Fetch-Dest", "image")
                .header("Sec-Fetch-Mode", "no-cors")
                .header("Sec-Fetch-Site", "cross-site"),
        };
        if let Some(ua) = crate::challenge::ua_for(url) {
            req = req.header(reqwest::header::USER_AGENT, ua);
        } else if url.contains("mangadex.org") {
            // API-friendly UA: MangaDex challenges browser-looking clients.
            req = req.header(reqwest::header::USER_AGENT, MANGADEX_UA);
        }
        if let Some(cookie) = crate::challenge::cookie_header(url) {
            req = req.header(reqwest::header::COOKIE, cookie);
        }
        if let Some(r) = referer {
            req = req.header(reqwest::header::REFERER, r);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        crate::challenge::ingest_set_cookie(resp.headers(), url);
        Ok(resp)
    }

    async fn fetch(
        &self,
        url: &str,
        referer: Option<&str>,
        challenge_ok: bool,
    ) -> Result<Vec<u8>, String> {
        // A site whose challenge is already solved in a live browser uses that
        // browser as the transport: TLS fingerprint and cookies both match.
        if challenge_ok && crate::challenge::has_session(url) {
            if let Some(Ok(body)) = browser_text(url).await {
                if !crate::challenge::looks_like_challenge(&body) {
                    return Ok(body);
                }
            }
        }

        let resp = self.request(url, referer).await?;
        let status = resp.status();
        let body = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();

        // Some Cloudflare rules challenge reqwest/native-tls but accept the
        // Windows system curl (Schannel with a different TLS/HTTP fingerprint).
        // Trying curl before opening a browser keeps Comick / IMHentai working
        // without any manual verification step. If curl is absent or also
        // blocked, the normal browser-check flow below still runs.
        if crate::challenge::looks_like_challenge(&body) {
            if let Ok(fetched) =
                curl_fetch_kind(url, referer, &self.proxy, FetchKind::Document).await
            {
                if !fetched.is_empty() && !crate::challenge::looks_like_challenge(&fetched) {
                    return Ok(fetched);
                }
            }
        }

        if challenge_ok && crate::challenge::looks_like_challenge(&body) {
            let target = url.to_string();
            let proxy = self.proxy.clone();
            let keep = tokio::task::spawn_blocking(move || {
                crate::challenge::authorize_blocking(&target, USER_AGENT, &proxy)
            })
            .await
            .map_err(|e| format!("browser check task: {e}"))??;

            if keep {
                if let Some(Ok(fetched)) = browser_text(url).await {
                    if !crate::challenge::looks_like_challenge(&fetched) {
                        return Ok(fetched);
                    }
                }
            }

            // Cookies alone work for IP/UA-bound checks (MangaDex).
            let resp = self.request(url, referer).await?;
            let status = resp.status();
            let body = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
            if !status.is_success() {
                return Err(format!("http {status} for {url} after the browser check"));
            }
            if crate::challenge::looks_like_challenge(&body) {
                if let Some(Ok(fetched)) = browser_text(url).await {
                    if !crate::challenge::looks_like_challenge(&fetched) {
                        return Ok(fetched);
                    }
                }
                return Err(format!("the browser check for {url} was not accepted"));
            }
            return Ok(body);
        }

        if !status.is_success() {
            return Err(format!("http {status} for {url}"));
        }
        Ok(body)
    }
}

#[derive(Clone, Copy)]
enum FetchKind {
    Document,
    Image,
}

/// Cheap binary-vs-markup discriminator: only HTML/JSON-looking bodies need
/// the (allocating) anti-bot challenge scan or the curl fallback.
fn looks_textual(bytes: &[u8]) -> bool {
    matches!(
        bytes.iter().copied().find(|b| !b.is_ascii_whitespace()),
        Some(b'<') | Some(b'{') | Some(b'[')
    )
}

/// Fetch bytes through the Windows system `curl.exe` on a helper thread.
/// Hidden process (no console flash); `-g` disables URL globbing so bracketed
/// query keys like `order[chapter]=desc` arrive unchanged.
async fn curl_fetch_kind(
    url: &str,
    referer: Option<&str>,
    proxy: &str,
    kind: FetchKind,
) -> Result<Vec<u8>, String> {
    let url = url.to_string();
    let referer = referer.map(str::to_string);
    let proxy = proxy.trim().to_string();
    tokio::task::spawn_blocking(move || {
        let curl = if std::path::Path::new("C:\\Windows\\System32\\curl.exe").exists() {
            "C:\\Windows\\System32\\curl.exe"
        } else {
            "curl"
        };
        let mut cmd = std::process::Command::new(curl);
        cmd.args([
            "-g",
            "-sS",
            "-L",
            "--fail",
            "--compressed",
            "--max-time",
            "45",
            "-A",
            USER_AGENT,
        ]);
        if matches!(kind, FetchKind::Image) {
            cmd.args([
                "-H",
                "Accept: image/webp,image/png,image/jpeg,image/gif",
                "-H",
                "Sec-Fetch-Dest: image",
                "-H",
                "Sec-Fetch-Mode: no-cors",
                "-H",
                "Sec-Fetch-Site: cross-site",
            ]);
        }
        if let Some(r) = referer.as_deref() {
            cmd.args(["-e", r]);
        }
        if !proxy.is_empty() {
            cmd.args(["--proxy", &proxy]);
        }
        cmd.arg(&url);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let out = cmd.output().map_err(|e| format!("curl: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "curl: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(out.stdout)
    })
    .await
    .map_err(|e| format!("curl task: {e}"))?
}

/// Run the blocking CDP fetch on the blocking pool.
async fn browser_text(url: &str) -> Option<Result<Vec<u8>, String>> {
    if !crate::challenge::has_session(url) {
        return None;
    }
    let target = url.to_string();
    tokio::task::spawn_blocking(move || crate::challenge::browser_fetch_text(&target))
        .await
        .ok()
        .flatten()
}

async fn browser_bytes(url: &str) -> Option<Result<Vec<u8>, String>> {
    if !crate::challenge::has_session(url) {
        return None;
    }
    let target = url.to_string();
    tokio::task::spawn_blocking(move || crate::challenge::browser_fetch_bytes(&target))
        .await
        .ok()
        .flatten()
}

impl Default for NativeHttp {
    fn default() -> Self {
        Self::new()
    }
}

// -------------------------------------------------------------------- helpers

/// Stable positive id from a URL/path, so the same manga keeps its library entry.
pub fn hash_id(s: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h & 0x7fff_ffff_ffff_ffff) as i64
}

pub fn source(id: usize) -> Option<&'static SourceDef> {
    registry().iter().find(|s| s.id == id)
}

pub fn sources_for(nsfw_allowed: bool) -> Vec<&'static SourceDef> {
    registry()
        .iter()
        .filter(|s| s.status != "retired" && (nsfw_allowed || !s.nsfw))
        .collect()
}

/// Whether a source is allowed to appear in Browse, given the names the user
/// turned off. Unknown names are ignored; matching is case-insensitive.
pub fn source_enabled_by_config(name: &str, disabled: &[String]) -> bool {
    !disabled.iter().any(|s| s.eq_ignore_ascii_case(name))
}

/// The registry: API-backed first, then theme-driven sites, then the bespoke
/// native adapters added with the popular-source update.
pub fn registry() -> &'static [SourceDef] {
    static REG: OnceLock<Vec<SourceDef>> = OnceLock::new();
    REG.get_or_init(|| {
        let mut v = Vec::with_capacity(20);
        let mut push = |name, lang, nsfw, base, kind| {
            let id = v.len();
            v.push(SourceDef {
                id,
                status: "unverified",
                name,
                lang,
                nsfw,
                base,
                kind,
            });
        };

        // ---- JSON API sources (most reliable)
        push("MangaDex", "multi", false, "https://mangadex.org", Kind::MangaDex);
        push("Comick", "multi", false, "https://comick.dev", Kind::Comick);
        push("nhentai", "ja", true, "https://nhentai.net", Kind::Nhentai);

        // ---- Madara (WordPress manga theme)
        push(
            "KunManga",
            "en",
            false,
            "https://kunmanga.com",
            Kind::Madara(&MadaraCfg {
                popular: "/manga/page/{page}/?m_orderby=views",
                latest: "/manga/page/{page}/?m_orderby=latest",
                search: "/?s={query}&post_type=wp-manga",
            }),
        );
        push(
            "Toonily",
            "en",
            true,
            "https://toonily.com",
            Kind::Madara(&MadaraCfg {
                popular: "/serie/page/{page}/?m_orderby=views",
                latest: "/serie/page/{page}/?m_orderby=latest",
                search: "/?s={query}&post_type=wp-manga",
            }),
        );
        push(
            "Manga18fx",
            "en",
            true,
            "https://manga18fx.com/",
            Kind::Madara(&MadaraCfg {
                popular: "/manga/page/{page}/?m_orderby=views",
                latest: "/manga/page/{page}/?m_orderby=latest",
                search: "/?s={query}&post_type=wp-manga",
            }),
        );
        push(
            "ManhuaPlus",
            "en",
            false,
            "https://manhuaplus.com/",
            Kind::Madara(&MadaraCfg {
                popular: "/manga/page/{page}/?m_orderby=views",
                latest: "/manga/page/{page}/?m_orderby=latest",
                search: "/?s={query}&post_type=wp-manga",
            }),
        );
        push(
            "Coffee Manga",
            "en",
            false,
            "https://coffeemanga.moe",
            Kind::Madara(&MadaraCfg {
                popular: "/manga/page/{page}/?m_orderby=views",
                latest: "/manga/page/{page}/?m_orderby=latest",
                search: "/?s={query}&post_type=wp-manga",
            }),
        );
        push(
            "MangaTokki",
            "en",
            false,
            "https://mangatokki.com",
            Kind::Madara(&MadaraCfg {
                popular: "/manga/page/{page}/?m_orderby=views",
                latest: "/manga/page/{page}/?m_orderby=latest",
                search: "/?s={query}&post_type=wp-manga",
            }),
        );
        push(
            "MangaGG",
            "en",
            false,
            "https://mangagg.com/",
            Kind::Madara(&MadaraCfg {
                popular: "/comic/page/{page}/?m_orderby=views",
                latest: "/comic/page/{page}/?m_orderby=latest",
                search: "/?s={query}&post_type=wp-manga",
            }),
        );

        // ---- MangaStream-style sites
        push(
            "MangaKakalot",
            "en",
            false,
            "https://www.mangakakalot.gg/",
            Kind::Nato(&NatoCfg {
                popular: "/?page={page}",
                latest: "/?page={page}",
                search: "/search/story/{query}",
                chapters_api: "/api/manga/{slug}/chapters",
                // Reader pages live on the sister site; the direct Kakalot
                // reader is behind a Cloudflare challenge.
                chapter_url: "https://www.mangagoku.com/manga/{slug}/{chapter}",
            }),
        );
        push(
            "Nelomanga",
            "en",
            false,
            "https://nelomanga.com",
            Kind::Stream(&StreamCfg {
                popular: "/manga-list/views?page={page}",
                latest: "/manga-list/latest-manga?page={page}",
                search: "/search/story/{query}",
                item_hint: "item",
            }),
        );
        // MangaBuddy rebranded as Comizy; the site is a Next.js app backed by
        // api.comizy.io, so it uses the JSON parser rather than HTML heuristics.
        // Keep the trailing slash: Comizy's page CDN answers 403 when the
        // Referer is the bare origin without `/`, but 200 with `https://comizy.io/`.
        push("Comizy", "en", false, "https://comizy.io/", Kind::Comizy);
        push(
            "MangaPill",
            "en",
            false,
            "https://mangapill.com/",
            Kind::Stream(&StreamCfg {
                popular: "/chapters?page={page}",
                latest: "/chapters?page={page}",
                search: "/search?q={query}",
                item_hint: "manga-poster",
            }),
        );
        push(
            "MangaReader",
            "en",
            false,
            "https://mangareader.to",
            Kind::Stream(&StreamCfg {
                popular: "/most-popular?page={page}",
                latest: "/latest-updated?page={page}",
                search: "/search?keyword={query}",
                item_hint: "manga-poster",
            }),
        );
        push(
            "Bato",
            "multi",
            false,
            "https://bato.to",
            Kind::Stream(&StreamCfg {
                popular: "/search?sort=views_a&page={page}",
                latest: "/search?sort=update&page={page}",
                search: "/search?word={query}",
                item_hint: "item",
            }),
        );
        push(
            "HentaiFox",
            "ja",
            true,
            "https://hentaifox.com/",
            Kind::Stream(&StreamCfg {
                popular: "/pag/{page}/",
                latest: "/pag/{page}/?sort=latest",
                search: "/search/?q={query}",
                item_hint: "gal-item",
            }),
        );
        push(
            "IMHentai",
            "ja",
            true,
            "https://imhentai.xxx/",
            Kind::Stream(&StreamCfg {
                popular: "/popular/?page={page}",
                latest: "/",
                search: "/search/?key={query}",
                item_hint: "gallery",
            }),
        );
        push(
            "AsmHentai",
            "ja",
            true,
            "https://asmhentai.com/",
            Kind::Stream(&StreamCfg {
                popular: "/?page={page}",
                latest: "/?page={page}",
                search: "/search/?q={query}",
                item_hint: "item",
            }),
        );
        push(
            "3Hentai",
            "ja",
            true,
            "https://3hentai.net",
            Kind::Stream(&StreamCfg {
                popular: "/?page={page}",
                latest: "/?page={page}",
                search: "/search?q={query}",
                item_hint: "gallery",
            }),
        );
        // ---- Nato family (MangaNato / MangaKakalot / Natomanga / MangaGoku)
        // Appended at the end so every existing library entry keeps its source id.
        push(
            "MangaGoku",
            "en",
            false,
            "https://www.mangagoku.com/",
            Kind::Nato(&NatoCfg {
                popular: "/manga-list/hot-manga?page={page}",
                latest: "/manga-list/latest-manga?page={page}",
                search: "/search?q={query}",
                chapters_api: "/api/manga/{slug}/chapters",
                chapter_url: "/manga/{slug}/{chapter}",
            }),
        );
        push(
            "MangaNato",
            "en",
            false,
            "https://www.manganato.gg/",
            Kind::Nato(&NatoCfg {
                popular: "/manga-list/hot-manga?page={page}",
                latest: "/manga-list/latest-manga?page={page}",
                search: "/search/story/{query}",
                chapters_api: "/api/manga/{slug}/chapters",
                chapter_url: "/manga/{slug}/{chapter}",
            }),
        );
        push(
            "Natomanga",
            "en",
            false,
            "https://www.natomanga.com/",
            Kind::Nato(&NatoCfg {
                popular: "/?page={page}",
                latest: "/?page={page}",
                search: "/search/story/{query}",
                chapters_api: "/api/manga/{slug}/chapters",
                // Detail/reader are challenged on Natomanga itself; the same
                // chapter is served by its sister site MangaBats.
                chapter_url: "https://www.mangabats.com/manga/{slug}/{chapter}",
            }),
        );
        // ---- Extra Madara / Stream sites verified on this network.
        push(
            "ManhuaNext",
            "en",
            false,
            "https://manhuanext.com/",
            Kind::Madara(&MadaraCfg {
                popular: "/manga/page/{page}/?m_orderby=views",
                latest: "/manga/page/{page}/?m_orderby=latest",
                search: "/?s={query}&post_type=wp-manga",
            }),
        );
        push(
            "MangaRead",
            "en",
            false,
            "https://www.mangaread.org/",
            Kind::Madara(&MadaraCfg {
                popular: "/manga/page/{page}/?m_orderby=views",
                latest: "/manga/page/{page}/?m_orderby=latest",
                search: "/?s={query}&post_type=wp-manga",
            }),
        );
        push(
            "MangaBats",
            "en",
            false,
            "https://www.mangabats.com/",
            Kind::Nato(&NatoCfg {
                popular: "/?page={page}",
                latest: "/?page={page}",
                search: "/search/story/{query}",
                chapters_api: "/api/manga/{slug}/chapters",
                chapter_url: "/manga/{slug}/{chapter}",
            }),
        );
        // ---- Replacements / additions verified on this network (appended so
        // every existing source id, saved favourite and library entry keeps
        // pointing at the same site).
        push(
            "ManhuaHot",
            "en",
            false,
            "https://manhuahot.com/",
            Kind::Madara(&MadaraCfg {
                popular: "/manga/page/{page}/?m_orderby=views",
                latest: "/manga/page/{page}/?m_orderby=latest",
                search: "/?s={query}&post_type=wp-manga",
            }),
        );
        push(
            "AquaManga",
            "en",
            false,
            "https://aquamanga.io/",
            Kind::Madara(&MadaraCfg {
                popular: "/manga/page/{page}/?m_orderby=views",
                latest: "/manga/page/{page}/?m_orderby=latest",
                search: "/?s={query}&post_type=wp-manga",
            }),
        );
        push(
            "MangaDNA",
            "en",
            true,
            "https://mangadna.com/",
            Kind::Stream(&StreamCfg {
                popular: "/",
                latest: "/manga?page={page}",
                search: "/search?q={query}",
                item_hint: "manga",
            }),
        );
        push(
            "MangaHub",
            "en",
            true,
            "https://mangahub.io/",
            Kind::Stream(&StreamCfg {
                popular: "/popular/page/{page}",
                latest: "/new/page/{page}",
                search: "/search?q={query}",
                item_hint: "manga",
            }),
        );
        push(
            "MangaReader.site",
            "en",
            true,
            "https://mangareader.site/",
            Kind::Stream(&StreamCfg {
                popular: "/popular/page/{page}",
                latest: "/",
                search: "/search?q={query}",
                item_hint: "manga-poster",
            }),
        );
        // ---- Popular sources from the current Keiyoushi index, implemented
        // as bespoke native adapters. Appended after every existing entry so
        // all older source ids, favourites and downloads keep their meaning.
        push(
            "MANGA Plus by SHUEISHA",
            "en",
            false,
            "https://mangaplus.shueisha.co.jp/",
            Kind::MangaPlus,
        );
        push(
            "Webtoons.com",
            "en",
            false,
            "https://www.webtoons.com/",
            Kind::Webtoons,
        );
        push(
            "Asura Scans",
            "en",
            false,
            "https://asurascans.com/",
            Kind::Asura,
        );
        push(
            "Flame Comics",
            "en",
            false,
            "https://flamecomics.xyz/",
            Kind::Flame,
        );
        push(
            "MangaDot",
            "en",
            false,
            "https://mangadot.to/",
            Kind::MangaDot,
        );
        push(
            "MangaK",
            "en",
            true,
            "https://mangak.io/",
            Kind::MangaK,
        );
        push(
            "TCB Scans",
            "en",
            false,
            "https://tcbonepiecechapters.com/",
            Kind::Tcb,
        );
        // Dead, closed or Cloudflare-only origins stay in the registry so old
        // library ids remain stable, but are hidden from Browse/selftest.
        const RETIRED: [&str; 9] = [
            "Comick",
            "KunManga",
            "Toonily",
            "Coffee Manga",
            "MangaTokki",
            "Nelomanga",
            "MangaReader",
            "Bato",
            "3Hentai",
        ];
        // Active sources below passed the live listing -> chapters -> pages
        // check; status only drives the green availability dot in the UI.
        for src in v.iter_mut() {
            if RETIRED.contains(&src.name) {
                src.status = "retired";
            } else {
                src.status = "verified";
            }
        }
        v
    })
}

// ---------------------------------------------------------------- public API

pub async fn listing(
    http: &NativeHttp,
    src: &SourceDef,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<Vec<Manga>, String> {
    src.listing(http, mode, page, query).await
}

/// Like [`listing`], but also returns whether the source reported another
/// page. Browse uses this for Load more; the self-test only needs the titles.
pub async fn listing_page(
    http: &NativeHttp,
    src: &SourceDef,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<(Vec<Manga>, bool), String> {
    src.listing_batch(http, mode, page, query).await
}

pub async fn details(http: &NativeHttp, src: &SourceDef, url: &str) -> Result<Manga, String> {
    src.details(http, url).await
}

pub async fn chapters(
    http: &NativeHttp,
    src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    src.chapters(http, url).await
}

pub async fn pages(http: &NativeHttp, src: &SourceDef, url: &str) -> Result<Vec<String>, String> {
    src.pages(http, url).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_sources_are_appended_without_shifting_existing_ids() {
        let appended = [
            (31, "MANGA Plus by SHUEISHA"),
            (32, "Webtoons.com"),
            (33, "Asura Scans"),
            (34, "Flame Comics"),
            (35, "MangaDot"),
            (36, "MangaK"),
            (37, "TCB Scans"),
        ];
        for (id, name) in appended {
            let src = source(id).expect("appended source id");
            assert_eq!(src.name, name);
            assert_eq!(src.status, "verified");
            assert_eq!(src.id, id);
        }
        // Existing entries keep their original ids.
        assert_eq!(source(0).unwrap().name, "MangaDex");
        assert_eq!(source(1).unwrap().name, "Comick");
        assert_eq!(source(2).unwrap().name, "nhentai");
        assert!(sources_for(true).iter().any(|s| s.name == "Asura Scans"));
        // MangaK is an adult/mixed aggregator and follows the NSFW setting;
        // the other six additions are general-audience sources.
        assert!(!sources_for(false).iter().any(|s| s.name == "MangaK"));
        for name in [
            "MANGA Plus by SHUEISHA",
            "Webtoons.com",
            "Asura Scans",
            "Flame Comics",
            "MangaDot",
            "TCB Scans",
        ] {
            assert!(sources_for(false).iter().any(|s| s.name == name));
        }
        // TCB Scans has no Latest feed, matching its Keiyoushi extension.
        assert!(!source(37).unwrap().supports_latest());
        for id in [31, 32, 33, 34, 35, 36] {
            assert!(source(id).unwrap().supports_latest());
        }
    }

    #[test]
    fn source_visibility_matching_is_case_insensitive() {
        let off = vec!["Webtoons.com".to_string(), "MANGA Plus by SHUEISHA".to_string()];
        assert!(!source_enabled_by_config("webtoons.com", &off));
        assert!(!source_enabled_by_config("manga plus by shueisha", &off));
        assert!(source_enabled_by_config("Asura Scans", &off));
        assert!(source_enabled_by_config("Asura Scans", &[]));
    }
}
