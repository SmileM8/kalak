//! JSON-API sources: MangaDex, Comick, nhentai, Comizy.
//!
//! Every function here talks to a live third-party API, so parsing is kept
//! deliberately tolerant: field shapes drift (objects vs strings, numeric ids,
//! relative URLs) and endpoints disappear. Pure parsing helpers take `Value`s so
//! they can be unit-tested from saved fixtures without touching the network.

use super::{hash_id, html::text_of, MadaraCfg, Mode, NativeHttp, SourceDef};
use crate::model::{Chapter, Manga};
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;

/// Missing values are read through this so helpers can return `&Value` without
/// borrowing a temporary.
static NULL: Value = Value::Null;

fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn pick_localised(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.trim().to_string();
    }
    for key in [
        "en", "ja-ro", "ja", "ko", "zh", "zh-hk", "es", "fr", "pt-br", "de", "it", "ru", "id",
        "vi", "th", "ar",
    ] {
        if let Some(s) = v.get(key).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
    }
    v.as_object()
        .and_then(|o| o.values().find_map(Value::as_str))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

// ------------------------------------------------------------------ helpers

fn slice(v: &Value) -> &[Value] {
    match v.as_array() {
        Some(a) => a.as_slice(),
        None => &[],
    }
}

fn value_to_u64(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| {
        v.as_str()
            .and_then(|s| s.trim().parse::<u64>().ok())
    })
}

fn value_to_f32(v: &Value) -> Option<f32> {
    v.as_f64()
        .map(|f| f as f32)
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f32>().ok()))
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn opt_nonempty(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn joined_names(names: Vec<String>) -> Option<String> {
    opt_nonempty(&names.join(", "))
}

/// Names from either an array of strings / `{ "name": ... }` objects or a
/// single string. Duplicates (case-insensitive) are dropped.
fn people_names(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    fn add(raw: &str, out: &mut Vec<String>) {
        let name = raw.trim();
        if !name.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(name)) {
            out.push(name.to_string());
        }
    }
    if let Some(s) = v.as_str() {
        add(s, &mut out);
    } else {
        for a in slice(v) {
            if let Some(s) = a.as_str() {
                add(s, &mut out);
            } else if let Some(s) = a.get("name").and_then(Value::as_str) {
                add(s, &mut out);
            }
        }
    }
    out
}

/// Turn an API/CDN path into an absolute URL.
///
/// Handles `https://…`, protocol-relative `//host/…`, root-relative `/path`
/// (resolved against the base's origin) and plain relative paths (joined to
/// the base). Already-absolute URLs are returned untouched.
fn absolute_url(base: &str, raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return raw.to_string();
    }
    if let Some(rest) = raw.strip_prefix("//") {
        return format!("https://{rest}");
    }
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() {
        return raw.to_string();
    }
    let base = if base.contains("://") {
        base.to_string()
    } else {
        format!("https://{base}")
    };
    let relative = raw.trim_start_matches('/');
    if raw.starts_with('/') {
        if let Some(pos) = base.find("://") {
            let after = &base[pos + 3..];
            let origin = match after.find('/') {
                Some(slash) => &base[..pos + 3 + slash],
                None => base.as_str(),
            };
            return format!("{origin}/{relative}");
        }
    }
    format!("{base}/{relative}")
}

/// Best-effort human-readable message from an API error payload
/// (MangaDex `errors[]`, Comizy `message`, Comick `message`, …).
fn api_error_message(json: &Value) -> String {
    for key in ["message", "error", "detail"] {
        if let Some(s) = json
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return s.to_string();
        }
    }
    for key in ["errors", "details"] {
        let mut parts: Vec<String> = Vec::new();
        for e in slice(json.get(key).unwrap_or(&NULL)) {
            if let Some(s) = e.as_str() {
                if !s.trim().is_empty() {
                    parts.push(s.trim().to_string());
                }
            } else if let Some(s) = e
                .get("detail")
                .or_else(|| e.get("title"))
                .or_else(|| e.get("message"))
                .and_then(Value::as_str)
            {
                if !s.trim().is_empty() {
                    parts.push(s.trim().to_string());
                }
            }
        }
        if !parts.is_empty() {
            return parts.join("; ");
        }
    }
    "unknown API error".to_string()
}

/// Transport blips (TLS handshake resets, timeouts, gateway 5xx/429, a
/// truncated body) are worth another attempt; client errors such as 404 are not.
fn error_is_transient(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    [
        "error sending request",
        "timed out",
        "timeout",
        "connection",
        "closed",
        "unexpected eof",
        "bad json",
        "reset by peer",
        "broken pipe",
        "temporarily",
        "http 408",
        "http 425",
        "http 429",
        "http 500",
        "http 502",
        "http 503",
        "http 504",
        "http 520",
        "http 521",
        "http 522",
        "http 523",
        "http 524",
    ]
    .iter()
    .any(|needle| m.contains(needle))
}

/// `NativeHttp::get_json` with a short exponential backoff for transient
/// failures. TLS handshakes can occasionally be reset by the network or edge,
/// so a single retry can be the difference between a title loading and failing.
async fn get_json_retry(
    http: &NativeHttp,
    url: &str,
    referer: Option<&str>,
) -> Result<Value, String> {
    const ATTEMPTS: u32 = 4;
    let mut delay_ms: u64 = 350;
    let mut last = String::new();
    for attempt in 1..=ATTEMPTS {
        match http.get_json(url, referer).await {
            Ok(v) => return Ok(v),
            Err(e) => {
                let transient = error_is_transient(&e);
                last = e;
                if attempt == ATTEMPTS || !transient {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                delay_ms = (delay_ms * 2).min(2_500);
            }
        }
    }
    Err(last)
}

// ---------------------------------------------------------------- MangaDex
//
// The API lives on api.mangadex.org and only accepts an API-style User-Agent
// (`kalak/2.2 …`); a browser UA is answered with a 302 to the bot challenge.
// NativeHttp already special-cases hosts containing `mangadex.org`, so both the
// JSON API and uploads.mangadex.org get the right UA. `/status` no longer
// exists (404 JSON) — `/ping` and the resource endpoints below are live.

const MANGADEX_API: &str = "https://api.mangadex.org";
const MANGADEX_REFERER: &str = "https://mangadex.org";
const MANGADEX_COVERS: &str = "https://uploads.mangadex.org";

fn mangadex_ok(json: &Value) -> Result<(), String> {
    let result_error = json.get("result").and_then(Value::as_str) == Some("error");
    let errors_only = json.get("data").is_none() && json.get("errors").is_some();
    if result_error || errors_only {
        Err(api_error_message(json))
    } else {
        Ok(())
    }
}

async fn mangadex_json(http: &NativeHttp, url: &str) -> Result<Value, String> {
    let json = get_json_retry(http, url, Some(MANGADEX_REFERER))
        .await
        .map_err(|e| format!("MangaDex: {e}"))?;
    mangadex_ok(&json).map_err(|e| format!("MangaDex: {e}"))?;
    Ok(json)
}

/// MangaDex titles are usually romanised in `title` and carry the English
/// name in `altTitles` (e.g. Solo Leveling: `title = {ko-ro: …}`,
/// `altTitles = [{en: "Solo Leveling"}]`). Prefer English everywhere.
fn mangadex_title(attrs: &Value) -> String {
    if let Some(s) = attrs
        .pointer("/title/en")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return s.to_string();
    }
    for alt in slice(attrs.get("altTitles").unwrap_or(&NULL)) {
        if let Some(s) = alt
            .get("en")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return s.to_string();
        }
    }
    let localised = pick_localised(attrs.get("title").unwrap_or(&NULL));
    if !localised.is_empty() {
        return localised;
    }
    for alt in slice(attrs.get("altTitles").unwrap_or(&NULL)) {
        if let Some(o) = alt.as_object() {
            if let Some(s) = o.values().find_map(Value::as_str).map(str::trim) {
                if !s.is_empty() {
                    return s.to_string();
                }
            }
        }
    }
    attrs
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn mangadex_tags(attrs: &Value) -> Vec<String> {
    let mut genre: Vec<String> = Vec::new();
    for tag in slice(attrs.get("tags").unwrap_or(&NULL)) {
        let t = pick_localised(tag.get("attributes").and_then(|a| a.get("name")).unwrap_or(&NULL));
        if !t.is_empty() && !genre.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
            genre.push(t);
        }
    }
    genre
}

/// Cover URL from an `includes[]=cover_art` relationship. `size` is the CDN
/// rendition (256 for listing thumbnails, 512 for the detail header).
fn mangadex_cover(item: &Value, id: &str, size: u32) -> String {
    for rel in slice(item.get("relationships").unwrap_or(&NULL)) {
        if rel.get("type").and_then(Value::as_str) == Some("cover_art") {
            if let Some(file) = rel
                .pointer("/attributes/fileName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return format!("{MANGADEX_COVERS}/covers/{id}/{file}.{size}.jpg");
            }
        }
    }
    String::new()
}

pub async fn mangadex_listing(
    http: &NativeHttp,
    src: &SourceDef,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<Vec<Manga>, String> {
    let limit = 30u32;
    let offset = page.max(1).saturating_sub(1) * limit;
    let mut url = format!(
        "{MANGADEX_API}/manga?limit={limit}&offset={offset}\
         &includes[]=cover_art&hasAvailableChapters=true\
         &contentRating[]=safe&contentRating[]=suggestive&contentRating[]=erotica&contentRating[]=pornographic"
    );
    match mode {
        Mode::Popular => url.push_str("&order[followedCount]=desc"),
        Mode::Latest => url.push_str("&order[latestUploadedChapter]=desc"),
        Mode::Search => url.push_str(&format!("&title={}", enc(query))),
    }
    let json = mangadex_json(http, &url).await?;

    let mut out = Vec::new();
    for item in slice(json.get("data").unwrap_or(&NULL)) {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let attrs = item.get("attributes").unwrap_or(&NULL);
        let description = opt_nonempty(&pick_localised(attrs.get("description").unwrap_or(&NULL)));
        let cover = mangadex_cover(item, id, 256);
        out.push(Manga {
            id: hash_id(id),
            source_id: src.id as i64,
            title: mangadex_title(attrs),
            thumbnail_url: cover,
            author: None,
            artist: None,
            description,
            genre: mangadex_tags(attrs),
            status: attrs
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            in_library: false,
            url: format!("md:{id}"),
        });
    }
    Ok(out)
}

pub async fn mangadex_details(
    http: &NativeHttp,
    src: &SourceDef,
    url: &str,
) -> Result<Manga, String> {
    let id = url.trim().trim_start_matches("md:");
    let json = mangadex_json(
        http,
        &format!(
            "{MANGADEX_API}/manga/{id}?includes[]=cover_art&includes[]=author&includes[]=artist"
        ),
    )
    .await?;
    let item = json
        .get("data")
        .filter(|d| d.is_object())
        .ok_or_else(|| "MangaDex: title not found".to_string())?;
    let attrs = item.get("attributes").unwrap_or(&NULL);
    let mut authors: Vec<String> = Vec::new();
    let mut artists: Vec<String> = Vec::new();
    for rel in slice(item.get("relationships").unwrap_or(&NULL)) {
        let kind = rel.get("type").and_then(Value::as_str).unwrap_or_default();
        let name = rel
            .pointer("/attributes/name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        if kind == "author" && !authors.iter().any(|x| x == name) {
            authors.push(name.to_string());
        }
        if kind == "artist" && !artists.iter().any(|x| x == name) {
            artists.push(name.to_string());
        }
    }
    Ok(Manga {
        id: hash_id(id),
        source_id: src.id as i64,
        title: mangadex_title(attrs),
        thumbnail_url: mangadex_cover(item, id, 512),
        author: joined_names(authors),
        artist: joined_names(artists),
        description: opt_nonempty(&pick_localised(attrs.get("description").unwrap_or(&NULL))),
        genre: mangadex_tags(attrs),
        status: attrs
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        in_library: false,
        url: format!("md:{id}"),
    })
}

const MANGADEX_FEED_LIMIT: u32 = 200;
/// Cap on chapters fetched per feed so a 10 000-chapter serial cannot stall the
/// detail screen behind dozens of requests.
const MANGADEX_FEED_CAP: usize = 1000;

/// Raw chapters for one title, newest first. `lang = Some("en")` asks the API
/// for English releases only; `None` returns every language.
async fn mangadex_feed(
    http: &NativeHttp,
    id: &str,
    lang: Option<&str>,
) -> Result<Vec<Value>, String> {
    let mut all: Vec<Value> = Vec::new();
    let mut offset: u32 = 0;
    let mut total: u64 = 0;
    loop {
        let mut url = format!(
            "{MANGADEX_API}/manga/{id}/feed?limit={MANGADEX_FEED_LIMIT}&offset={offset}\
             &order[chapter]=desc&includes[]=scanlation_group\
             &contentRating[]=safe&contentRating[]=suggestive&contentRating[]=erotica&contentRating[]=pornographic"
        );
        if let Some(lang) = lang {
            url.push_str(&format!("&translatedLanguage[]={}", enc(lang)));
        }
        let json = mangadex_json(http, &url).await?;
        if let Some(t) = json.get("total").and_then(value_to_u64) {
            total = t;
        }
        let batch = slice(json.get("data").unwrap_or(&NULL));
        let n = batch.len();
        all.extend(batch.iter().cloned());
        offset = offset.saturating_add(n as u32);
        if n < MANGADEX_FEED_LIMIT as usize
            || (total > 0 && all.len() as u64 >= total)
            || all.len() >= MANGADEX_FEED_CAP
        {
            break;
        }
    }
    Ok(all)
}

/// MangaDex hosts pages only for chapters with `pages > 0` and no
/// `externalUrl`. English "official publisher" entries (e.g. Webnovel,
/// MangaPlus links) return an empty at-home payload, so they are not useful
/// chapter rows.
fn mangadex_is_readable(c: &Value) -> bool {
    let attrs = c.get("attributes").unwrap_or(&NULL);
    let external = attrs
        .get("externalUrl")
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let pages = attrs.get("pages").and_then(value_to_u64).unwrap_or(0);
    !external && pages > 0
}

fn mangadex_chapter(c: &Value, order: i32, tag_language: bool) -> Option<Chapter> {
    let cid = c
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let attrs = c.get("attributes").unwrap_or(&NULL);
    let raw_chap = attrs.get("chapter").unwrap_or(&NULL);
    let has_number = raw_chap.is_number()
        || raw_chap
            .as_str()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
    let num = value_to_f32(raw_chap).unwrap_or(0.0);
    let title = attrs
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let name = match (has_number, title.is_empty()) {
        (true, true) => format!("Chapter {num}"),
        (true, false) => format!("Chapter {num} — {title}"),
        (false, true) => "Oneshot".to_string(),
        (false, false) => title.to_string(),
    };
    let lang = attrs
        .get("translatedLanguage")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let mut groups: Vec<String> = Vec::new();
    for rel in slice(c.get("relationships").unwrap_or(&NULL)) {
        if rel.get("type").and_then(Value::as_str) == Some("scanlation_group") {
            if let Some(n) = rel
                .pointer("/attributes/name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !groups.iter().any(|g| g == n) {
                    groups.push(n.to_string());
                }
            }
        }
    }
    let group = groups.join(", ");
    let scanlator = match (group.is_empty(), tag_language && !lang.is_empty()) {
        (true, true) => Some(lang.to_string()),
        (false, true) => Some(format!("{group} ({lang})")),
        (false, false) => Some(group),
        (true, false) => None,
    };
    let pages = attrs.get("pages").and_then(value_to_u64).unwrap_or(0) as i32;
    Some(Chapter {
        id: hash_id(cid),
        name,
        chapter_number: num,
        page_count: pages,
        scanlator,
        source_order: order,
        is_read: false,
        url: format!("md:{cid}"),
    })
}

pub async fn mangadex_chapters(
    http: &NativeHttp,
    _src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let id = url.trim().trim_start_matches("md:");
    if id.is_empty() {
        return Err("MangaDex: malformed title URL".to_string());
    }
    // 1) Prefer English reader-hosted chapters when the title has any.
    let english = mangadex_feed(http, id, Some("en")).await?;
    let mut raw: Vec<Value> = english
        .iter()
        .filter(|c| mangadex_is_readable(c))
        .cloned()
        .collect();
    let mut tagged = false;
    if raw.is_empty() {
        // 2) English may consist solely of external publisher links (Solo
        //    Leveling is exactly this) — fall back to every hosted language.
        let all = mangadex_feed(http, id, None).await?;
        raw = all
            .iter()
            .filter(|c| mangadex_is_readable(c))
            .cloned()
            .collect();
        tagged = true;
        if raw.is_empty() {
            if all.is_empty() && english.is_empty() {
                return Err("MangaDex: no chapters found for this title".to_string());
            }
            return Err(format!(
                "MangaDex: no reader-hosted chapters for this title ({} external/official-publisher links only)",
                all.len().max(english.len())
            ));
        }
    }
    let out: Vec<Chapter> = raw
        .iter()
        .enumerate()
        .filter_map(|(i, c)| mangadex_chapter(c, i as i32, tagged))
        .collect();
    if out.is_empty() {
        return Err("MangaDex: no readable chapters found for this title".to_string());
    }
    Ok(out)
}

/// Page URLs from an at-home/server payload. Original `data` files are used;
/// `dataSaver` is only a fallback when the original list is empty.
fn mangadex_page_urls(json: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let base_raw = json
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if base_raw.is_empty() {
        return out;
    }
    let base = absolute_url(MANGADEX_REFERER, base_raw);
    let chapter = json.get("chapter").unwrap_or(&NULL);
    let hash = chapter
        .get("hash")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if hash.is_empty() {
        return out;
    }
    for f in slice(chapter.get("data").unwrap_or(&NULL)) {
        if let Some(f) = f.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            out.push(absolute_url(&base, &format!("/data/{hash}/{f}")));
        }
    }
    if out.is_empty() {
        for f in slice(chapter.get("dataSaver").unwrap_or(&NULL)) {
            if let Some(f) = f.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                out.push(absolute_url(&base, &format!("/data-saver/{hash}/{f}")));
            }
        }
    }
    out
}

pub async fn mangadex_pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let id = url.trim().trim_start_matches("md:");
    if id.is_empty() {
        return Err("MangaDex: malformed chapter URL".to_string());
    }
    let json = mangadex_json(http, &format!("{MANGADEX_API}/at-home/server/{id}")).await?;
    if json
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(|s| s.trim().is_empty())
        .unwrap_or(true)
    {
        return Err("MangaDex: at-home response has no baseUrl".to_string());
    }
    let pages = mangadex_page_urls(&json);
    if pages.is_empty() {
        return Err(
            "MangaDex: this chapter has no hosted pages (it may be an external/official release)"
                .to_string(),
        );
    }
    Ok(pages)
}

// ------------------------------------------------------------------- Comick
//
// Comick moved from comick.io/api.comick.fun to comick.dev/api.comick.dev
// (comick.io now just announces the move). The API id is the short `hid`
// (e.g. `yDm32aOJ`); slugs also still resolve on /comic/{id} endpoints.
//
// IMPORTANT (live state, 2026-12-26): `GET /chapter/{hid}` returns the same
// `chapter.md_images` list the website embeds in its chapter page, and for
// virtually every regular chapter that list is now EMPTY (md_images: []),
// even though the CDN (meo.comick.pictures) still serves any image key it is
// given. A survey of ~250 popular/latest/rated titles (≈400 chapter reads)
// found images only on single-image "News"/announcement posts. There is no
// other image endpoint: the site's own JS reads `md_images` from the chapter
// payload (falling back to `previews`). Pages therefore cannot be conjured
// for chapters whose list is empty; when a chapter does carry images they
// load fine through the CDN.
const COMICK_API: &str = "https://api.comick.dev";
const COMICK_REFERER: &str = "https://comick.dev";
const COMICK_CDN: &str = "https://meo.comick.pictures";

/// The CDN derives a medium JPEG (`<stem>-m.jpg`) from every cover key,
/// whatever the original extension — far lighter than the full-size cover.
fn comick_cover_thumb(key: &str) -> String {
    let key = key.trim();
    if key.is_empty() {
        return String::new();
    }
    if key.starts_with("http://") || key.starts_with("https://") || key.starts_with("//") {
        return absolute_url(COMICK_CDN, key);
    }
    let stem = key.rsplit_once('.').map(|(s, _)| s).unwrap_or(key);
    format!("{COMICK_CDN}/{stem}-m.jpg")
}

fn comick_cover(item: &Value) -> String {
    for c in slice(item.get("md_covers").unwrap_or(&NULL)) {
        if let Some(s) = c.as_str() {
            let u = comick_cover_thumb(s);
            if !u.is_empty() {
                return u;
            }
            continue;
        }
        if let Some(key) = c.get("b2key").and_then(Value::as_str) {
            let u = comick_cover_thumb(key);
            if !u.is_empty() {
                return u;
            }
        }
        for alt in ["cover_url", "url"] {
            if let Some(raw) = c.get(alt).and_then(Value::as_str) {
                let u = absolute_url(COMICK_CDN, raw);
                if !u.is_empty() {
                    return u;
                }
            }
        }
    }
    if let Some(url) = item.get("cover_url").and_then(Value::as_str) {
        let u = absolute_url(COMICK_CDN, url);
        if !u.is_empty() {
            return u;
        }
    }
    if let Some(key) = item.get("md_cover").and_then(Value::as_str) {
        return comick_cover_thumb(key);
    }
    String::new()
}

fn comick_title(item: &Value) -> String {
    for key in ["title", "name"] {
        if let Some(s) = item.get(key).and_then(Value::as_str).map(str::trim) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

/// Prefer the short API id (`hid`) over the human slug.
fn comick_slug(item: &Value) -> String {
    for key in ["hid", "slug"] {
        if let Some(s) = item.get(key).and_then(Value::as_str).map(str::trim) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

fn comick_status(item: &Value) -> String {
    match item.get("status") {
        Some(Value::Number(n)) => match n.as_u64() {
            Some(1) => "ongoing",
            Some(2) => "completed",
            Some(3) => "cancelled",
            Some(4) => "hiatus",
            _ => "",
        }
        .to_string(),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "ongoing" => "ongoing",
            "2" | "completed" => "completed",
            "3" | "cancelled" | "canceled" => "cancelled",
            "4" | "hiatus" => "hiatus",
            _ => "",
        }
        .to_string(),
        _ => String::new(),
    }
}

/// Genre names from any of the shapes Comick uses: plain strings on some
/// endpoints, numeric ids in search results (skipped — unresolvable),
/// `md_comic_md_genres[].md_genres.name` on comic details. The MangaUpdates
/// category list (`mu_comic_categories`) mixes genres with hundreds of
/// free-form tags, so it is only used when nothing better is present.
fn comick_genres(item: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    fn add(raw: &str, out: &mut Vec<String>) {
        let s = raw.trim();
        if !s.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(s)) {
            out.push(s.to_string());
        }
    }
    for g in slice(item.get("genres").unwrap_or(&NULL)) {
        if let Some(s) = g.as_str() {
            add(s, &mut out);
        } else if let Some(s) = g
            .get("name")
            .or_else(|| g.get("title"))
            .and_then(Value::as_str)
        {
            add(s, &mut out);
        }
    }
    for g in slice(item.get("md_comic_md_genres").unwrap_or(&NULL)) {
        if let Some(s) = g.pointer("/md_genres/name").and_then(Value::as_str) {
            add(s, &mut out);
        }
    }
    if out.is_empty() {
        for g in slice(item.get("mu_comic_categories").unwrap_or(&NULL)) {
            if let Some(s) = g.pointer("/mu_categories/title").and_then(Value::as_str) {
                add(s, &mut out);
            }
        }
    }
    out
}

fn comick_clean_desc(raw: &str) -> Option<String> {
    let cleaned = text_of(&raw.replace("<br>", " "));
    opt_nonempty(&cleaned)
}

pub async fn comick_listing(
    http: &NativeHttp,
    src: &SourceDef,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<Vec<Manga>, String> {
    let page = page.max(1);
    let url = match mode {
        Mode::Search => format!(
            "{COMICK_API}/v1.0/search?q={}&page={page}&limit=30",
            enc(query)
        ),
        Mode::Popular => {
            format!("{COMICK_API}/v1.0/search?sort=user_follow_count&page={page}&limit=30")
        }
        Mode::Latest => format!("{COMICK_API}/v1.0/search?sort=uploaded&page={page}&limit=30"),
    };
    let json = get_json_retry(http, &url, Some(COMICK_REFERER))
        .await
        .map_err(|e| format!("Comick: {e}"))?;
    let items: Vec<Value> = if let Some(a) = json.as_array() {
        a.clone()
    } else if let Some(a) = json.get("data").and_then(Value::as_array) {
        a.clone()
    } else {
        return Err(format!(
            "Comick: unexpected search response ({})",
            api_error_message(&json)
        ));
    };
    let mut out = Vec::new();
    for item in &items {
        let slug = comick_slug(item);
        if slug.is_empty() {
            continue;
        }
        let title = comick_title(item);
        if title.is_empty() {
            continue;
        }
        out.push(Manga {
            id: hash_id(&slug),
            source_id: src.id as i64,
            title,
            thumbnail_url: comick_cover(item),
            author: None,
            artist: None,
            description: item
                .get("desc")
                .and_then(Value::as_str)
                .and_then(comick_clean_desc),
            genre: comick_genres(item),
            status: comick_status(item),
            in_library: false,
            url: format!("ck:{slug}"),
        });
    }
    Ok(out)
}

pub async fn comick_details(
    http: &NativeHttp,
    src: &SourceDef,
    url: &str,
) -> Result<Manga, String> {
    let slug = url.trim().trim_start_matches("ck:");
    let json = get_json_retry(http, &format!("{COMICK_API}/comic/{slug}"), Some(COMICK_REFERER))
        .await
        .map_err(|e| format!("Comick: {e}"))?;
    let comic = match json.get("comic") {
        Some(c) if c.is_object() => c,
        _ => &json,
    };
    let title = comick_title(comic);
    if title.is_empty() && comic.get("hid").is_none() {
        return Err(format!(
            "Comick: title not found ({})",
            api_error_message(&json)
        ));
    }
    // Authors/artists live on the response envelope, not inside `comic`.
    let mut authors = people_names(json.get("authors").unwrap_or(&NULL));
    if authors.is_empty() {
        authors = people_names(comic.get("authors").unwrap_or(&NULL));
    }
    if authors.is_empty() {
        authors = people_names(comic.get("author").unwrap_or(&NULL));
    }
    let mut artists = people_names(json.get("artists").unwrap_or(&NULL));
    if artists.is_empty() {
        artists = people_names(comic.get("artists").unwrap_or(&NULL));
    }
    if artists.is_empty() {
        artists = people_names(comic.get("artist").unwrap_or(&NULL));
    }
    Ok(Manga {
        id: hash_id(slug),
        source_id: src.id as i64,
        title,
        thumbnail_url: comick_cover(comic),
        author: joined_names(authors),
        artist: joined_names(artists),
        description: comic
            .get("desc")
            .and_then(Value::as_str)
            .and_then(comick_clean_desc),
        genre: comick_genres(comic),
        status: comick_status(comic),
        in_library: false,
        url: format!("ck:{slug}"),
    })
}

fn comick_chapter(c: &Value, order: i32) -> Option<Chapter> {
    let hid = c
        .get("hid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let raw_chap = c.get("chap").unwrap_or(&NULL);
    let has_number = raw_chap.is_number()
        || raw_chap
            .as_str()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
    let num = value_to_f32(raw_chap).unwrap_or(0.0);
    let title = c
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let name = match (has_number, title.is_empty()) {
        (true, true) => format!("Chapter {num}"),
        (true, false) => format!("Chapter {num} — {title}"),
        (false, true) => "Oneshot".to_string(),
        (false, false) => title.to_string(),
    };
    let group = match c.get("group_name") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Some(Value::String(s)) => s.trim().to_string(),
        _ => String::new(),
    };
    Some(Chapter {
        id: hash_id(hid),
        name,
        chapter_number: num,
        page_count: 0,
        scanlator: opt_nonempty(&group),
        source_order: order,
        is_read: false,
        url: format!("ckc:{hid}"),
    })
}

async fn comick_fetch_chapters(
    http: &NativeHttp,
    slug: &str,
    lang: Option<&str>,
) -> Result<Vec<Chapter>, String> {
    let mut out: Vec<Chapter> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    // `limit=100` keeps a long series to a handful of requests, which also
    // avoids Cloudflare rate-limiting a 30-request page-through.
    for page in 1..=30u32 {
        let mut url =
            format!("{COMICK_API}/comic/{slug}/chapters?limit=100&page={page}");
        if let Some(lang) = lang {
            url.push_str(&format!("&lang={}", enc(lang)));
        }
        let json = get_json_retry(http, &url, Some(COMICK_REFERER))
            .await
            .map_err(|e| format!("Comick: {e}"))?;
        if json.get("chapters").is_none() {
            return Err(format!(
                "Comick: unexpected chapter-list response ({})",
                api_error_message(&json)
            ));
        }
        let list = slice(json.get("chapters").unwrap_or(&NULL));
        if list.is_empty() {
            break;
        }
        let total = json.get("total").and_then(value_to_u64).unwrap_or(0);
        let mut added = 0usize;
        for c in list {
            let hid = c.get("hid").and_then(Value::as_str).unwrap_or_default();
            if hid.is_empty() || !seen.insert(hid.to_string()) {
                continue;
            }
            if let Some(chapter) = comick_chapter(c, out.len() as i32) {
                out.push(chapter);
                added += 1;
            }
        }
        if added == 0
            || list.len() < 100
            || (total > 0 && out.len() as u64 >= total)
        {
            break;
        }
    }
    Ok(out)
}

pub async fn comick_chapters(
    http: &NativeHttp,
    _src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let slug = url.trim().trim_start_matches("ck:");
    if slug.is_empty() {
        return Err("Comick: malformed title URL".to_string());
    }
    // English first; if the title has no English chapters at all, fall back to
    // every language instead of showing an empty list.
    let mut out = comick_fetch_chapters(http, slug, Some("en")).await?;
    if out.is_empty() {
        out = comick_fetch_chapters(http, slug, None).await?;
    }
    if out.is_empty() {
        return Err("Comick: no chapters found for this title".to_string());
    }
    Ok(out)
}

fn comick_image_from_value(v: &Value) -> Option<String> {
    if let Some(raw) = v.as_str() {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        if raw.starts_with("http://") || raw.starts_with("https://") || raw.starts_with("//") {
            return Some(absolute_url(COMICK_CDN, raw));
        }
        return Some(format!("{COMICK_CDN}/{}", raw.trim_start_matches('/')));
    }
    if let Some(key) = v
        .get("b2key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(format!("{COMICK_CDN}/{}", key.trim_start_matches('/')));
    }
    for key in ["url", "previewUrl", "src"] {
        if let Some(raw) = v
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if raw.starts_with("http://") || raw.starts_with("https://") || raw.starts_with("//") {
                return Some(absolute_url(COMICK_CDN, raw));
            }
            return Some(format!("{COMICK_CDN}/{}", raw.trim_start_matches('/')));
        }
    }
    if let Some(g) = v
        .get("gpurl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if g.starts_with("http://") || g.starts_with("https://") {
            return Some(g.to_string());
        }
        if g.contains("siasky") {
            return Some(format!("https://{g}"));
        }
        return Some(format!("https://lh3.googleusercontent.com/{}", g.trim_start_matches('/')));
    }
    // A bare object that only carries a key under another name.
    None
}

/// Image URLs of a `/chapter/{hid}` payload: `chapter.md_images` first, then
/// the site's own fallback (`previews`: b2key / previewUrl / url) and finally
/// `images` (strings or objects) should a chapter ever expose that shape.
fn comick_page_urls(json: &Value) -> Vec<String> {
    let chapter = json.get("chapter").unwrap_or(json);
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for field in ["md_images", "previews", "images"] {
        for item in slice(chapter.get(field).unwrap_or(&NULL)) {
            if let Some(u) = comick_image_from_value(item) {
                if seen.insert(u.clone()) {
                    out.push(u);
                }
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

pub async fn comick_pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let hid = url.trim().trim_start_matches("ckc:");
    if hid.is_empty() {
        return Err("Comick: malformed chapter URL".to_string());
    }
    // No `?tachiyomi=true` is needed; the current API returns the same
    // chapter payload either way.
    let json = get_json_retry(http, &format!("{COMICK_API}/chapter/{hid}"), Some(COMICK_REFERER))
        .await
        .map_err(|e| format!("Comick: {e}"))?;
    if json.get("chapter").is_none() {
        return Err(format!(
            "Comick: chapter unavailable ({})",
            api_error_message(&json)
        ));
    }
    let pages = comick_page_urls(&json);
    if pages.is_empty() {
        let chapter = json.get("chapter").unwrap_or(&NULL);
        let external = json
            .get("externalUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty() && *s != "None")
            .or_else(|| {
                chapter
                    .get("external_url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
            });
        if let Some(ext) = external {
            return Err(format!(
                "Comick: this chapter is hosted externally ({ext}); comick.dev does not serve its pages"
            ));
        }
        return Err(
            "Comick: this chapter has no images on comick.dev — the API returns an empty md_images list for it (upstream removed or never hosted the pages)".to_string(),
        );
    }
    Ok(pages)
}

// ----------------------------------------------------------------- nhentai
//
// `/api/v2/galleries` and `/api/v2/search` return listing items whose
// `thumbnail` is a relative path string, while `/api/v2/galleries/{id}`
// returns `thumbnail` / `cover` as objects with a `path`. Thumbnails live on
// t.nhentai.net, page images on i.nhentai.net (neither accepts the other's
// paths; the root URL of both hosts drops the connection, real asset paths
// answer 200). Serving nhentai.net/{galleries/...} is a 451.

const NHENTAI: &str = "https://nhentai.net";
const NHENTAI_REFERER: &str = "https://nhentai.net";
const NHENTAI_THUMB: &str = "https://t.nhentai.net";
const NHENTAI_IMAGE: &str = "https://i.nhentai.net";

async fn nhentai_json(http: &NativeHttp, url: &str) -> Result<Value, String> {
    get_json_retry(http, url, Some(NHENTAI_REFERER))
        .await
        .map_err(|e| format!("nhentai: {e}"))
}

fn nhentai_title(item: &Value) -> String {
    if let Some(s) = item
        .get("english_title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return s.to_string();
    }
    for key in ["english", "pretty", "japanese"] {
        if let Some(s) = item
            .pointer(&format!("/title/{key}"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return s.to_string();
        }
    }
    if let Some(s) = item
        .get("japanese_title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return s.to_string();
    }
    item.get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

/// `thumbnail` may be a bare path string (listing) or `{ path, width, height }`
/// (gallery detail). Fall back to `cover.path` when no thumbnail is present.
fn nhentai_thumb(item: &Value) -> String {
    let mut raw = String::new();
    match item.get("thumbnail") {
        Some(Value::String(s)) => raw = s.trim().to_string(),
        Some(Value::Object(_)) => {
            raw = item
                .pointer("/thumbnail/path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string();
        }
        _ => {}
    }
    if raw.is_empty() {
        raw = item
            .pointer("/cover/path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    absolute_url(NHENTAI_THUMB, &raw)
}

fn nhentai_page_urls(json: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in slice(json.get("pages").unwrap_or(&NULL)) {
        let raw = match p {
            Value::String(s) => s.trim(),
            _ => p
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default(),
        };
        if raw.is_empty() {
            continue;
        }
        out.push(absolute_url(NHENTAI_IMAGE, raw));
    }
    out
}

pub async fn nhentai_listing(
    http: &NativeHttp,
    src: &SourceDef,
    page: u32,
    query: &str,
) -> Result<Vec<Manga>, String> {
    let page = page.max(1);
    let query = query.trim();
    let url = if query.is_empty() {
        format!("{NHENTAI}/api/v2/galleries?page={page}")
    } else {
        format!("{NHENTAI}/api/v2/search?query={}&page={page}", enc(query))
    };
    let json = nhentai_json(http, &url).await?;
    let items = if let Some(a) = json.get("result").and_then(Value::as_array) {
        a.as_slice()
    } else if let Some(a) = json.get("data").and_then(Value::as_array) {
        a.as_slice()
    } else {
        return Err(format!(
            "nhentai: unexpected listing response ({})",
            api_error_message(&json)
        ));
    };
    let mut out = Vec::new();
    for item in items {
        let id = item.get("id").and_then(value_to_u64).unwrap_or(0);
        if id == 0 {
            continue;
        }
        let title = nhentai_title(item);
        if title.is_empty() {
            continue;
        }
        out.push(Manga {
            id: hash_id(&id.to_string()),
            source_id: src.id as i64,
            title,
            thumbnail_url: nhentai_thumb(item),
            author: None,
            artist: None,
            description: None,
            genre: Vec::new(),
            status: String::new(),
            in_library: false,
            url: format!("nh:{id}"),
        });
    }
    Ok(out)
}

pub async fn nhentai_details(
    http: &NativeHttp,
    src: &SourceDef,
    url: &str,
) -> Result<Manga, String> {
    let id = url.trim().trim_start_matches("nh:");
    let json = nhentai_json(http, &format!("{NHENTAI}/api/v2/galleries/{id}")).await?;
    if json.get("id").is_none() && json.get("pages").is_none() && json.get("title").is_none() {
        return Err(format!(
            "nhentai: unexpected gallery response ({})",
            api_error_message(&json)
        ));
    }
    let mut artists: Vec<String> = Vec::new();
    let mut genre: Vec<String> = Vec::new();
    for tag in slice(json.get("tags").unwrap_or(&NULL)) {
        let kind = tag.get("type").and_then(Value::as_str).unwrap_or_default();
        let name = tag
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        if kind == "artist" {
            if !artists.iter().any(|x| x.eq_ignore_ascii_case(name)) {
                artists.push(name.to_string());
            }
        } else if matches!(kind, "category" | "parody" | "tag") {
            if !genre.iter().any(|x| x.eq_ignore_ascii_case(name)) {
                genre.push(name.to_string());
            }
        }
    }
    let mut title = nhentai_title(&json);
    if title.is_empty() {
        title = format!("Gallery {id}");
    }
    Ok(Manga {
        id: hash_id(id),
        source_id: src.id as i64,
        title,
        thumbnail_url: nhentai_thumb(&json),
        author: joined_names(artists),
        artist: None,
        description: None,
        genre,
        status: String::new(),
        in_library: false,
        url: format!("nh:{id}"),
    })
}

/// nhentai galleries are single-chapter doujinshi.
pub async fn nhentai_chapters(
    http: &NativeHttp,
    _src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let id = url.trim().trim_start_matches("nh:");
    let json = nhentai_json(http, &format!("{NHENTAI}/api/v2/galleries/{id}")).await?;
    let pages = json
        .get("pages")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let pages = if pages > 0 {
        pages
    } else {
        json.get("num_pages").and_then(value_to_u64).unwrap_or(0) as usize
    };
    let title = nhentai_title(&json);
    let title = if title.is_empty() {
        format!("Gallery {id}")
    } else {
        title
    };
    let scanlator = json
        .get("scanlator")
        .and_then(Value::as_str)
        .and_then(opt_nonempty);
    Ok(vec![Chapter {
        id: hash_id(id),
        name: title,
        chapter_number: 1.0,
        page_count: pages as i32,
        scanlator,
        source_order: 0,
        is_read: false,
        url: format!("nh:{id}"),
    }])
}

pub async fn nhentai_pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let id = url.trim().trim_start_matches("nh:");
    let json = nhentai_json(http, &format!("{NHENTAI}/api/v2/galleries/{id}")).await?;
    let pages = nhentai_page_urls(&json);
    if pages.is_empty() {
        return Err("nhentai: this gallery has no pages (it may have been removed)".to_string());
    }
    Ok(pages)
}

// ------------------------------------------------------------------ Comizy
//
// Comizy (formerly MangaBuddy) is a Next.js front-end over api.comizy.io.
// Manga urls carry the short title id (`cz:<id>`), chapters carry both ids
// (`cz:<titleId>:<chapterId>`).
//
// `/titles/{id}/chapters/{cid}/images` only returns a 3-image preview, while
// `/titles/{id}/chapters/{cid}` carries the complete `data.chapter.pages[]`
// (139 pages for Jinx ch.111, matching the website's own reader payload).
//
// Page images are on rotating `*.cmzcdna.site` / `*.cmzcdnb.site` hosts behind
// a Referer gate: `https://comizy.io/` (or any comizy.io page URL) -> 200;
// `https://comizy.io` without the trailing slash, a missing Referer, or an
// api.comizy.io Referer -> 403. The registry base for Comizy must therefore
// carry the trailing slash (`https://comizy.io/`) so page reading and downloads
// send the accepted Referer.
const COMIZY_API: &str = "https://api.comizy.io";
const COMIZY_REFERER: &str = "https://comizy.io/";

fn comizy_ok(json: &Value) -> Result<(), String> {
    if json.get("success").and_then(Value::as_bool) == Some(false) {
        return Err(api_error_message(json));
    }
    Ok(())
}

async fn comizy_json(http: &NativeHttp, url: &str) -> Result<Value, String> {
    let json = get_json_retry(http, url, Some(COMIZY_REFERER))
        .await
        .map_err(|e| format!("Comizy: {e}"))?;
    comizy_ok(&json).map_err(|e| format!("Comizy: {e}"))?;
    Ok(json)
}

fn comizy_genres(item: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for g in slice(item.get("genres").unwrap_or(&NULL)) {
        let name = g
            .as_str()
            .map(str::to_string)
            .or_else(|| g.get("name").and_then(Value::as_str).map(str::to_string));
        if let Some(name) = name {
            let name = name.trim();
            if !name.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(name)) {
                out.push(name.to_string());
            }
        }
    }
    out
}

fn comizy_manga(src: &SourceDef, item: &Value) -> Option<Manga> {
    let id = value_to_string(item.get("id").unwrap_or(&NULL));
    if id.is_empty() {
        return None;
    }
    let title = ["name", "title"]
        .iter()
        .find_map(|k| item.get(*k).and_then(Value::as_str).map(str::trim))
        .unwrap_or_default()
        .to_string();
    let cover = item
        .get("cover")
        .or_else(|| item.get("thumbnail"))
        .and_then(Value::as_str)
        .map(|c| absolute_url(COMIZY_REFERER, c))
        .unwrap_or_default();
    let description = item
        .get("summary")
        .or_else(|| item.get("description"))
        .and_then(Value::as_str)
        .and_then(opt_nonempty);
    let status = value_to_string(item.get("status").unwrap_or(&NULL)).to_ascii_lowercase();
    let authors = people_names(item.get("authors").unwrap_or(&NULL));
    let artists = people_names(item.get("artists").unwrap_or(&NULL));
    Some(Manga {
        id: hash_id(&id),
        source_id: src.id as i64,
        title,
        thumbnail_url: cover,
        author: joined_names(authors),
        artist: joined_names(artists),
        description,
        genre: comizy_genres(item),
        status,
        in_library: false,
        url: format!("cz:{id}"),
    })
}

pub async fn comizy_listing(
    http: &NativeHttp,
    src: &SourceDef,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<Vec<Manga>, String> {
    let page = page.max(1);
    let path = match mode {
        // `sort=views` (popular) and `sort=latest` are both accepted by the
        // API; values like `updated` are rejected with HTTP 400.
        Mode::Popular => format!("titles/search?page={page}&sort=views"),
        Mode::Latest => format!("titles/search?page={page}&sort=latest"),
        Mode::Search => format!("titles/search?q={}&page={page}", enc(query)),
    };
    let json = comizy_json(http, &format!("{COMIZY_API}/{path}")).await?;
    let items: &[Value] = match json.pointer("/data/items").and_then(Value::as_array) {
        Some(a) => a.as_slice(),
        None => match json.get("data").and_then(Value::as_array) {
            Some(a) => a.as_slice(),
            None => {
                return Err(format!(
                    "Comizy: unexpected search response ({})",
                    api_error_message(&json)
                ))
            }
        },
    };
    Ok(items.iter().filter_map(|item| comizy_manga(src, item)).collect())
}

pub async fn comizy_details(
    http: &NativeHttp,
    src: &SourceDef,
    url: &str,
) -> Result<Manga, String> {
    let id = url.trim().strip_prefix("cz:").unwrap_or(url.trim());
    let json = comizy_json(http, &format!("{COMIZY_API}/titles/{id}")).await?;
    let title = json
        .pointer("/data/title")
        .filter(|t| t.is_object())
        .ok_or_else(|| format!("Comizy: missing title ({})", api_error_message(&json)))?;
    let mut manga = comizy_manga(src, title).ok_or_else(|| "Comizy: title has no id".to_string())?;
    if manga.title.is_empty() {
        manga.title = title
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    if manga.author.is_none() {
        manga.author = joined_names(people_names(title.get("authors").unwrap_or(&NULL)));
    }
    if manga.artist.is_none() {
        manga.artist = joined_names(people_names(title.get("artists").unwrap_or(&NULL)));
    }
    Ok(manga)
}

fn comizy_chapter(c: &Value, manga_id: &str, order: i32) -> Option<Chapter> {
    let cid = value_to_string(c.get("id").unwrap_or(&NULL));
    if cid.is_empty() {
        return None;
    }
    let num = c.get("number").and_then(value_to_f32).unwrap_or(0.0);
    let name = c
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Chapter {num}"));
    Some(Chapter {
        id: hash_id(&format!("{manga_id}:{cid}")),
        name,
        chapter_number: num,
        page_count: 0,
        scanlator: None,
        source_order: order,
        is_read: false,
        url: format!("cz:{manga_id}:{cid}"),
    })
}

pub async fn comizy_chapters(
    http: &NativeHttp,
    _src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let id = url.trim().strip_prefix("cz:").unwrap_or(url.trim());
    if id.is_empty() {
        return Err("Comizy: malformed title URL".to_string());
    }
    let mut out: Vec<Chapter> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    // The endpoint currently returns the entire list on page 1 and repeats it
    // for page=2, which the duplicate check turns into a single extra request.
    for page in 1..=30u32 {
        let json = comizy_json(
            http,
            &format!("{COMIZY_API}/titles/{id}/chapters?page={page}"),
        )
        .await?;
        let list = slice(json.pointer("/data/chapters").unwrap_or(&NULL));
        if list.is_empty() {
            break;
        }
        let mut added = 0usize;
        for c in list {
            let cid = value_to_string(c.get("id").unwrap_or(&NULL));
            if cid.is_empty() || !seen.insert(cid) {
                continue;
            }
            if let Some(chapter) = comizy_chapter(c, id, out.len() as i32) {
                out.push(chapter);
                added += 1;
            }
        }
        if added == 0 {
            break;
        }
    }
    if out.is_empty() {
        return Err("Comizy: no chapters found for this title".to_string());
    }
    Ok(out)
}

/// Full page list from a `/titles/{tid}/chapters/{cid}` payload:
/// `data.chapter.pages[].url` first, then `data.chapter.images[]`.
fn comizy_page_urls(json: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let chapter = json.pointer("/data/chapter").unwrap_or(&NULL);
    for p in slice(chapter.get("pages").unwrap_or(&NULL)) {
        let raw = match p {
            Value::String(s) => s.trim(),
            _ => p
                .get("url")
                .or_else(|| p.get("image"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default(),
        };
        let u = absolute_url(COMIZY_REFERER, raw);
        if !u.is_empty() {
            out.push(u);
        }
    }
    if out.is_empty() {
        for v in slice(chapter.get("images").unwrap_or(&NULL)) {
            let raw = match v {
                Value::String(s) => s.trim(),
                _ => v.get("url").and_then(Value::as_str).unwrap_or_default().trim(),
            };
            let u = absolute_url(COMIZY_REFERER, raw);
            if !u.is_empty() {
                out.push(u);
            }
        }
    }
    out
}

pub async fn comizy_pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let raw = url.trim().strip_prefix("cz:").unwrap_or(url.trim());
    let (manga_id, chapter_id) = raw
        .split_once(':')
        .ok_or_else(|| "Comizy: malformed chapter url".to_string())?;
    if manga_id.is_empty() || chapter_id.is_empty() {
        return Err("Comizy: malformed chapter url".to_string());
    }
    // The chapter endpoint carries the complete page list; the `/images`
    // endpoint only serves a 3-image preview.
    let json = comizy_json(
        http,
        &format!("{COMIZY_API}/titles/{manga_id}/chapters/{chapter_id}"),
    )
    .await?;
    let mut pages = comizy_page_urls(&json);
    if pages.is_empty() {
        // Tolerate API versions where only the images endpoint has the list.
        if let Ok(preview) = comizy_json(
            http,
            &format!("{COMIZY_API}/titles/{manga_id}/chapters/{chapter_id}/images"),
        )
        .await
        {
            for v in slice(preview.pointer("/data/images").unwrap_or(&NULL)) {
                if let Some(u) = v
                    .as_str()
                    .map(|s| absolute_url(COMIZY_REFERER, s))
                    .filter(|s| !s.is_empty())
                {
                    pages.push(u);
                }
            }
        }
    }
    if pages.is_empty() {
        return Err("Comizy: this chapter has no images".to_string());
    }
    Ok(pages)
}

// Keep the unused-import warning away while the theme engine is compiled in.
const _: Option<&MadaraCfg> = None;

// -------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn registry_source(name: &str) -> &'static SourceDef {
        crate::native::registry()
            .iter()
            .find(|s| s.name == name)
            .expect("source in registry")
    }

    // ---- helpers -----------------------------------------------------

    #[test]
    fn absolute_url_handles_every_shape() {
        assert_eq!(
            absolute_url("https://i.nhentai.net/", "galleries/1/1.jpg"),
            "https://i.nhentai.net/galleries/1/1.jpg"
        );
        assert_eq!(
            absolute_url("https://i.nhentai.net", "/galleries/1/1.jpg"),
            "https://i.nhentai.net/galleries/1/1.jpg"
        );
        assert_eq!(
            absolute_url("https://example.com/api/v1", "/covers/a.webp"),
            "https://example.com/covers/a.webp"
        );
        assert_eq!(
            absolute_url("https://example.com/api/", "covers/a.webp"),
            "https://example.com/api/covers/a.webp"
        );
        assert_eq!(
            absolute_url("https://comizy.io/", "//rx.comizy.io/covers/a.webp"),
            "https://rx.comizy.io/covers/a.webp"
        );
        assert_eq!(
            absolute_url("https://comizy.io/", "https://other.example/a.webp"),
            "https://other.example/a.webp"
        );
        assert_eq!(absolute_url("https://comizy.io/", "  "), "");
    }

    #[test]
    fn error_messages_from_various_apis() {
        let md = json!({"result":"error","errors":[{"id":"x","status":404,"title":"not_found_http_exception","detail":"No route found"}]});
        assert_eq!(api_error_message(&md), "No route found");
        let comick = json!({"message":"Not Found"});
        assert_eq!(api_error_message(&comick), "Not Found");
        let comizy = json!({"success":false,"message":"Sort field must be one of: newest, rating","errors":["Sort field must be one of: newest, rating"]});
        assert_eq!(api_error_message(&comizy), "Sort field must be one of: newest, rating");
        assert_eq!(api_error_message(&json!({})), "unknown API error");
    }

    #[test]
    fn transient_classification() {
        assert!(error_is_transient("error sending request for url (https://api.mangadex.org/x)"));
        assert!(error_is_transient("http 503 for https://api.mangadex.org/x"));
        assert!(error_is_transient("http 429 for https://api.comick.dev/x"));
        assert!(!error_is_transient("http 404 for https://api.mangadex.org/x"));
        assert!(!error_is_transient("http 403 for https://api.comick.dev/x"));
    }

    // ---- MangaDex ----------------------------------------------------

    #[test]
    fn mangadex_title_prefers_english_alt_title() {
        // Shape of the first item of /manga?order[followedCount]=desc.
        let attrs = json!({
            "title": {"ko-ro": "Na Honjaman Level-Up"},
            "altTitles": [{"ko": "나 혼자만 레벨업"}, {"en": "Solo Leveling"}, {"ja": "俺だけレベルアップな件"}],
            "description": {"en": "English description", "ko": "Korean"},
            "status": "completed",
            "tags": [
                {"attributes": {"name": {"en": "Action"}}},
                {"attributes": {"name": {"en": "Adventure"}}},
                {"attributes": {"name": {"en": "Action"}}}
            ]
        });
        assert_eq!(mangadex_title(&attrs), "Solo Leveling");
        assert_eq!(mangadex_tags(&attrs), vec!["Action", "Adventure"]);
        // With no English anywhere it falls back to the romanised title.
        let jp = json!({"title": {"ja-ro": "Sono Bisque Doll wa Koi o Suru"}, "altTitles": []});
        assert_eq!(mangadex_title(&jp), "Sono Bisque Doll wa Koi o Suru");
        // English title wins over altTitles.
        let en = json!({"title": {"en": "Primary"}, "altTitles": [{"en": "Alternate"}]});
        assert_eq!(mangadex_title(&en), "Primary");
    }

    #[test]
    fn mangadex_feed_items_parse_and_external_ones_are_filtered() {
        // Trimmed real shapes from /manga/{id}/feed?includes[]=scanlation_group.
        let feed = json!({
            "result": "ok",
            "total": 3,
            "data": [
                {"id": "b05d81f7-ea38-4b36-8ad5-802169d61b38",
                 "type": "chapter",
                 "attributes": {"chapter": "46", "title": null, "translatedLanguage": "he", "pages": 11, "externalUrl": null},
                 "relationships": [{"id": "g1", "type": "scanlation_group", "attributes": {"name": "MangaFan Israel"}}]},
                {"id": "f7d2cb75-83b2-426b-bdbd-032870c30abb",
                 "type": "chapter",
                 "attributes": {"chapter": "15", "title": "Dungeon Boss", "translatedLanguage": "en", "pages": 0, "externalUrl": "https://www.webnovel.com/comic/15227640605485"},
                 "relationships": [{"id": "g2", "type": "scanlation_group", "attributes": {"name": "Webnovel"}}]},
                {"id": "aa11", "type": "chapter",
                 "attributes": {"chapter": null, "title": "Oneshot", "translatedLanguage": "en", "pages": 5, "externalUrl": null},
                 "relationships": []}
            ]
        });
        let items = slice(&feed["data"]);
        let readable: Vec<&Value> = items.iter().filter(|c| mangadex_is_readable(c)).collect();
        assert_eq!(readable.len(), 2);

        let a = mangadex_chapter(readable[0], 0, true).unwrap();
        assert_eq!(a.name, "Chapter 46");
        assert_eq!(a.chapter_number, 46.0);
        assert_eq!(a.page_count, 11);
        assert_eq!(a.scanlator.as_deref(), Some("MangaFan Israel (he)"));
        assert_eq!(a.url, "md:b05d81f7-ea38-4b36-8ad5-802169d61b38");
        assert_eq!(a.id, hash_id("b05d81f7-ea38-4b36-8ad5-802169d61b38"));
        // English-only mode does not tag the language.
        let a_plain = mangadex_chapter(&items[0], 0, false).unwrap();
        assert_eq!(a_plain.scanlator.as_deref(), Some("MangaFan Israel"));

        let oneshot = mangadex_chapter(readable[1], 1, true).unwrap();
        assert_eq!(oneshot.name, "Oneshot");
        assert_eq!(oneshot.chapter_number, 0.0);
        // No scanlation group: the language tag is all that is shown.
        assert_eq!(oneshot.scanlator.as_deref(), Some("en"));
        assert_eq!(mangadex_chapter(readable[1], 1, false).unwrap().scanlator, None);
    }

    #[test]
    fn mangadex_at_home_urls_are_absolute_and_support_fallback() {
        let at_home = json!({
            "result": "ok",
            "baseUrl": "https://cmdxd98sb0x3yprd.mangadex.network",
            "chapter": {
                "hash": "abc123",
                "data": ["1-a.png", "2-b.png"],
                "dataSaver": ["1-a.jpg", "2-b.jpg"]
            }
        });
        assert_eq!(
            mangadex_page_urls(&at_home),
            vec![
                "https://cmdxd98sb0x3yprd.mangadex.network/data/abc123/1-a.png",
                "https://cmdxd98sb0x3yprd.mangadex.network/data/abc123/2-b.png"
            ]
        );
        let mut saver_only = at_home.clone();
        saver_only["chapter"]["data"] = json!([]);
        assert_eq!(
            mangadex_page_urls(&saver_only),
            vec![
                "https://cmdxd98sb0x3yprd.mangadex.network/data-saver/abc123/1-a.jpg",
                "https://cmdxd98sb0x3yprd.mangadex.network/data-saver/abc123/2-b.jpg"
            ]
        );
        let mut protocol_relative = at_home.clone();
        protocol_relative["baseUrl"] = json!("//cdn.example.test");
        protocol_relative["chapter"]["data"] = json!(["1.png"]);
        assert_eq!(
            mangadex_page_urls(&protocol_relative),
            vec!["https://cdn.example.test/data/abc123/1.png"]
        );
        // External/publisher chapter: at-home returns hash "" and no files.
        let external = json!({"result":"ok","baseUrl":"https://x.mangadex.network","chapter":{"hash":"","data":[],"dataSaver":[]}});
        assert!(mangadex_page_urls(&external).is_empty());
    }

    // ---- Comick ------------------------------------------------------

    #[test]
    fn comick_cover_uses_medium_variant_and_falls_back() {
        let item = json!({"md_covers":[{"h":1440,"w":960,"b2key":"pR5o5N.jpg"}]});
        assert_eq!(comick_cover(&item), "https://meo.comick.pictures/pR5o5N-m.jpg");
        // Original .png / .webp keys map to the derived -m.jpg rendition too.
        let png = json!({"md_covers":[{"b2key":"Z86nwv.png"}]});
        assert_eq!(comick_cover(&png), "https://meo.comick.pictures/Z86nwv-m.jpg");
        let fallback = json!({"md_covers":[], "cover_url":"https://meo.comick.pictures/abc.jpg"});
        assert_eq!(comick_cover(&fallback), "https://meo.comick.pictures/abc.jpg");
        assert_eq!(comick_cover(&json!({"md_cover":"rawkey.webp"})), "https://meo.comick.pictures/rawkey-m.jpg");
        assert_eq!(comick_cover(&json!({})), "");
    }

    #[test]
    fn comick_status_and_genre_shapes() {
        assert_eq!(comick_status(&json!({"status":1})), "ongoing");
        assert_eq!(comick_status(&json!({"status":2})), "completed");
        assert_eq!(comick_status(&json!({"status":3})), "cancelled");
        assert_eq!(comick_status(&json!({"status":4})), "hiatus");
        assert_eq!(comick_status(&json!({"status":"ongoing"})), "ongoing");
        assert_eq!(comick_status(&json!({})), "");

        // Detail shape: genres are only available as names through these two lists.
        let comic = json!({
            "genres": null,
            "md_comic_md_genres": [
                {"md_genres": {"name": "Action", "slug": "action"}},
                {"md_genres": {"name": "Fantasy", "slug": "fantasy"}}
            ],
            "mu_comic_categories": [
                {"score": 5, "mu_categories": {"title": "Academy"}},
                {"score": 4, "mu_categories": {"title": "Action"}}
            ]
        });
        // md_comic_md_genres wins; the noisy MangaUpdates tag list is ignored
        // whenever real genres exist.
        assert_eq!(comick_genres(&comic), vec!["Action", "Fantasy"]);
        // With no md genres at all, mu_categories provide a fallback.
        let mu_only = json!({"mu_comic_categories":[{"mu_categories":{"title":"Academy"}},{"mu_categories":{"title":"Action"}}]});
        assert_eq!(comick_genres(&mu_only), vec!["Academy", "Action"]);
        // Listing shape: numeric genre ids are skipped; string/object names kept.
        let listing = json!({"genres":[310, 305, "Drama", {"name": "Romance"}]});
        assert_eq!(comick_genres(&listing), vec!["Drama", "Romance"]);
    }

    #[test]
    fn comick_details_envelope_authors_and_artists() {
        // Trimmed real shape of /comic/{hid}: people live on the envelope.
        let json = json!({
            "comic": {"hid":"yDm32aOJ","title":"TBATE","slug":"00-the-beginning-after-the-end-1","status":4,"desc":"King Grey has unrivaled strength.","md_covers":[{"b2key":"pR5o5N.jpg"}],
                      "md_comic_md_genres":[{"md_genres":{"name":"Action"}}]},
            "authors": [{"name":"TurtleMe","slug":"turtle-me"}],
            "artists": [{"name":"Fuyuki23","slug":"fuyuki23"},{"name":"Eginhardt","slug":"eginhardt"}],
            "firstChap": {"hid":"r5bcQ_C5","chap":"1","lang":"en"}
        });
        let comic = json.get("comic").unwrap();
        assert_eq!(comick_title(comic), "TBATE");
        assert_eq!(comick_status(comic), "hiatus");
        assert_eq!(comick_cover(comic), "https://meo.comick.pictures/pR5o5N-m.jpg");
        assert_eq!(joined_names(people_names(&json["authors"])).as_deref(), Some("TurtleMe"));
        assert_eq!(joined_names(people_names(&json["artists"])).as_deref(), Some("Fuyuki23, Eginhardt"));
        assert_eq!(joined_names(people_names(&json!(["a", {"name":"b"}, {"name":"A"}]))).as_deref(), Some("a, b"));
        assert_eq!(people_names(&json!(null)).len(), 0);
    }

    #[test]
    fn comick_chapter_list_items() {
        let c = json!({"chap":"259.5","hid":"ma09_aFI","lang":"en","title":"Hiatus Announcement","group_name":["News"],"vol":null,"md_images":null});
        let ch = comick_chapter(&c, 0).unwrap();
        assert_eq!(ch.name, "Chapter 259.5 — Hiatus Announcement");
        assert_eq!(ch.chapter_number, 259.5);
        assert_eq!(ch.scanlator.as_deref(), Some("News"));
        assert_eq!(ch.url, "ckc:ma09_aFI");
        assert_eq!(ch.id, hash_id("ma09_aFI"));

        let untitled = json!({"chap":"259","hid":"UJRxYzty","title":null,"group_name":["QiScans"]});
        let ch2 = comick_chapter(&untitled, 1).unwrap();
        assert_eq!(ch2.name, "Chapter 259");
        assert_eq!(ch2.scanlator.as_deref(), Some("QiScans"));

        let numeric = json!({"chap":12.5,"hid":"x","title":"T","group_name":"Solo Group"});
        let ch3 = comick_chapter(&numeric, 2).unwrap();
        assert_eq!(ch3.name, "Chapter 12.5 — T");
        assert_eq!(ch3.chapter_number, 12.5);
        assert_eq!(ch3.scanlator.as_deref(), Some("Solo Group"));

        let oneshot = json!({"chap":null,"hid":"o","title":null,"group_name":[]});
        let ch4 = comick_chapter(&oneshot, 3).unwrap();
        assert_eq!(ch4.name, "Oneshot");
        assert_eq!(ch4.scanlator, None);
        assert!(comick_chapter(&json!({"hid":""}), 0).is_none());
    }

    #[test]
    fn comick_pages_from_md_images_previews_and_empty() {
        // Real shape for a chapter that still has images (1-page news post).
        let with_images = json!({
            "chapter": {
                "hid": "ma09_aFI", "chap": "259.5",
                "md_images": [{"h": null, "s": 2590691, "w": null, "id": 170223093, "url": null, "name": "0-CbU98PN-89Oye.png", "b2key": "0-OL0jJab_noylg.png", "gpurl": null}],
                "previews": [], "images": []
            },
            "canonical": "/comic/00-the-beginning-after-the-end-1/ma09_aFI-chapter-259.5-en"
        });
        assert_eq!(comick_page_urls(&with_images), vec!["https://meo.comick.pictures/0-OL0jJab_noylg.png"]);

        // Real shape for TBATE ch.1: upstream returns an empty list everywhere.
        let empty = json!({"chapter": {"hid": "r5bcQ_C5", "md_images": [], "images": [], "previews": []}, "externalUrl": "None"});
        assert!(comick_page_urls(&empty).is_empty());

        // The website's own fallback: previews with previewUrl / url / b2key.
        let previews = json!({"chapter": {"md_images": [], "previews": [
            {"b2key": "prev1.png"}, {"previewUrl": "https://meo.comick.pictures/prev2.jpg"}, {"url": "prev3.webp"}
        ]}});
        assert_eq!(comick_page_urls(&previews), vec![
            "https://meo.comick.pictures/prev1.png",
            "https://meo.comick.pictures/prev2.jpg",
            "https://meo.comick.pictures/prev3.webp"
        ]);

        // Images given as plain strings or with gpurl (Google storage path).
        let strings = json!({"chapter": {"md_images": ["abc.png", "https://meo.comick.pictures/def.jpg", {"gpurl": "storage-key"}]}});
        assert_eq!(comick_page_urls(&strings), vec![
            "https://meo.comick.pictures/abc.png",
            "https://meo.comick.pictures/def.jpg",
            "https://lh3.googleusercontent.com/storage-key"
        ]);
    }

    // ---- nhentai -----------------------------------------------------

    #[test]
    fn nhentai_thumb_accepts_string_and_object() {
        // Listing item (real shape).
        let listing = json!({"id": 709081, "thumbnail": "galleries/4431985/thumb.webp"});
        assert_eq!(nhentai_thumb(&listing), "https://t.nhentai.net/galleries/4431985/thumb.webp");
        // Detail payload (real shape): thumbnail is an object with path.
        let detail = json!({
            "id": 709081, "media_id": 4431985,
            "thumbnail": {"path": "galleries/4431985/thumb.webp", "width": 250, "height": 66},
            "cover": {"path": "galleries/4431985/cover.webp.webp", "width": 350, "height": 92}
        });
        assert_eq!(nhentai_thumb(&detail), "https://t.nhentai.net/galleries/4431985/thumb.webp");
        // No thumbnail object -> cover path on the same CDN.
        let cover_only = json!({"cover": {"path": "galleries/1/cover.jpg"}});
        assert_eq!(nhentai_thumb(&cover_only), "https://t.nhentai.net/galleries/1/cover.jpg");
        // Already absolute / protocol-relative values are not double-prefixed.
        assert_eq!(nhentai_thumb(&json!({"thumbnail": "https://t.nhentai.net/galleries/1/thumb.jpg"})), "https://t.nhentai.net/galleries/1/thumb.jpg");
        assert_eq!(nhentai_thumb(&json!({"thumbnail": "//t.nhentai.net/galleries/1/thumb.jpg"})), "https://t.nhentai.net/galleries/1/thumb.jpg");
        assert_eq!(nhentai_thumb(&json!({})), "");
    }

    #[test]
    fn nhentai_titles_from_listing_and_detail() {
        let detail = json!({"title": {"english": "[Dining] The Fall of Anetta", "pretty": "The Fall of Anetta"}});
        assert_eq!(nhentai_title(&detail), "[Dining] The Fall of Anetta");
        let no_english = json!({"title": {"english": null, "pretty": "Pretty title"}});
        assert_eq!(nhentai_title(&no_english), "Pretty title");
        let listing = json!({"english_title": "[ERO404] Something", "japanese_title": "何か", "title": null});
        assert_eq!(nhentai_title(&listing), "[ERO404] Something");
        let jp_only = json!({"english_title": null, "japanese_title": "日本語タイトル"});
        assert_eq!(nhentai_title(&jp_only), "日本語タイトル");
    }

    #[test]
    fn nhentai_page_urls_from_v2_gallery_payload() {
        let json = json!({
            "id": 709081, "media_id": 4431985, "num_pages": 3,
            "pages": [
                {"number": 1, "path": "galleries/4431985/1.webp", "width": 1280, "height": 335, "thumbnail": "galleries/4431985/1t.webp"},
                {"number": 2, "path": "galleries/4431985/2.jpg", "width": 800, "height": 1185},
                {"number": 3, "path": "//i.nhentai.net/galleries/4431985/3.png", "width": 800, "height": 1200},
                {"number": 4, "path": "", "width": 0, "height": 0}
            ]
        });
        assert_eq!(nhentai_page_urls(&json), vec![
            "https://i.nhentai.net/galleries/4431985/1.webp",
            "https://i.nhentai.net/galleries/4431985/2.jpg",
            "https://i.nhentai.net/galleries/4431985/3.png"
        ]);
        assert!(nhentai_page_urls(&json!({"pages": []})).is_empty());
    }

    // ---- Comizy ------------------------------------------------------

    #[test]
    fn comizy_manga_listing_item() {
        let src = registry_source("Comizy");
        let item = json!({
            "id": "yOdzgX5q", "url": "/jinx", "name": "Jinx", "alt_name": "ジンクス", "slug": "jinx",
            "cover": "https://rx.comizy.io/covers/60adf5a9b476.webp", "status": "ongoing", "rating": 3.34,
            "summary": "Physical therapist Kim Dan has been down on his luck.",
            "genres": [{"name": "Smut", "slug": "smut"}, {"name": "Drama"}, {"name": "Smut"}],
            "authors": [{"name": "Mingwa"}, {"name": "Fuyuki Nea"}]
        });
        let m = comizy_manga(src, &item).unwrap();
        assert_eq!(m.url, "cz:yOdzgX5q");
        assert_eq!(m.id, hash_id("yOdzgX5q"));
        assert_eq!(m.source_id, src.id as i64);
        assert_eq!(m.title, "Jinx");
        assert_eq!(m.thumbnail_url, "https://rx.comizy.io/covers/60adf5a9b476.webp");
        assert_eq!(m.status, "ongoing");
        assert_eq!(m.genre, vec!["Smut", "Drama"]);
        assert_eq!(m.author.as_deref(), Some("Mingwa, Fuyuki Nea"));
        assert!(m.description.as_deref().unwrap().starts_with("Physical therapist"));

        // Relative / protocol-relative covers are made absolute.
        let rel = json!({"id":"t1","title":"T","cover":"//rx.comizy.io/covers/a.webp","status":"Completed","genres":["Action"]});
        let m2 = comizy_manga(src, &rel).unwrap();
        assert_eq!(m2.title, "T");
        assert_eq!(m2.thumbnail_url, "https://rx.comizy.io/covers/a.webp");
        assert_eq!(m2.status, "completed");
        assert!(m2.author.is_none());
        assert!(comizy_manga(src, &json!({"id":"", "name":"x"})).is_none());
        assert!(comizy_manga(src, &json!({"id": 12345, "name":"Numeric id"})).is_some());
    }

    #[test]
    fn comizy_chapter_rows_carry_both_ids() {
        let c = json!({"id": "qObR2e1O", "url": "/jinx/chapter-111", "name": "Chapter 111", "slug": "chapter-111", "number": 199});
        let ch = comizy_chapter(&c, "yOdzgX5q", 0).unwrap();
        assert_eq!(ch.name, "Chapter 111");
        assert_eq!(ch.chapter_number, 199.0);
        assert_eq!(ch.url, "cz:yOdzgX5q:qObR2e1O");
        assert_eq!(ch.id, hash_id("yOdzgX5q:qObR2e1O"));
        let unnamed = json!({"id": "abc", "number": 7.5});
        let ch2 = comizy_chapter(&unnamed, "tid", 1).unwrap();
        assert_eq!(ch2.name, "Chapter 7.5");
        assert_eq!(ch2.chapter_number, 7.5);
        assert_eq!(ch2.url, "cz:tid:abc");
        assert!(comizy_chapter(&json!({"id": ""}), "tid", 0).is_none());
    }

    #[test]
    fn comizy_pages_use_full_chapter_payload_not_preview() {
        // Trimmed real shape of /titles/yOdzgX5q/chapters/qObR2e1O.
        let chapter = json!({
            "success": true, "message": "Chapter retrieved successfully",
            "data": {
                "content_type": "manga",
                "chapter": {
                    "id": "qObR2e1O", "name": "Chapter 111", "number": 199,
                    "images": [
                        "https://dx.cmzcdnb.site/e/E0AMWQAdVQQCB00DUltVUVMBVhlUCVULBgtXVlwCV1U.webp",
                        "https://ex.cmzcdnb.site/e/E0AMWQAdVQQCB00DUltVUVMBVhlSVQYBB1IAUgYHVQQ.webp",
                        "https://ax.cmzcdna.site/e/E0AMWQAdVQQCB00DUltVUVMBVhlQCFEABQNVAwYBXwU.webp",
                        "https://bx.cmzcdna.site/e/E0AMWQAdVQQCB00DUltVUVMBVhlVAQADWwEBAAMABFU.webp"
                    ],
                    "pages": [
                        {"url": "https://dx.cmzcdnb.site/e/E0AMWQAdVQQCB00DUltVUVMBVhlUCVULBgtXVlwCV1U.webp", "width": 1280, "height": 560},
                        {"url": "https://ex.cmzcdnb.site/e/E0AMWQAdVQQCB00DUltVUVMBVhlSVQYBB1IAUgYHVQQ.webp", "width": 1280, "height": 2399},
                        {"url": "https://ax.cmzcdna.site/e/E0AMWQAdVQQCB00DUltVUVMBVhlQCFEABQNVAwYBXwU.webp", "width": 1280, "height": 2399},
                        {"url": "https://bx.cmzcdna.site/e/E0AMWQAdVQQCB00DUltVUVMBVhlVAQADWwEBAAMABFU.webp", "width": 1280, "height": 2399}
                    ]
                },
                "next_chapter": null, "previous_chapter": {"id": "kNxlWn2N"}
            }
        });
        let urls = comizy_page_urls(&chapter);
        assert_eq!(urls.len(), 4);
        assert_eq!(urls[3], "https://bx.cmzcdna.site/e/E0AMWQAdVQQCB00DUltVUVMBVhlVAQADWwEBAAMABFU.webp");

        // Older/simpler payload: only `images`, possibly relative.
        let images_only = json!({"data": {"chapter": {"images": ["/e/a.webp", "https://ex.cmzcdnb.site/e/b.webp", "//ax.cmzcdna.site/e/c.webp"]}}});
        assert_eq!(comizy_page_urls(&images_only), vec![
            "https://comizy.io/e/a.webp",
            "https://ex.cmzcdnb.site/e/b.webp",
            "https://ax.cmzcdna.site/e/c.webp"
        ]);
        assert!(comizy_page_urls(&json!({"data": {"chapter": {"images": [], "pages": []}}})).is_empty());
    }

    // ---- live end-to-end (network; run explicitly, not part of normal tests)

    fn image_summary(bytes: &[u8]) -> String {
        match image::load_from_memory(bytes) {
            Ok(img) => format!(
                "DECODE OK {:?} {}x{} ({} bytes)",
                img.color(),
                img.width(),
                img.height(),
                bytes.len()
            ),
            Err(e) => format!(
                "DECODE FAIL ({e}) ({} bytes) head={:?}",
                bytes.len(),
                String::from_utf8_lossy(&bytes[..bytes.len().min(70)])
            ),
        }
    }

    /// Mirrors app.rs `referer_for` for the four API hosts.
    fn thumb_referer(src: &SourceDef, url: &str) -> String {
        if url.contains("comick.pictures") {
            "https://comick.dev".to_string()
        } else if url.contains("nhentai.net") {
            "https://nhentai.net".to_string()
        } else if url.contains("cmzcdn") {
            "https://comizy.io/".to_string()
        } else {
            src.base.to_string()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "hits the live internet; run: cargo test --offline live_api -- --ignored --nocapture"]
    async fn live_api_engines_end_to_end() {
        let http = NativeHttp::with_proxy(None);
        let mut report: Vec<String> = Vec::new();
        for name in ["MangaDex", "Comick", "nhentai", "Comizy"] {
            let src = registry_source(name);
            println!(
                "\n================ {name} (base={}) ================",
                src.base
            );
            let popular = match crate::native::listing(&http, src, Mode::Popular, 1, "").await {
                Ok(l) => l,
                Err(e) => {
                    println!("LISTING popular FAIL: {e}");
                    report.push(format!("{name}: LISTING FAIL {e}"));
                    continue;
                }
            };
            println!(
                "listing popular: {} items; first: {:?} | thumb={} | author={:?} | genre={:?} | status={:?} | desc_len={}",
                popular.len(),
                popular.first().map(|m| m.title.as_str()),
                popular.first().map(|m| m.thumbnail_url.as_str()).unwrap_or(""),
                popular.first().and_then(|m| m.author.as_deref()),
                popular.first().map(|m| m.genre.join(",")).unwrap_or_default(),
                popular.first().map(|m| m.status.as_str()).unwrap_or(""),
                popular.first().and_then(|m| m.description.as_deref()).map(str::len).unwrap_or(0)
            );
            match crate::native::listing(&http, src, Mode::Latest, 1, "").await {
                Ok(l) => println!(
                    "listing latest: {} items (first {:?})",
                    l.len(),
                    l.first().map(|m| m.title.as_str()).unwrap_or("")
                ),
                Err(e) => println!("LISTING latest FAIL: {e}"),
            }
            match crate::native::listing(&http, src, Mode::Search, 1, "solo").await {
                Ok(l) => println!(
                    "listing search 'solo': {} items (first {:?})",
                    l.len(),
                    l.first().map(|m| m.title.as_str()).unwrap_or("")
                ),
                Err(e) => println!("LISTING search FAIL: {e}"),
            }
            let first = match popular.first() {
                Some(m) => m.clone(),
                None => continue,
            };
            match crate::native::details(&http, src, &first.url).await {
                Ok(m) => println!(
                    "details: title={:?} author={:?} artist={:?} status={:?} genre={:?} thumb={} desc_len={}",
                    m.title,
                    m.author,
                    m.artist,
                    m.status,
                    m.genre,
                    m.thumbnail_url,
                    m.description.as_deref().map(str::len).unwrap_or(0)
                ),
                Err(e) => println!("DETAILS FAIL: {e}"),
            }
            let tref = thumb_referer(src, &first.thumbnail_url);
            match http.get_bytes(&first.thumbnail_url, Some(&tref)).await {
                Ok(b) => {
                    let s = image_summary(&b);
                    println!("thumb -> {s} | referer={tref}");
                    report.push(format!("{name}: thumb {s}"));
                }
                Err(e) => {
                    println!("THUMB FAIL: {e}");
                    report.push(format!("{name}: THUMB FAIL {e}"));
                }
            }
            let chapters = match crate::native::chapters(&http, src, &first.url).await {
                Ok(c) => c,
                Err(e) => {
                    println!("CHAPTERS FAIL: {e}");
                    report.push(format!("{name}: CHAPTERS FAIL {e}"));
                    continue;
                }
            };
            println!(
                "chapters: {} ; first 6: {:?}",
                chapters.len(),
                chapters
                    .iter()
                    .take(6)
                    .map(|c| format!(
                        "{} [{}] pages={}",
                        c.name,
                        c.scanlator.as_deref().unwrap_or("-"),
                        c.page_count
                    ))
                    .collect::<Vec<_>>()
            );
            report.push(format!("{name}: listing={} chapters={}", popular.len(), chapters.len()));
            let mut chosen: Option<Vec<String>> = None;
            let mut page_errors: Vec<String> = Vec::new();
            for ch in chapters.iter().take(40) {
                match crate::native::pages(&http, src, &ch.url).await {
                    Ok(p) if !p.is_empty() => {
                        println!(
                            "pages from chapter {:?} ({}) -> {} pages; first={}",
                            ch.name,
                            ch.url,
                            p.len(),
                            p[0]
                        );
                        chosen = Some(p);
                        break;
                    }
                    Ok(_) => page_errors.push(format!("{}: empty", ch.name)),
                    Err(e) => page_errors.push(format!("{}: {e}", ch.name)),
                }
            }
            match chosen {
                None => {
                    println!(
                        "PAGES FAIL: no chapter yielded pages; tried {}: {:?}",
                        page_errors.len(),
                        page_errors.iter().take(3).collect::<Vec<_>>()
                    );
                    report.push(format!("{name}: PAGES FAIL ({} chapters tried)", page_errors.len()));
                }
                Some(pages) => {
                    // Mirrors app.rs page viewing: the referer is src.base.
                    let page_ref = src.base.to_string();
                    for (i, u) in pages.iter().take(2).enumerate() {
                        match http.get_bytes(u, Some(&page_ref)).await {
                            Ok(b) => {
                                let s = image_summary(&b);
                                println!(
                                    "page[{i}] -> {s} | referer={page_ref} | host={}",
                                    u.split('/').nth(2).unwrap_or("")
                                );
                                report.push(format!("{name}: page{i} {s}"));
                            }
                            Err(e) => {
                                println!("PAGE[{i}] FAIL with referer {page_ref}: {e} | url={u}");
                                report.push(format!("{name}: page{i} FAIL {e}"));
                            }
                        }
                    }
                }
            }
        }
        println!("\n================ SUMMARY ================");
        for line in &report {
            println!("{line}");
        }
    }
}
