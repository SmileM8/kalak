//! Anti-bot challenge hand-off.
//!
//! Some sources answer with a browser check instead of content: MangaDex's
//! PoWBlock page (`mangadex.org/edge/challenge`), Cloudflare's "Just a moment",
//! and similar. `reqwest` cannot execute those scripts, so when a response looks
//! like a challenge this module opens a **small Chromium window** (Edge, or
//! Chrome if Edge is missing) on the exact URL, lets the browser clear it, and
//! harvests its cookies over the DevTools protocol.
//!
//! Cookies are enough for checks that only bind to IP/UA (MangaDex). Aggressive
//! Cloudflare sites also bind `cf_clearance` to the browser's TLS fingerprint,
//! which `reqwest` cannot reproduce; for those the solved browser is kept alive
//! and page/image requests are fetched *through* it with `Runtime.evaluate`, so
//! the TLS fingerprint is the browser's. The window stays open until the user
//! closes it or the app exits.
//!
//! A window is only opened for document/API requests, never as a side effect of
//! a single failed image.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long a solved check is trusted before another window may be opened for
/// the same host after a failed retry.
const RETRY_COOLDOWN: Duration = Duration::from_secs(120);
/// Give up waiting for the user/browser after this long.
const SOLVE_TIMEOUT: Duration = Duration::from_secs(300);

type Ws = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    #[serde(default = "root_path")]
    pub path: String,
    #[serde(default)]
    pub secure: bool,
}

fn root_path() -> String {
    "/".to_string()
}

#[derive(Default, Serialize, Deserialize)]
struct Jar {
    #[serde(default)]
    cookies: Vec<Cookie>,
    /// Browser UA observed when a site's challenge was solved. Cloudflare binds
    /// clearance to this string, so replay requests must send the same one.
    #[serde(default)]
    uas: HashMap<String, String>,
}

/// A browser that has cleared a challenge and stays available as a transport.
struct Session {
    host: String,
    port: u16,
    url: String,
    ws: Mutex<Ws>,
    child: Mutex<Option<Child>>,
    profile: PathBuf,
    next_id: AtomicU64,
}

static JAR: OnceLock<Mutex<Jar>> = OnceLock::new();
static ACTIVE: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static ATTEMPTS: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
static SOLVE_LOCK: Mutex<()> = Mutex::new(());
static SESSIONS: OnceLock<Mutex<HashMap<String, Arc<Session>>>> = OnceLock::new();
/// Hosts whose browser check already succeeded in this process, with the time.
/// A failed replay must not open a second/third window in quick succession; the
/// user verifies once and gets an error instead of an endless loop. After
/// `SOLVE_REUSE` a new session (e.g. after a cookie expiry) may open a window.
static SOLVED_ONCE: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
const SOLVE_REUSE: Duration = Duration::from_secs(600);

fn solved_once() -> &'static Mutex<HashMap<String, Instant>> {
    SOLVED_ONCE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn jar() -> &'static Mutex<Jar> {
    JAR.get_or_init(|| Mutex::new(load_jar()))
}
fn active_slot() -> &'static Mutex<Option<String>> {
    ACTIVE.get_or_init(|| Mutex::new(None))
}
fn attempts() -> &'static Mutex<HashMap<String, Instant>> {
    ATTEMPTS.get_or_init(|| Mutex::new(HashMap::new()))
}
fn sessions() -> &'static Mutex<HashMap<String, Arc<Session>>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cookies_path() -> PathBuf {
    crate::store::root().join("state").join("cookies.json")
}

fn load_jar() -> Jar {
    std::fs::read(cookies_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_jar(j: &Jar) {
    let _ = crate::store::write_json(&cookies_path(), j);
}

fn site_domain(host: &str) -> String {
    let h = host.trim().trim_start_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = h.split('.').collect();
    if labels.len() >= 2 {
        format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1])
    } else {
        h
    }
}

fn host_path(url: &str) -> (String, String) {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let (host, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host
        .rsplit('@')
        .next()
        .unwrap_or(host)
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    (host, format!("/{tail}"))
}

/// User-Agent to use for a challenged site, if a browser established one.
pub fn ua_for(url: &str) -> Option<String> {
    let site = site_domain(&host_path(url).0);
    jar().lock().ok()?.uas.get(&site).cloned()
}

/// `Cookie` header for a URL, or `None` when the jar is empty for that site.
pub fn cookie_header(url: &str) -> Option<String> {
    let (host, path) = host_path(url);
    let site = site_domain(&host);
    let guard = jar().lock().ok()?;
    let mut parts: Vec<String> = Vec::new();
    for c in &guard.cookies {
        if c.name.is_empty() || site_domain(&c.domain) != site {
            continue;
        }
        if !path.starts_with(&c.path) {
            continue;
        }
        let pair = format!("{}={}", c.name, c.value);
        if parts.iter().any(|p| p.starts_with(&format!("{}=", c.name))) {
            continue;
        }
        parts.push(pair);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("; "))
    }
}

fn merge(j: &mut Jar, list: Vec<Cookie>) {    for c in list {
        if let Some(old) = j.cookies.iter_mut().find(|o| {
            o.name == c.name
                && site_domain(&o.domain) == site_domain(&c.domain)
                && o.path == c.path
        }) {
            *old = c;
        } else {
            j.cookies.push(c);
        }
    }
    // Keep the file small even after months of browsing.
    if j.cookies.len() > 500 {
        let excess = j.cookies.len() - 500;
        j.cookies.drain(0..excess);
    }
}

/// Read `Set-Cookie` headers from a response (the challenge sets its cookie on
/// the final redirect, which is exactly the response we see).
pub fn ingest_set_cookie(headers: &reqwest::header::HeaderMap, url: &str) {
    let (host, _) = host_path(url);
    let mut new = Vec::new();
    for value in headers.get_all(reqwest::header::SET_COOKIE).iter() {
        let Ok(text) = value.to_str() else {
            continue;
        };
        let mut parts = text.split(';');
        let Some(pair) = parts.next() else {
            continue;
        };
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let mut domain = host.clone();
        let mut path = "/".to_string();
        let mut secure = false;
        for attr in parts {
            let attr = attr.trim();
            let lower = attr.to_ascii_lowercase();
            if lower.starts_with("domain=") {
                domain = attr[7..].trim().to_ascii_lowercase();
            } else if lower.starts_with("path=") {
                path = attr[5..].trim().to_string();
            } else if lower == "secure" {
                secure = true;
            }
        }
        new.push(Cookie {
            name: name.to_string(),
            value: value.trim().to_string(),
            domain,
            path,
            secure,
        });
    }
    if new.is_empty() {
        return;
    }
    if let Ok(mut guard) = jar().lock() {
        merge(&mut guard, new);
        save_jar(&guard);
    }
}

/// True when a response body is an anti-bot interstitial rather than content.
pub fn looks_like_challenge(body: &[u8]) -> bool {
    let head = &body[..body.len().min(200_000)];
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    if text.is_empty() {
        return false;
    }
    // Deliberately specific: Cloudflare injects `challenge-platform` scripts
    // into perfectly normal pages, so that string must NOT be treated as a
    // challenge. These markers only appear on the interstitial itself.
    [
        "mangadex.org/edge/challenge",
        "challenge-assets/challenge.js",
        "browser verification",
        "cf_chl_opt",
        "<title>just a moment",
        "verifying you are human",
        "checking your browser before accessing",
        "enable javascript and cookies to continue",
        "attention required! | cloudflare",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

/// Host of the check currently running, for the UI status line.
pub fn active_host() -> Option<String> {
    active_slot().lock().ok().and_then(|g| g.clone())
}

/// Host of a live browser-session transport, if any.
pub fn session_host() -> Option<String> {
    sessions()
        .lock()
        .ok()
        .and_then(|s| s.keys().next().cloned())
}

fn set_active(host: Option<String>) {
    if let Ok(mut guard) = active_slot().lock() {
        *guard = host;
    }
}

fn log(text: &str) {
    use std::io::Write as _;
    let path = crate::store::root().join("kalak.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "[{}] challenge: {text}", crate::store::now_secs());
    }
}

/// Open the small browser, wait for the check to clear, and store its cookies.
/// Returns `true` when the browser is kept as a live transport (Cloudflare,
/// where cookies alone cannot be replayed by reqwest).
pub fn authorize_blocking(url: &str, user_agent: &str, proxy: &str) -> Result<bool, String> {
    if std::env::var("KALAK_NO_BROWSER_CHECK").is_ok() {
        return Err("browser check disabled by KALAK_NO_BROWSER_CHECK".to_string());
    }
    let host = host_path(url).0;
    if host.is_empty() {
        return Err("cannot identify the site that needs a browser check".to_string());
    }
    if let Some(session) = lookup_session(&host) {
        if session.alive() {
            return Ok(true);
        }
        remove_session(&session.host);
    }
    // Never open a second window for a site whose check already succeeded in
    // this run. If the replay still fails, report it once and let the user
    // restart kalak — a verification loop is worse than an error.
    if let Ok(done) = solved_once().lock() {
        if let Some(at) = done.get(&host) {
            if at.elapsed() < SOLVE_REUSE {
                return Err(format!(
                    "{host}'s browser check was already solved in this session; try again in {} minutes or restart kalak",
                    (SOLVE_REUSE - at.elapsed()).as_secs() / 60 + 1
                ));
            }
        }
    }
    // One window at a time; `try_lock` keeps concurrent requests from opening a
    // second browser while the first check is still running.
    let Ok(_only_one) = SOLVE_LOCK.try_lock() else {
        return Err("another browser check is already open — finish that window first".to_string());
    };
    if let Some(current) = active_host() {
        return Err(format!(
            "another browser check is already open for {current}"
        ));
    }
    {
        let mut tries = attempts().lock().map_err(|_| "challenge state locked")?;
        if let Some(last) = tries.get(&host) {
            if last.elapsed() < RETRY_COOLDOWN {
                return Err(format!(
                    "{host} still requires a browser check — complete the window that opened, then retry"
                ));
            }
        }
        tries.insert(host.clone(), Instant::now());
    }

    set_active(Some(host.clone()));
    log(&format!("opening browser for {url}"));
    let outcome = solve(url, user_agent, proxy);
    set_active(None);

    let solved = match outcome {
        Ok(s) => s,
        Err(e) => {
            log(&format!("failed for {host}: {e}"));
            return Err(e);
        }
    };
    if let Ok(mut done) = solved_once().lock() {
        done.insert(host.clone(), Instant::now());
    }

    // The challenge window also loads ad/tracker domains; keep only the cookies
    // that belong to the site we are clearing.
    let site = site_domain(&host);
    let cookies: Vec<Cookie> = solved
        .cookies
        .iter()
        .filter(|c| site_domain(&c.domain) == site)
        .cloned()
        .collect();
    // Cloudflare binds clearance to the browser's TLS fingerprint, so reqwest
    // cannot replay those cookies. Keep the solved browser as a transport.
    let cloudflare = solved.cookies.iter().any(|c| {
        c.name == "cf_clearance" || c.name == "__cf_bm" || c.name.starts_with("cf_chl")
    });
    let no_site_cookies = cookies.is_empty();
    if let Ok(mut guard) = jar().lock() {
        if !no_site_cookies {
            merge(&mut guard, cookies);
        }
        if !solved.ua.is_empty() {
            guard.uas.insert(site.clone(), solved.ua.clone());
        }
        save_jar(&guard);
    }

    if cloudflare || no_site_cookies {
        let session = Arc::new(Session {
            host: host.clone(),
            port: solved.port,
            url: url.to_string(),
            ws: Mutex::new(solved.ws),
            child: Mutex::new(Some(solved.child)),
            profile: solved.profile,
            next_id: AtomicU64::new(1),
        });
        if let Ok(mut map) = sessions().lock() {
            map.insert(host.clone(), session);
        }
        log(&format!("solved {host}; keeping the browser as a transport"));
        Ok(true)
    } else {
        solved.close();
        log(&format!("solved {host}; cookies stored"));
        Ok(false)
    }
}

/// True when a live browser session can transport requests for this URL.
pub fn has_session(url: &str) -> bool {
    lookup_session(&host_path(url).0).is_some()
}

/// Fetch a page/JSON URL through a live browser session.
/// `None` = no session for this site.
pub fn browser_fetch_text(url: &str) -> Option<Result<Vec<u8>, String>> {
    let session = lookup_session(&host_path(url).0)?;
    let result = session.fetch_text(url);
    if result.is_err() {
        remove_session(&session.host);
    }
    Some(result)
}

/// Fetch image bytes through a live browser session.
/// `None` = no session for this site.
pub fn browser_fetch_bytes(url: &str) -> Option<Result<Vec<u8>, String>> {
    let session = lookup_session(&host_path(url).0)?;
    let result = session.fetch_bytes(url);
    if result.is_err() {
        remove_session(&session.host);
    }
    Some(result)
}

/// Close every kept browser (app exit).
pub fn close_all() {
    if let Some(map) = SESSIONS.get() {
        if let Ok(mut map) = map.lock() {
            for (_, session) in map.drain() {
                session.close();
            }
        }
    }
}

fn lookup_session(host: &str) -> Option<Arc<Session>> {
    let site = site_domain(host);
    let map = sessions().lock().ok()?;
    map.iter()
        .find(|(h, _)| site_domain(h) == site)
        .map(|(_, s)| s.clone())
}

fn remove_session(host: &str) {
    let removed = sessions().lock().ok().and_then(|mut m| m.remove(host));
    if let Some(session) = removed {
        session.close();
    }
}

impl Session {
    fn alive(&self) -> bool {
        let Ok(mut child) = self.child.lock() else {
            return false;
        };
        match child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn close(&self) {
        if let Ok(mut child) = self.child.lock() {
            if let Some(mut c) = child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        let _ = std::fs::remove_dir_all(&self.profile);
    }

    /// Fetch a page by navigating the challenge window to it. A subresource
    /// `fetch()` of a Cloudflare-protected route can hang (the challenge expects
    /// a top-level navigation); navigating is what a real browser does and it
    /// follows redirects such as Toonily's /webtoon/ -> /serie/.
    fn fetch_text(&self, url: &str) -> Result<Vec<u8>, String> {
        let _ = self.command("Page.navigate", json!({ "url": url }))?;
        std::thread::sleep(Duration::from_millis(400));
        // The navigation can replace the page target.
        let _ = self.reconnect();

        let deadline = Instant::now() + Duration::from_secs(60);
        let mut last;
        loop {
            let state = self.evaluate_with_retry(
                "JSON.stringify({ready:document.readyState,href:location.href,title:document.title,text:document.body?document.body.innerText.slice(0,400):''})",
            )?;
            let raw = state.as_str().unwrap_or("{}");
            let value: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
            let ready = value.get("ready").and_then(Value::as_str).unwrap_or("");
            let href = value.get("href").and_then(Value::as_str).unwrap_or("");
            let title = value.get("title").and_then(Value::as_str).unwrap_or("");
            let body = value.get("text").and_then(Value::as_str).unwrap_or("");
            last = format!("{href} · {title}");
            if ready == "complete" && !still_checking(href, body) {
                break;
            }
            if Instant::now() > deadline {
                return Err(format!(
                    "the browser page did not finish loading ({last}) — finish any verification in the challenge window"
                ));
            }
            std::thread::sleep(Duration::from_millis(600));
        }

        let value = self.evaluate_with_retry(
            "((document.contentType||'').indexOf('json')>=0 || (document.contentType||'').indexOf('text/plain')>=0) ? (document.body?document.body.innerText:'') : (document.documentElement?document.documentElement.outerHTML:'')",
        )?;
        let text = value.as_str().unwrap_or("");
        if text.is_empty() {
            return Err("the browser returned an empty page".to_string());
        }
        Ok(text.as_bytes().to_vec())
    }

    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
        let target = serde_json::to_string(url).map_err(|e| e.to_string())?;
        // FileReader avoids the `String.fromCharCode(...bigArray)` stack limit.
        // The window is a throw-away profile launched with --disable-web-security,
        // so cross-origin CDN images can be read too.
        let expr = format!(
            "fetch({target},{{credentials:'include'}}).then(r=>r.blob()).then(b=>new Promise((res,rej)=>{{const fr=new FileReader();fr.onload=()=>res(fr.result);fr.onerror=()=>rej(fr.error);fr.readAsDataURL(b);}})).catch(e=>({{error:String(e)}}))"
        );
        let value = self.evaluate_with_retry(&expr)?;
        if let Some(error) = value.get("error").and_then(Value::as_str) {
            return Err(format!("browser image fetch failed: {error}"));
        }
        let data = value
            .as_str()
            .ok_or("browser returned no image data")?;
        let (head, payload) = data.split_once(',').ok_or("malformed image data")?;
        if !head.starts_with("data:image/") {
            return Err("browser returned a non-image response".to_string());
        }
        data_encoding::BASE64
            .decode(payload.as_bytes())
            .map_err(|e| e.to_string())
    }

    /// A navigation can replace the page target after the challenge was solved;
    /// in that case the stored websocket stops answering. Re-resolve the
    /// current target and retry once instead of failing the whole request.
    fn evaluate_with_retry(&self, expr: &str) -> Result<Value, String> {
        match self.evaluate(expr) {
            Ok(value) => Ok(value),
            Err(first) => {
                log(&format!("reconnecting browser session: {first}"));
                self.reconnect()?;
                self.evaluate(expr)
            }
        }
    }

    fn reconnect(&self) -> Result<(), String> {
        let target = wait_for_page_timeout(self.port, &self.url, Duration::from_secs(3))?;
        let (fresh, _) =
            tungstenite::connect(&target).map_err(|e| format!("browser reconnect failed: {e}"))?;
        if let tungstenite::stream::MaybeTlsStream::Plain(stream) = fresh.get_ref() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        }
        let mut slot = self.ws.lock().map_err(|_| "browser session locked")?;
        *slot = fresh;
        Ok(())
    }

    fn evaluate(&self, expr: &str) -> Result<Value, String> {
        let result = self.command(
            "Runtime.evaluate",
            json!({ "expression": expr, "awaitPromise": true, "returnByValue": true }),
        )?;
        Ok(result
            .pointer("/result/value")
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// Send one CDP command and wait for its id, skipping protocol events.
    fn command(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let params = if params.is_object() { params } else { json!({}) };
        let message = json!({ "id": id, "method": method, "params": params });

        let mut ws = self.ws.lock().map_err(|_| "browser session locked")?;
        ws.send(tungstenite::Message::Text(message.to_string().into()))
            .map_err(|e| e.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match ws.read() {
                Ok(tungstenite::Message::Text(text)) => {
                    let _ = ws.flush();
                    if let Ok(v) = serde_json::from_str::<Value>(text.as_str()) {
                        if v.get("id").and_then(Value::as_u64) == Some(id) {
                            if let Some(error) = v.get("error") {
                                return Err(format!("devtools: {error}"));
                            }
                            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                        }
                    }
                }
                Ok(tungstenite::Message::Binary(bytes)) => {
                    let _ = ws.flush();
                    if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                        if v.get("id").and_then(Value::as_u64) == Some(id) {
                            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                        }
                    }
                }
                Ok(_) => {
                    let _ = ws.flush();
                }
                Err(tungstenite::Error::Io(e))
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    if Instant::now() > deadline {
                        return Err("browser session timed out".to_string());
                    }
                    continue;
                }
                Err(e) => return Err(format!("browser session closed: {e}")),
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

/// Chromium wants `socks5://host:port` (remote DNS is the default for SOCKS5);
/// kalak writes `socks5h://` to be explicit.
fn chromium_proxy(proxy: &str) -> Option<String> {
    let proxy = proxy.trim();
    if proxy.is_empty() {
        return None;
    }
    for prefix in ["socks5h://", "socks5://"] {
        if let Some(rest) = proxy.strip_prefix(prefix) {
            return Some(format!("socks5://{rest}"));
        }
    }
    if proxy.starts_with("http://") || proxy.starts_with("https://") {
        return Some(proxy.to_string());
    }
    Some(format!("socks5://{proxy}"))
}

fn find_browser() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("KALAK_BROWSER") {
        let path = PathBuf::from(custom);
        if path.is_file() {
            return Some(path);
        }
    }
    // Prefer Chrome: Cloudflare's managed challenge behaves most reliably in
    // it, and it is what most users already have installed.
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(value) = std::env::var_os(var) {
            roots.push(PathBuf::from(value));
        }
    }
    for exe in [
        "Google/Chrome/Application/chrome.exe",
        "Microsoft/Edge/Application/msedge.exe",
        "Chromium/Application/chrome.exe",
    ] {
        for root in &roots {
            let path = root.join(exe);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn free_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    drop(listener);
    Ok(port)
}

/// A just-solved browser window: cookies plus the still-open transport.
struct Solved {
    cookies: Vec<Cookie>,
    ws: Ws,
    child: Child,
    profile: PathBuf,
    ua: String,
    port: u16,
}

impl Solved {
    fn close(self) {
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

fn solve(url: &str, _user_agent: &str, proxy: &str) -> Result<Solved, String> {
    let exe = find_browser().ok_or(
        "no Edge or Chrome found — install one, or set KALAK_BROWSER to its exe",
    )?;
    let port = free_port()?;
    let runtime = crate::store::root().join("runtime");
    // A unique profile cannot be locked by a browser left over from a previous
    // crash. Clear stale ones (best effort) so they do not accumulate.
    if let Ok(rd) = std::fs::read_dir(&runtime) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("challenge-") {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let profile = runtime.join(format!("challenge-{port}"));
    std::fs::create_dir_all(&profile).map_err(|e| format!("profile dir: {e}"))?;

    let mut cmd = Command::new(&exe);
    cmd.args([
        format!("--remote-debugging-port={port}"),
        "--remote-debugging-address=127.0.0.1".to_string(),
        "--remote-allow-origins=*".to_string(),
        format!("--user-data-dir={}", profile.display()),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-features=msEdgeFirstRunExperience,msImplicitSignin".to_string(),
        "--disable-session-crashed-bubble".to_string(),
        "--hide-crash-restore-bubble".to_string(),
        // This profile is a throw-away transport, never a logged-in browser.
        // Relaxing web security lets a page fetch cross-origin CDN images whose
        // bytes we need to hand back to the reader/downloader.
        "--disable-web-security".to_string(),
        "--disable-site-isolation-trials".to_string(),
        format!("--app={url}"),
        "--window-size=560,780".to_string(),
        "--window-position=340,80".to_string(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    if let Some(proxy) = chromium_proxy(proxy) {
        cmd.arg(format!("--proxy-server={proxy}"));
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;

    match watch(port, url) {
        Ok((cookies, ws, ua)) => Ok(Solved {
            cookies,
            ws,
            child,
            profile,
            ua,
            port,
        }),
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&profile);
            Err(e)
        }
    }
}

/// Connect to the DevTools endpoint, poll the page URL + cookies, and return the
/// cookies once the challenge page has been left behind.
fn watch(port: u16, url: &str) -> Result<(Vec<Cookie>, Ws, String), String> {
    let mut target = wait_for_page(port, url)?;
    let (mut ws, _) =
        tungstenite::connect(&target).map_err(|e| format!("browser debug connection failed: {e}"))?;
    if let tungstenite::stream::MaybeTlsStream::Plain(stream) = ws.get_ref() {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    }

    // The browser keeps its native UA: overriding it would make
    // `navigator.userAgentData` disagree with the UA string, which Cloudflare
    // treats as a bot. Store the real UA and send it with replay requests.
    let ua = eval_value(&mut ws, "navigator.userAgent")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();

    let mut next_id = 1u64;
    let deadline = Instant::now() + SOLVE_TIMEOUT;
    let mut last_url = String::new();
    let mut last_page = String::new();
    let mut cookies: Vec<Cookie> = Vec::new();
    let mut settled_at: Option<Instant> = None;

    while Instant::now() < deadline {
        // Chromium can recreate the page target during a cross-process
        // navigation (very common with Cloudflare). Reconnect to the current
        // target instead of querying a stale execution context.
        if let Ok(found) = wait_for_page_timeout(port, url, Duration::from_millis(250)) {
            if found != target {
                if let Ok((fresh, _)) = tungstenite::connect(&found) {
                    if let tungstenite::stream::MaybeTlsStream::Plain(stream) = fresh.get_ref() {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    }
                    ws = fresh;
                    target = found;
                    log("reconnected to the navigated challenge page");
                }
            }
        }

        let (url_id, cookie_id, page_id) = (next_id, next_id + 1, next_id + 2);
        next_id += 3;
        send(
            &mut ws,
            json!({
                "id": url_id,
                "method": "Runtime.evaluate",
                "params": { "expression": "location.href", "returnByValue": true }
            }),
        )?;
        send(
            &mut ws,
            json!({ "id": cookie_id, "method": "Network.getAllCookies" }),
        )?;
        send(
            &mut ws,
            json!({
                "id": page_id,
                "method": "Runtime.evaluate",
                "params": {
                    "expression": "document.title + ' | ' + (document.body ? document.body.innerText.slice(0, 800) : '')",
                    "returnByValue": true
                }
            }),
        )?;

        let mut got_url = false;
        let mut got_cookies = false;
        let mut got_page = false;
        let inner = Instant::now() + Duration::from_secs(3);
        while Instant::now() < inner && !(got_url && got_cookies && got_page) {
            match ws.read() {
                Ok(tungstenite::Message::Text(text)) => {
                    let _ = ws.flush();
                    if let Ok(v) = serde_json::from_str::<Value>(text.as_str()) {
                        match v.get("id").and_then(Value::as_u64) {
                            Some(id) if id == url_id => {
                                if let Some(url) = v.pointer("/result/result/value").and_then(Value::as_str)
                                {
                                    last_url = url.to_string();
                                }
                                got_url = true;
                            }
                            Some(id) if id == cookie_id => {
                                merge_cookies(&mut cookies, parse_cookies(v.pointer("/result/cookies")));
                                got_cookies = true;
                            }
                            Some(id) if id == page_id => {
                                if let Some(page) =
                                    v.pointer("/result/result/value").and_then(Value::as_str)
                                {
                                    last_page = page.to_string();
                                }
                                got_page = true;
                            }
                            _ => {}
                        }
                    }
                }
                Ok(tungstenite::Message::Binary(bytes)) => {
                    let _ = ws.flush();
                    if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                        if v.get("id").and_then(Value::as_u64) == Some(cookie_id) {
                            merge_cookies(&mut cookies, parse_cookies(v.pointer("/result/cookies")));
                            got_cookies = true;
                        }
                    }
                }
                Ok(_) => {
                    let _ = ws.flush();
                }
                Err(tungstenite::Error::Io(e))
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(e) => {
                    return Err(format!(
                        "the browser check window was closed before it finished ({e})"
                    ))
                }
            }
        }

        if got_url && got_cookies && got_page && is_solved(&last_url, &last_page, &cookies) {
            match settled_at {
                // `cf_clearance` may only appear after the interstitial has
                // finished; if it is already there we can leave immediately.
                Some(_) if cookies.iter().any(|c| c.name == "cf_clearance") => {
                    return Ok((cookies, ws, ua));
                }
                Some(at) if at.elapsed() >= Duration::from_secs(10) => {
                    return Ok((cookies, ws, ua));
                }
                None => {
                    settled_at = Some(Instant::now());
                    let title = last_page.lines().next().unwrap_or("").trim();
                    log(&format!(
                        "check cleared at {last_url} (title “{title}”, {} cookie(s) so far)",
                        cookies.len()
                    ));
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(1200));
    }
    Err("timed out waiting for the browser check (5 minutes)".to_string())
}

fn merge_cookies(into: &mut Vec<Cookie>, list: Vec<Cookie>) {
    for c in list {
        if let Some(old) = into
            .iter_mut()
            .find(|o| o.name == c.name && o.path == c.path)
        {
            *old = c;
        } else {
            into.push(c);
        }
    }
}

fn still_checking(url: &str, page: &str) -> bool {
    let url = url.to_ascii_lowercase();
    let on_challenge = url.contains("/challenge")
        || url.contains("challenge-platform")
        || url.contains("challenge_platform")
        || url.contains("challenge-assets")
        || url.contains("powblock=")
        || url.contains("cdn-cgi/");
    if on_challenge {
        return true;
    }
    let page = page.to_ascii_lowercase();
    [
        "just a moment",
        "performing security verification",
        "verifying you are human",
        "checking your browser",
        "enable javascript and cookies",
        "browser verification",
        "security service to protect",
        "attention required",
    ]
    .iter()
    .any(|marker| page.contains(marker))
}

fn is_solved(url: &str, page: &str, cookies: &[Cookie]) -> bool {
    if url.is_empty() || url == "about:blank" {
        return false;
    }
    if page.trim().chars().count() < 10 {
        // Blank/still-navigating pages are not a solved challenge.
        return false;
    }
    !still_checking(url, page) && !cookies.is_empty()
}

/// Evaluate an expression and return its JSON value.
fn eval_value(ws: &mut Ws, expression: &str) -> Option<Value> {
    let id = 7_000_001u64;
    send(
        ws,
        json!({
            "id": id,
            "method": "Runtime.evaluate",
            "params": { "expression": expression, "returnByValue": true }
        }),
    )
    .ok()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match ws.read() {
            Ok(tungstenite::Message::Text(text)) => {
                let _ = ws.flush();
                if let Ok(v) = serde_json::from_str::<Value>(text.as_str()) {
                    if v.get("id").and_then(Value::as_u64) == Some(id) {
                        return v.pointer("/result/result/value").cloned();
                    }
                }
            }
            Ok(_) => {
                let _ = ws.flush();
            }
            Err(tungstenite::Error::Io(e))
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                if Instant::now() > deadline {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

fn parse_cookies(v: Option<&Value>) -> Vec<Cookie> {
    let Some(list) = v.and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|c| {
            let name = c.get("name").and_then(Value::as_str)?;
            let value = c.get("value").and_then(Value::as_str)?;
            let domain = c.get("domain").and_then(Value::as_str)?;
            Some(Cookie {
                name: name.to_string(),
                value: value.to_string(),
                domain: domain.to_string(),
                path: c
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("/")
                    .to_string(),
                secure: c.get("secure").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

fn send(ws: &mut Ws, value: Value) -> Result<(), String> {
    ws.send(tungstenite::Message::Text(value.to_string().into()))
        .map_err(|e| e.to_string())
}

fn wait_for_page(port: u16, wanted: &str) -> Result<String, String> {
    wait_for_page_timeout(port, wanted, Duration::from_secs(30))
}

fn wait_for_page_timeout(port: u16, wanted: &str, timeout: Duration) -> Result<String, String> {
    let wanted_site = site_domain(&host_path(wanted).0);
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(body) = http_get(port, "/json/list") {
            if let Ok(Value::Array(targets)) = serde_json::from_str::<Value>(&body) {
                // Prefer the challenge page itself; a fresh Edge profile can
                // also expose an about:blank page next to it.
                let mut fallback = None;
                for target in &targets {
                    let kind = target.get("type").and_then(Value::as_str).unwrap_or("");
                    if kind != "page" {
                        continue;
                    }
                    let Some(ws) = target.get("webSocketDebuggerUrl").and_then(Value::as_str) else {
                        continue;
                    };
                    let page_url = target.get("url").and_then(Value::as_str).unwrap_or("");
                    if page_url != "about:blank"
                        && site_domain(&host_path(page_url).0) == wanted_site
                    {
                        return Ok(ws.to_string());
                    }
                    fallback.get_or_insert(ws.to_string());
                }
                if let Some(ws) = fallback {
                    return Ok(ws);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err("the browser did not expose its debug port".to_string())
}

fn http_get(port: u16, path: &str) -> Result<String, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_millis(800)).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    // Chromium's DevTools HTTP server only answers requests that look like a
    // normal client request; without Accept it holds the socket open forever.
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: */*\r\nUser-Agent: kalak/2.2\r\nConnection: close\r\n\r\n"
    )
    .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if response_complete(&buf) {
                    break;
                }
            }
            // A keep-alive socket can stay open forever; use what arrived.
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or("malformed devtools response")?;
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        Ok(dechunk(body))
    } else {
        Ok(body.to_string())
    }
}

fn response_complete(buf: &[u8]) -> bool {
    let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    let body = &buf[head_end + 4..];
    if head.contains("transfer-encoding: chunked") {
        return body.windows(5).any(|w| w == b"0\r\n\r\n");
    }
    if let Some(pos) = head.find("content-length:") {
        let rest = &head[pos + "content-length:".len()..];
        let len: usize = rest
            .split(['\r', '\n'])
            .next()
            .unwrap_or("")
            .trim()
            .parse()
            .unwrap_or(0);
        return body.len() >= len;
    }
    false
}

fn dechunk(mut body: &str) -> String {
    let mut out = String::new();
    loop {
        let Some((size, rest)) = body.split_once("\r\n") else {
            break;
        };
        let Ok(size) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        if rest.len() < size {
            out.push_str(rest);
            break;
        }
        out.push_str(&rest[..size]);
        body = rest[size..].trim_start_matches("\r\n");
    }
    out
}
