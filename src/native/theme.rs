//! Theme engines for HTML sites: WordPress "Madara", MangaStream layouts and
//! the Nato family (MangaNato / MangaKakalot / Natomanga / MangaGoku / MangaBats).
//!
//! Parsing is driven by a tolerant DOM tree (`html::Document`) and generic
//! heuristics rather than brittle CSS paths:
//!   * listings are anchors pointing at a series, with the cover coming from
//!     inside the anchor or from the card around it;
//!   * chapters are anchors (or the Nato JSON endpoint / Madara AJAX fragment)
//!     that belong to the current series, never recommendation sidebars;
//!   * pages are images inside the most specific reader container, with
//!     lazy-load attributes, JS-embedded arrays and gallery readers handled.
//! That keeps one engine usable across dozens of sites.

use super::{hash_id, html, MadaraCfg, Mode, NatoCfg, NativeHttp, SourceDef, StreamCfg};
use crate::model::{Chapter, Manga};
use html::Document;
use std::collections::{HashMap, HashSet};

// ------------------------------------------------------------------- URLs

/// Collapse `.` / `..` segments and duplicate slashes in a URL path.
fn normalize_path(path: &str) -> String {
    let trailing = path.ends_with('/') && path.len() > 1;
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    let mut s = String::from("/");
    s.push_str(&out.join("/"));
    if trailing && s != "/" {
        s.push('/');
    }
    s
}

/// Resolve `href` against `base` (a page URL or a site root). Handles absolute
/// URLs, protocol-relative `//cdn/...`, root-relative and relative paths,
/// query-only references, and strips `data:`/`javascript:` (returns "").
fn resolve_url(base: &str, href: &str) -> String {
    let href = href.trim();
    if href.is_empty() {
        return String::new();
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return href.to_string();
    }
    if let Some(rest) = href.strip_prefix("//") {
        let scheme = base
            .split("://")
            .next()
            .filter(|s| *s == "http" || *s == "https")
            .unwrap_or("https");
        return format!("{scheme}://{rest}");
    }
    if lower.starts_with("data:")
        || lower.starts_with("javascript:")
        || lower.starts_with("mailto:")
        || lower.starts_with("blob:")
        || lower.starts_with("tel:")
    {
        return String::new();
    }
    let b = base.strip_prefix("web:").unwrap_or(base).trim();
    let (scheme, rest) = match b.split_once("://") {
        Some((s, r)) => (s, r),
        None => ("https", b),
    };
    let (authority, base_path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let base_path = base_path.split(['?', '#']).next().unwrap_or("/");
    if authority.is_empty() {
        return href.to_string();
    }
    let (href_path, suffix) = match href.find(['?', '#']) {
        Some(i) => (&href[..i], &href[i..]),
        None => (href, ""),
    };
    let joined = if href_path.is_empty() {
        base_path.to_string()
    } else if href_path.starts_with('/') {
        href_path.to_string()
    } else {
        let dir = match base_path.rfind('/') {
            Some(i) => &base_path[..=i],
            None => "/",
        };
        format!("{dir}{href_path}")
    };
    let norm = normalize_path(&joined);
    format!("{scheme}://{authority}{norm}{suffix}")
}

/// Backwards-compatible alias: resolve a template path against a site base.
fn abs(base: &str, href: &str) -> String {
    resolve_url(base, href)
}

fn origin_of(url: &str) -> String {
    let u = url.strip_prefix("web:").unwrap_or(url);
    let Some((scheme, rest)) = u.split_once("://") else {
        return String::new();
    };
    let authority = rest.split('/').next().unwrap_or("");
    format!("{scheme}://{authority}")
}

/// Path component of an absolute/relative URL (always starts with `/` when a
/// host is present; query and fragment removed).
fn path_of(url: &str) -> String {
    let u = url.strip_prefix("web:").unwrap_or(url);
    let after = match u.split_once("://") {
        Some((_, r)) => r,
        None => u,
    };
    let path = match after.find('/') {
        Some(i) => &after[i..],
        None => "/",
    };
    path.split(['?', '#']).next().unwrap_or("/").to_string()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h = (bytes[i + 1] as char).to_digit(16);
            let l = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (h, l) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn slug_of(url: &str) -> String {
    let raw = url.strip_prefix("web:").unwrap_or(url);
    let path = path_of(raw);
    let trimmed = path.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or("");
    percent_decode(last)
}

fn dedupe_key(url: &str) -> String {
    url.trim()
        .trim_end_matches('/')
        .replace("://www.", "://")
        .to_ascii_lowercase()
}

fn clean_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn template(pattern: &str, page: u32, query: &str) -> String {
    pattern
        .replace("{page}", &page.to_string())
        .replace("{query}", &encode(query))
}

fn encode(s: &str) -> String {
    let mut out = String::new();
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

// ------------------------------------------------------------ link matching

fn series_href(href: &str) -> bool {
    let h = href.trim().to_ascii_lowercase();
    if h.is_empty() || h.starts_with('#') || h.starts_with("javascript:") {
        return false;
    }
    let path = h.split(['?', '#']).next().unwrap_or(&h);
    if path.contains("/manga/page")
        || (path.contains("/page/") && path.ends_with('/') && !path.contains("/manga/"))
    {
        return false;
    }
    let path_ok = [
        "/manga/", "/comic/", "/comics/", "/series/", "/serie/", "/webtoon/", "/title/",
        "/gallery/", "/doujin/", "/g/",
    ]
    .iter()
    .any(|p| h.contains(p));
    if !path_ok {
        return false;
    }
    if h.contains("/chapter") || h.contains("-chapter") || h.contains("/read") {
        return false;
    }
    // `/chap-` style chapter links must never be treated as series links.
    if h.contains("/chap-") || h.contains("/chap_") || h.contains("/chap/") {
        return false;
    }
    // Tags/categories/genres are never series pages, even if their slug looks
    // like one (e.g. `/tags/into-the-light-once-again-chapters/`).
    if h.contains("/tag/") || h.contains("/tags/") || h.contains("/genre/") || h.contains("/genres/")
        || h.contains("/category/") || h.contains("/manga-genre/") || h.contains("/comic-genre/")
        || h.contains("/manga-tag/") || h.contains("/manga-author/") || h.contains("/manga-artist/")
    {
        return false;
    }
    // The bare site root of each section (`/manga/`, `/comic/`, `/g/`) is chrome.
    let path_only = path.trim_end_matches('/');
    let last = path_only.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    if matches!(
        last.as_str(),
        "" | "manga" | "comic" | "comics" | "webtoon" | "series" | "manhwa" | "manhua" | "genre"
            | "genres" | "list" | "all" | "g" | "gallery" | "search" | "home"
    ) {
        return false;
    }
    true
}

fn chapter_href(href: &str) -> bool {
    let h = href.trim().to_ascii_lowercase();
    if h.is_empty() || h.starts_with('#') || h.starts_with("javascript:") {
        return false;
    }
    let path = h.split(['?', '#']).next().unwrap_or(&h);
    let trimmed = path.trim_end_matches('/');
    // Navigation roots and account pages are not chapters.
    if trimmed.ends_with("/chapters")
        || trimmed.ends_with("/chapter")
        || trimmed.ends_with("/chap")
        || trimmed.ends_with("/chapter-list")
        || trimmed.ends_with("/chapters-list")
        || h.contains("chapter-list")
        || h.contains("/reading-history")
        || h.contains("/reading_list")
        || h.contains("/bookmark")
        || h.contains("/login")
        || h.contains("/signup")
        || h.contains("/register")
        || h.contains("/user/")
    {
        return false;
    }
    // Tag / genre / category pages often contain "-chapter" in their slug
    // (e.g. `/manga-tag/martial-peak-chapter/`, `/manga-tag/read-...`).
    if h.contains("/tag/")
        || h.contains("/tags/")
        || h.contains("/genre/")
        || h.contains("/genres/")
        || h.contains("/category/")
        || h.contains("/manga-genre/")
        || h.contains("/comic-genre/")
        || h.contains("/manga-tag/")
        || h.contains("/manga-tags/")
        || h.contains("/manga-author/")
        || h.contains("/manga-artist/")
        || h.contains("/manga-status/")
        || h.contains("/manga-year/")
    {
        return false;
    }
    // A chapter URL must actually point at a chapter resource, not merely
    // contain the word (the old `h.contains("/read")` also matched `/read-more`).
    path.contains("/chapter-")
        || path.contains("/chapter_")
        || path.contains("/chapter/")
        || path.contains("-chapter-")
        || path.contains("-chapter/")
        || path.contains("/chapters/")
        || path.contains("/chap-")
        || path.contains("/chap_")
        || path.contains("/chap/")
        || (path.starts_with("/read-") && path.contains("chapter"))
        || (path.contains("/chapter") && path.chars().any(|c| c.is_ascii_digit()))
}

/// Parse a chapter number out of a display name. Prefers a number following
/// `Chapter`/`Chap`/`Ch.` so `Vol. 3 Chapter 12` yields 12, not 3.
fn chapter_number(text: &str) -> f32 {
    let lower = text.to_ascii_lowercase();
    for kw in ["chapter", "chap", "ch."] {
        if let Some(pos) = lower.find(kw) {
            let rest = &text[pos + kw.len()..];
            if let Some(n) = parse_number_prefix(rest) {
                return n;
            }
        }
    }
    for kw in ["ch ", "ch#"] {
        if let Some(pos) = lower.find(kw) {
            let rest = &text[pos + kw.len()..];
            if let Some(n) = parse_number_prefix(rest) {
                return n;
            }
        }
    }
    if let Some(n) = parse_number_prefix(text) {
        return n;
    }
    last_number_at_end(text).unwrap_or(0.0)
}

/// Last number at the very end of a display name (`Martial Peak 1` → 1,
/// `Kimetsu no Yaiba 205.6` → 205.6). Used only when no Chapter/Ch. keyword is
/// present, e.g. MangaHub's legacy "#N - Title N" labels.
fn last_number_at_end(text: &str) -> Option<f32> {
    let trimmed = text.trim_end_matches(|c: char| !c.is_ascii_digit() && c != '.');
    if !trimmed.ends_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let mut start = trimmed.len();
    let bytes = trimmed.as_bytes();
    while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
        start -= 1;
    }
    let num = trimmed[start..].trim_matches('.');
    if num.is_empty() {
        return None;
    }
    num.parse::<f32>().ok()
}

fn parse_number_prefix(text: &str) -> Option<f32> {
    let rest = text.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '#' | ':' | '.' | '-' | '–' | '—' | '_')
    });
    let mut num = String::new();
    let mut seen_digit = false;
    let mut seen_dot = false;
    for ch in rest.chars() {
        if ch.is_ascii_digit() {
            seen_digit = true;
            num.push(ch);
        } else if ch == '.' && seen_digit && !seen_dot {
            seen_dot = true;
            num.push(ch);
        } else {
            break;
        }
    }
    if !seen_digit {
        return None;
    }
    num.trim_end_matches('.').parse::<f32>().ok()
}

fn format_num(num: f32) -> String {
    if !num.is_finite() {
        return "0".to_string();
    }
    if (num.fract()).abs() < 1e-6 {
        format!("{num:.0}")
    } else {
        let s = format!("{num:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Chapter number encoded in a URL (`chapter-148`, `chapter-542-1` = 542.1,
/// `chapter-189.5`, `/chap-12/`). Returns 0 when none is found.
fn chapter_number_from_url(url: &str) -> f32 {
    let lower = url.to_ascii_lowercase();
    let path = lower
        .split(['?', '#'])
        .next()
        .unwrap_or(&lower)
        .trim_end_matches('/');
    for needle in [
        "chapter-", "chapter_", "/chapter/", "chap-", "chap_", "/chap/", "ch-", "ch_",
    ] {
        if let Some(pos) = path.rfind(needle) {
            let rest = &path[pos + needle.len()..];
            let tok: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
                .collect();
            if tok.is_empty() {
                continue;
            }
            let mut major_s = String::new();
            let mut idx = 0usize;
            for (i, ch) in tok.char_indices() {
                if ch.is_ascii_digit() || (ch == '.' && !major_s.is_empty() && !major_s.contains('.')) {
                    major_s.push(ch);
                    idx = i + ch.len_utf8();
                } else {
                    break;
                }
            }
            let major: f32 = major_s.trim_matches('.').parse().unwrap_or(0.0);
            if let Some(rem) = tok[idx..].strip_prefix('-') {
                let minor_digits: String = rem.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(m) = minor_digits.parse::<u32>() {
                    if m > 0 {
                        let frac = m as f32 / 10f32.powi(minor_digits.len() as i32);
                        if major > 0.0 || m > 0 {
                            return major + frac;
                        }
                    }
                }
            }
            if major > 0.0 {
                return major;
            }
        }
    }
    0.0
}

fn is_generic_chapter_label(name: &str) -> bool {
    let t = name.trim().to_ascii_lowercase();
    if t.is_empty() {
        return true;
    }
    let stripped: String = t
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || c.is_whitespace())
        .collect();
    let stripped = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    matches!(
        stripped.as_str(),
        "read"
            | "read first"
            | "read last"
            | "read now"
            | "start reading"
            | "start"
            | "latest"
            | "latest chapter"
            | "newest chapter"
            | "new chapter"
            | "first"
            | "last"
            | "next"
            | "prev"
            | "previous"
            | "chapter"
            | "chapters"
            | "read chapter"
            | "continue reading"
    )
}

// --------------------------------------------------------------- listing

fn is_noise_image(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    [
        "logo",
        "avatar",
        "banner",
        "favicon",
        "icon",
        "sprite",
        "loading",
        "placeholder",
        "whos.amung.us",
        "histats",
        "google-analytics",
        "doubleclick",
        "googletagmanager",
        "adservice",
        "adsystem",
        "/ads/",
        "advert",
        "/banner",
        "sponsor",
        "pixel.gif",
        "spacer.gif",
        "blank.gif",
        "gravatar",
        "emoji",
        "discord",
        "patreon",
    ]
    .iter()
    .any(|b| u.contains(b))
}

#[derive(Debug, Clone)]
struct ImgRef {
    url: String,
    alt: String,
    title: String,
}

fn collect_images(doc: &Document, idx: usize, base: &str, include_self: bool) -> Vec<ImgRef> {
    let mut ids: Vec<usize> = Vec::new();
    if include_self && doc.nodes.get(idx).map(|n| n.tag == "img").unwrap_or(false) {
        ids.push(idx);
    }
    for (id, _) in doc.descendant_images(idx) {
        ids.push(id);
    }
    let mut out = Vec::new();
    for id in ids {
        let Some(raw) = doc.image_url(id) else { continue };
        if raw.starts_with("data:") || raw.starts_with("blob:") {
            continue;
        }
        let abs = resolve_url(base, &raw);
        if abs.is_empty() || is_noise_image(&abs) {
            continue;
        }
        let el = &doc.nodes[id];
        out.push(ImgRef {
            url: abs,
            alt: clean_text(el.attr("alt").unwrap_or("")),
            title: clean_text(el.attr("title").unwrap_or("")),
        });
    }
    out
}

fn norm_alpha(s: &str) -> String {
    s.to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn image_matches(im: &ImgRef, title: &str, slug: &str) -> bool {
    let t = norm_alpha(title);
    let alt = norm_alpha(&im.alt);
    let it = norm_alpha(&im.title);
    if !t.is_empty() {
        for cand in [&alt, &it] {
            if cand.is_empty() {
                continue;
            }
            if *cand == t {
                return true;
            }
            if t.chars().count() >= 4 && cand.contains(&t) {
                return true;
            }
            if cand.chars().count() >= 4 && t.contains(cand.as_str()) {
                return true;
            }
        }
    }
    let s = norm_alpha(slug);
    if s.chars().count() >= 4 {
        let u = im.url.to_ascii_lowercase();
        if u.contains(slug) || u.contains(&s) {
            return true;
        }
    }
    false
}

fn best_matching_image(imgs: &[ImgRef], title: &str, slug: &str) -> Option<String> {
    imgs.iter()
        .find(|im| image_matches(im, title, slug))
        .map(|im| im.url.clone())
}

const NOISE_TITLES: [&str; 13] = [
    "next",
    "prev",
    "previous",
    "home",
    "login",
    "register",
    "random",
    "search",
    "menu",
    "more",
    "read more",
    "read first",
    "read last",
];

fn is_generic_title(s: &str) -> bool {
    let t = s.trim().to_ascii_lowercase();
    if t.is_empty() {
        return true;
    }
    if !t.chars().any(|c| c.is_alphanumeric()) {
        return true;
    }
    matches!(
        t.as_str(),
        "read"
            | "read more"
            | "read now"
            | "read online"
            | "view"
            | "view more"
            | "view all"
            | "details"
            | "more"
            | "more info"
            | "click here"
            | "image"
            | "photo"
            | "gallery"
            | "chapter"
            | "chapters"
            | "next"
            | "prev"
            | "previous"
            | "home"
            | "login"
            | "register"
            | "random"
            | "search"
            | "menu"
            | "chapter list"
            | "latest"
            | "new"
            | "hot"
            | "popular"
            | "top"
            | "ongoing"
            | "completed"
            | "bookmark"
            | "follow"
            | "share"
            | "read first"
            | "read last"
            | "start reading"
            | "read chapter"
            | "next chapter"
            | "previous chapter"
            | "comments"
            | "comment"
    )
}

/// Best (title, rank) this anchor can contribute. Rank 3 = explicit title
/// (title attr / heading / real link text), 2 = image alt, 1 = weak fallback.
fn title_from_anchor(doc: &Document, ai: usize) -> (String, u8) {
    let a = &doc.nodes[ai];
    if let Some(t) = a.attr("title") {
        let t = clean_text(t);
        if t.chars().count() >= 2 && !is_generic_title(&t) {
            return (t, 3);
        }
    }
    // Headings nested in the anchor are usually the clean title.
    for id in doc.descendants(ai) {
        let el = &doc.nodes[id];
        if matches!(el.tag.as_str(), "h1" | "h2" | "h3" | "h4" | "h5") {
            let t = clean_text(&el.text());
            if t.chars().count() >= 2 && !is_generic_title(&t) {
                return (t, 3);
            }
        }
    }
    let text = clean_text(&a.text());
    if text.chars().count() >= 2 && !is_generic_title(&text) && text.chars().count() <= 180 {
        return (text, 3);
    }
    // Image alt / title attributes often carry the real title when the anchor
    // text is empty or just "Read".
    for id in doc.descendants(ai) {
        let el = &doc.nodes[id];
        if el.tag == "img" {
            for attr in ["alt", "title"] {
                let t = clean_text(el.attr(attr).unwrap_or(""));
                if t.chars().count() >= 2 && !is_generic_title(&t) {
                    return (t, 2);
                }
            }
        }
    }
    if !text.is_empty() && !is_generic_title(&text) {
        return (text, 1);
    }
    if let Some(t) = a.attr("title") {
        let t = clean_text(t);
        if !t.is_empty() && !is_generic_title(&t) {
            return (t, 1);
        }
    }
    (String::new(), 0)
}

/// Some themes append the type and rating to the card title
/// ("Magic Emperor Manhua 3.7", "Nano Machine Manhwa 4.6"). Strip only that
/// specific trailing pattern so real titles ending in a number survive.
fn clean_listing_title(s: &str) -> String {
    let t = clean_text(s);
    let tokens: Vec<&str> = t.split_whitespace().collect();
    if tokens.len() >= 3 {
        let last = tokens[tokens.len() - 1];
        let prev = tokens[tokens.len() - 2].to_ascii_lowercase();
        let is_type = matches!(
            prev.as_str(),
            "manhua" | "manhwa" | "manga" | "webtoon" | "novel" | "comic"
        );
        if is_type && !last.is_empty() && last.chars().all(|c| c.is_ascii_digit() || c == '.') {
            if last.parse::<f32>().is_ok() {
                return tokens[..tokens.len() - 2].join(" ");
            }
        }
    }
    t
}

struct ItemAcc {
    href: String,
    title: String,
    title_rank: u8,
    cover: String,
    anchors: Vec<usize>,
}

/// `(href, title, cover)` for every series card on the page. Dedupe by
/// canonical URL and merge partial cards (gallery sites often have a separate
/// image anchor and title anchor pointing at the same gallery).
fn parse_items(html_text: &str, base_url: &str) -> Vec<(String, String, String)> {
    let doc = Document::parse(html_text);
    parse_items_doc(&doc, base_url)
}

fn parse_items_doc(doc: &Document, base_url: &str) -> Vec<(String, String, String)> {
    let mut groups: Vec<ItemAcc> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();

    for ai in doc.nodes_by_tag("a") {
        let a = &doc.nodes[ai];
        let Some(href_raw) = a.attr("href") else { continue };
        let href_raw = href_raw.trim();
        if href_raw.is_empty() || href_raw.starts_with('#') {
            continue;
        }
        let lower_href = href_raw.to_ascii_lowercase();
        if lower_href.starts_with("javascript:") || lower_href.starts_with("mailto:") {
            continue;
        }
        if !series_href(href_raw) {
            continue;
        }
        let href_abs = resolve_url(base_url, href_raw);
        if href_abs.is_empty() {
            continue;
        }
        // `/manga/`, `/comic/`, `/g/` … navigation roots.
        let path = path_of(&href_abs);
        let last = path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(
            last.as_str(),
            "" | "manga" | "comic" | "comics" | "webtoon" | "series" | "manhwa" | "manhua"
                | "genre" | "genres" | "list" | "all" | "g" | "gallery" | "search" | "home"
        ) {
            continue;
        }

        let (title, rank) = title_from_anchor(doc, ai);
        let inner_imgs = collect_images(doc, ai, base_url, false);
        let mut cover = inner_imgs.first().map(|i| i.url.clone()).unwrap_or_default();
        if cover.is_empty() && rank <= 1 && title.is_empty() {
            continue;
        }

        let key = dedupe_key(&href_abs);
        let gi = if let Some(&gi) = index.get(&key) {
            gi
        } else {
            let gi = groups.len();
            groups.push(ItemAcc {
                href: href_raw.to_string(),
                title: String::new(),
                title_rank: 0,
                cover: String::new(),
                anchors: Vec::new(),
            });
            index.insert(key, gi);
            gi
        };
        let g = &mut groups[gi];
        if rank > g.title_rank || (g.title.is_empty() && !title.is_empty()) {
            g.title = title;
            g.title_rank = rank;
        }
        if g.cover.is_empty() && !cover.is_empty() {
            g.cover = cover.clone();
        }
        g.anchors.push(ai);
        let _ = &mut cover;
    }

    // Second pass: covers that live in the card around the anchor (carousel
    // slides, grid cards, Next.js overlays, gallery thumbnails…).
    for g in groups.iter_mut() {
        if !g.cover.is_empty() || g.title.is_empty() {
            continue;
        }
        let href_abs = resolve_url(base_url, &g.href);
        let slug = slug_of(&href_abs);
        for &ai in &g.anchors {
            if let Some(cov) = cover_from_card(doc, base_url, ai, &g.title, &slug) {
                g.cover = cov;
                break;
            }
        }
    }

    let mut out = Vec::new();
    for g in groups {
        let title = clean_listing_title(&g.title);
        if title.chars().count() < 2 || is_generic_title(&title) {
            continue;
        }
        if g.cover.is_empty() && title.chars().count() < 8 {
            continue;
        }
        if g.cover.is_empty() && NOISE_TITLES.iter().any(|n| title.eq_ignore_ascii_case(n)) {
            continue;
        }
        out.push((g.href.clone(), title, g.cover.clone()));
    }
    out
}

/// Look for the card image in the ancestors of an anchor that does not wrap
/// its own `<img>`. Stops as soon as the ancestor spans multiple series cards.
fn cover_from_card(
    doc: &Document,
    base_url: &str,
    anchor: usize,
    title: &str,
    slug: &str,
) -> Option<String> {
    let mut cur = doc.nodes.get(anchor).and_then(|n| n.parent);
    let mut depth = 0usize;
    while let Some(p) = cur {
        depth += 1;
        if depth > 5 {
            break;
        }
        let el = doc.nodes.get(p)?;
        if matches!(el.tag.as_str(), "body" | "html" | "head" | "nav" | "footer" | "main") {
            break;
        }
        let imgs = collect_images(doc, p, base_url, false);
        if !imgs.is_empty() {
            // Count distinct series links in this ancestor. More than one means
            // it is a shared grid/list container, not this card.
            let mut series: HashSet<String> = HashSet::new();
            for id in doc.descendants(p) {
                let n = &doc.nodes[id];
                if n.tag == "a" {
                    if let Some(h) = n.attr("href") {
                        if series_href(h) {
                            series.insert(dedupe_key(&resolve_url(base_url, h)));
                        }
                    }
                }
            }
            let shared = series.len() > 1;
            if let Some(m) = best_matching_image(&imgs, title, slug) {
                return Some(m);
            }
            if !shared && imgs.len() == 1 {
                return Some(imgs[0].url.clone());
            }
            if shared || imgs.len() > 1 {
                // Ambiguous card: never guess a neighbour's cover.
                return None;
            }
        }
        cur = el.parent;
    }
    None
}

fn to_manga(src: &SourceDef, items: Vec<(String, String, String)>) -> Vec<Manga> {
    items
        .into_iter()
        .map(|(href, title, cover)| Manga {
            id: hash_id(&href),
            source_id: src.id as i64,
            title,
            thumbnail_url: if cover.is_empty() {
                String::new()
            } else {
                resolve_url(src.base, &cover)
            },
            author: None,
            artist: None,
            description: None,
            genre: Vec::new(),
            status: String::new(),
            in_library: false,
            url: format!("web:{href}"),
        })
        .collect()
}

fn filter_items(
    items: Vec<(String, String, String)>,
    query: &str,
) -> Vec<(String, String, String)> {
    let q = query.to_ascii_lowercase();
    let mut out: Vec<(String, String, String)> = items
        .into_iter()
        .filter(|(_, title, _)| title.to_ascii_lowercase().contains(&q))
        .collect();
    out.truncate(60);
    out
}

fn detail_url(src: &SourceDef, url: &str) -> String {
    let key = url.strip_prefix("web:").unwrap_or(url);
    resolve_url(src.base, key)
}

// ---------------------------------------------------------------- details

fn meta_content(doc: &Document, key: &str) -> String {
    for id in doc.nodes_by_tag("meta") {
        let n = &doc.nodes[id];
        let k = n
            .attr("property")
            .or_else(|| n.attr("name"))
            .or_else(|| n.attr("itemprop"))
            .unwrap_or("");
        if k.eq_ignore_ascii_case(key) {
            if let Some(c) = n.attr("content") {
                let c = clean_text(c);
                if !c.is_empty() {
                    return c;
                }
            }
        }
    }
    String::new()
}

fn cover_image(doc: &Document, base_url: &str) -> String {
    for key in ["og:image", "og:image:secure_url", "twitter:image", "twitter:image:src"] {
        let og = meta_content(doc, key);
        if !og.is_empty() && !og.starts_with("data:") && !is_noise_image(&og) {
            return resolve_url(base_url, &og);
        }
    }
    const NEEDLES: [&str; 10] = [
        "summary_image",
        "summary-content",
        "manga-poster",
        "book-cover",
        "cover",
        "poster",
        "thumb",
        "gallery_first",
        "gallery_top",
        "main-cover",
    ];
    for needle in NEEDLES {
        for id in 0..doc.nodes.len() {
            let el = &doc.nodes[id];
            if !matches!(el.tag.as_str(), "div" | "figure" | "a" | "section" | "span" | "img" | "article") {
                continue;
            }
            let marker = format!("{} {}", el.class(), el.id()).to_ascii_lowercase();
            if !marker.contains(needle) {
                continue;
            }
            if el.tag == "img" {
                if let Some(raw) = doc.image_url(id) {
                    let abs = resolve_url(base_url, &raw);
                    if !abs.is_empty() && !is_noise_image(&abs) {
                        return abs;
                    }
                }
            }
            let imgs = collect_images(doc, id, base_url, false);
            if let Some(im) = imgs.into_iter().next() {
                return im.url;
            }
        }
    }
    for id in doc.nodes_by_tag("img") {
        if let Some(raw) = doc.image_url(id) {
            let abs = resolve_url(base_url, &raw);
            if !abs.is_empty() && !abs.starts_with("data:") && !is_noise_image(&abs) {
                return abs;
            }
        }
    }
    String::new()
}

fn summary_text(doc: &Document) -> Option<String> {
    const NEEDLES: [&str; 11] = [
        "description-summary",
        "summary__content",
        "summary-content",
        "summary_content",
        "manga-excerpt",
        "manga-summary",
        "synopsis",
        "description",
        "summary",
        "contentbox",
        "entry-content",
    ];
    let mut best = String::new();
    for tag in ["div", "p", "section", "article", "span"] {
        for id in doc.nodes_by_tag(tag) {
            let node = &doc.nodes[id];
            if node.class().is_empty() && node.id().is_empty() {
                continue;
            }
            let marker = format!("{} {}", node.class(), node.id()).to_ascii_lowercase();
            if !NEEDLES.iter().any(|n| marker.contains(n)) {
                continue;
            }
            let text = node.text();
            if text.chars().count() > best.chars().count() {
                best = text;
            }
        }
    }
    if best.chars().count() < 40 {
        best = meta_content(doc, "og:description");
        if best.is_empty() {
            best = meta_content(doc, "description");
        }
    }
    let cleaned = clean_summary(&best);
    if cleaned.chars().count() < 30 {
        None
    } else {
        Some(cleaned)
    }
}

fn clean_summary(text: &str) -> String {
    let mut t = text.trim().to_string();
    let lower = t.to_ascii_lowercase();
    if let Some(pos) = lower.find("summary:") {
        if pos < 70 {
            t = t[pos + "summary:".len()..].trim().to_string();
        }
    }
    t
}

fn genre_tags(doc: &Document) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in doc.nodes_by_tag("a") {
        let a = &doc.nodes[id];
        let Some(href) = a.attr("href") else { continue };
        let h = href.to_ascii_lowercase();
        let is_tag = [
            "/genre/",
            "/genres/",
            "/manga-genre/",
            "/comic-genre/",
            "/manhwa-genre/",
            "/manhua-genre/",
            "/webtoon-genre/",
            "/serie-genre/",
            "/tag/",
            "genre=",
        ]
        .iter()
        .any(|p| h.contains(p));
        if !is_tag {
            continue;
        }
        let t = clean_text(&a.text());
        if t.is_empty() || t.chars().count() > 28 {
            continue;
        }
        if t.eq_ignore_ascii_case("all") || t.eq_ignore_ascii_case("genres") {
            continue;
        }
        if !out.iter().any(|g| g.eq_ignore_ascii_case(&t)) {
            out.push(t);
        }
    }
    out
}

/// Value that follows a label like `Status: Ongoing` in collapsed page text.
fn label_value(text: &str, labels: &[&str]) -> String {
    let lower = text.to_ascii_lowercase();
    for label in labels {
        let Some(pos) = lower.find(label) else { continue };
        let rest = text[pos + label.len()..].trim_start_matches([':', ' ', '\t', '(']);
        let stop = [
            "status",
            "last updated",
            "author",
            "artist",
            "view",
            "rating",
            "genres",
            "alternative",
        ]
        .iter()
        .filter(|s| !label.contains(*s))
        .filter_map(|s| rest.to_ascii_lowercase().find(s))
        .min()
        .unwrap_or_else(|| rest.len().min(40));
        let value = rest[..stop].trim().trim_end_matches([':', '·', '|']).trim();
        if !value.is_empty() {
            return value.chars().take(40).collect();
        }
    }
    String::new()
}

fn manga_from_detail(src: &SourceDef, url: &str, body: &str) -> Manga {
    let doc = Document::parse(body);
    let mut title = String::new();
    for id in doc.nodes_by_tag("h1") {
        let t = clean_text(&doc.nodes[id].text());
        if !t.is_empty() {
            title = t;
            break;
        }
    }
    if title.is_empty() {
        title = meta_content(&doc, "og:title");
    }
    if title.is_empty() {
        for id in doc.nodes_by_tag("title") {
            let t = clean_text(&doc.nodes[id].text());
            if !t.is_empty() {
                title = t;
                break;
            }
        }
        if let Some((head, _)) = title.split_once('|') {
            title = head.trim().to_string();
        }
        if let Some((head, _)) = title.split_once(" - ") {
            title = head.trim().to_string();
        }
    }
    let collapsed = doc.text();
    let cover = cover_image(&doc, src.base);
    let author = label_value(&collapsed, &["author(s)", "author ", "author:"]);
    let status = label_value(&collapsed, &["status:", "status "]);
    Manga {
        id: hash_id(url.strip_prefix("web:").unwrap_or(url)),
        source_id: src.id as i64,
        title: if title.is_empty() {
            String::from("Manga")
        } else {
            title
        },
        thumbnail_url: if cover.is_empty() {
            String::new()
        } else {
            resolve_url(src.base, &cover)
        },
        author: (!author.is_empty()).then_some(author),
        artist: None,
        description: summary_text(&doc),
        genre: genre_tags(&doc),
        status: if status.len() > 24 { String::new() } else { status },
        in_library: false,
        url: url.to_string(),
    }
}

// ------------------------------------------------------------- chapters

fn belongs_to_series(chapter_url: &str, detail: &str, slug: &str) -> bool {
    let ch_path = path_of(chapter_url).to_ascii_lowercase();
    let d_path = path_of(detail).to_ascii_lowercase();
    let prefix = if d_path.ends_with('/') {
        d_path.clone()
    } else {
        format!("{d_path}/")
    };
    if !prefix.is_empty() && prefix != "/" && ch_path.starts_with(&prefix) {
        return true;
    }
    let slug = percent_decode(slug).to_ascii_lowercase();
    if slug.chars().count() < 3 {
        return false;
    }
    let decoded = percent_decode(&ch_path);
    let path_no_trail = decoded.trim_end_matches('/');
    if path_no_trail.split('/').any(|seg| seg == slug) {
        return true;
    }
    if let Some(file) = path_no_trail.rsplit('/').next() {
        if file.contains(&slug) {
            return true;
        }
    }
    false
}

/// Extract chapter `(absolute_url, name)` pairs from a detail page/fragment.
/// Only links belonging to the current series are kept, which drops the
/// "latest chapters from other series" sidebars Madara/Stream sites embed.
fn html_chapter_links(doc: &Document, page_url: &str, slug: &str, strict: bool) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for id in doc.nodes_by_tag("a") {
        let a = &doc.nodes[id];
        let Some(href_raw) = a.attr("href") else { continue };
        let href_raw = href_raw.trim();
        if href_raw.is_empty() || href_raw.starts_with('#') {
            continue;
        }
        let abs = resolve_url(page_url, href_raw);
        if abs.is_empty() || !chapter_href(&abs) {
            continue;
        }
        if !belongs_to_series(&abs, page_url, slug) {
            continue;
        }
        let mut name = clean_text(&a.text());
        if name.is_empty() {
            name = clean_text(a.attr("title").unwrap_or(""));
        }
        if name.chars().count() > 160 {
            if strict {
                continue;
            }
            name = name.chars().take(120).collect();
        }
        out.push((abs, name));
    }
    out
}

/// Remove the trailing ` MM-DD-YYYY` (or `YYYY-MM-DD`) date that MangaHub and
/// MangaReader.site append directly to chapter labels.
fn strip_trailing_date(s: &str) -> String {
    let t = s.trim_end();
    if t.len() < 10 || !t.is_char_boundary(t.len() - 10) {
        return t.to_string();
    }
    let tail = &t[t.len() - 10..];
    if !tail.is_ascii() {
        return t.to_string();
    }
    let c: Vec<char> = tail.chars().collect();
    if c.len() != 10 {
        return t.to_string();
    }
    let mmddyyyy = c[0].is_ascii_digit()
        && c[1].is_ascii_digit()
        && c[2] == '-'
        && c[3].is_ascii_digit()
        && c[4].is_ascii_digit()
        && c[5] == '-'
        && c[6..10].iter().all(|x| x.is_ascii_digit());
    let yyyymmdd = c[0..4].iter().all(|x| x.is_ascii_digit())
        && c[4] == '-'
        && c[5].is_ascii_digit()
        && c[6].is_ascii_digit()
        && c[7] == '-'
        && c[8].is_ascii_digit()
        && c[9].is_ascii_digit();
    if mmddyyyy || yyyymmdd {
        t[..t.len() - 10].trim_end().to_string()
    } else {
        t.to_string()
    }
}

fn is_relative_time_unit(word: &str) -> bool {
    matches!(
        word,
        "second" | "seconds" | "sec" | "secs" | "minute" | "minutes" | "min" | "mins" | "hour"
            | "hours" | "hr" | "hrs" | "day" | "days" | "week" | "weeks" | "month" | "months"
            | "year" | "years"
    )
}

/// Drop relative timestamps themes glue onto chapter names
/// (`Chapter 944 3 weeks ago` → `Chapter 944`).
fn strip_trailing_relative_time(s: &str) -> String {
    let mut tokens: Vec<&str> = s.split_whitespace().collect();
    loop {
        let n = tokens.len();
        if n == 0 {
            break;
        }
        let last = tokens[n - 1].to_ascii_lowercase();
        let mut cut = 0usize;
        if last == "ago" && n >= 3 {
            let unit = tokens[n - 2].to_ascii_lowercase();
            let amount = tokens[n - 3].to_ascii_lowercase();
            let amount_ok = amount.parse::<f32>().is_ok()
                || matches!(amount.as_str(), "a" | "an" | "one" | "few" | "couple");
            if is_relative_time_unit(&unit) && amount_ok {
                cut = 3;
            }
        } else if last == "now" && n >= 2 && tokens[n - 2].eq_ignore_ascii_case("just") {
            cut = 2;
        } else if matches!(last.as_str(), "yesterday" | "today") {
            cut = 1;
        }
        if cut == 0 {
            break;
        }
        tokens.truncate(n - cut);
    }
    tokens.join(" ")
}

/// Normalise chapter labels from the varied themes (MangaHub's
/// `#3862 - Chapter 386212-22-2025`, AquaManga's `Chapter 944 3 weeks ago`, …).
fn clean_chapter_name(raw: &str) -> String {
    let mut s = clean_text(raw);
    s = strip_trailing_relative_time(&s);
    s = strip_trailing_date(&s);
    // MangaHub/MangaReader.site prefix: "#3862 - Title". The number before the
    // dash is the real chapter number, so keep it when the title part does not
    // carry a number of its own (numeric-id URLs are internal ids, not chapters).
    if s.starts_with('#') {
        if let Some(pos) = s.find(" - ") {
            let prefix = &s[1..pos];
            if !prefix.is_empty()
                && prefix
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
            {
                let rest = s[pos + 3..].trim().to_string();
                if chapter_number(&rest) > 0.0 {
                    s = rest;
                } else if rest.is_empty() {
                    s = format!("Chapter {prefix}");
                } else {
                    s = format!("Chapter {prefix} - {rest}");
                }
            }
        }
    }
    s = strip_trailing_date(&s);
    clean_text(&s)
}

/// Does the URL's final segment encode this chapter number
/// (`chapter-3862`, `...-chapter-190`, `chapter-311-5` for 311.5)?
fn url_matches_chapter_number(url: &str, num: f32) -> bool {
    if num <= 0.0 || !num.is_finite() {
        return false;
    }
    let path = path_of(url).to_ascii_lowercase();
    let trimmed = path.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or("");
    let n = format_num(num);
    let alt = n.replace('.', "-");
    let mut pats = vec![
        format!("chapter-{n}"),
        format!("chapter_{n}"),
        format!("chap-{n}"),
        format!("chapter/{n}"),
    ];
    if alt != n {
        pats.push(format!("chapter-{alt}"));
        pats.push(format!("chapter_{alt}"));
        pats.push(format!("chapter/{alt}"));
        pats.push(format!("chap-{alt}"));
    }
    for p in &pats {
        if last == p
            || last.ends_with(&format!("-{p}"))
            || last.ends_with(&format!("_{p}"))
            || trimmed.ends_with(&format!("/{p}"))
        {
            return true;
        }
    }
    false
}

/// Higher is better: canonical chapter URLs beat internal numeric-id URLs,
/// clean labels beat noisy ones.
fn chapter_score(c: &Chapter) -> i32 {
    let mut score = 0i32;
    if url_matches_chapter_number(&c.url, c.chapter_number) {
        score += 50;
    }
    let lname = c.name.to_ascii_lowercase();
    if lname.contains("chapter") || lname.contains("chap") || lname.starts_with("ch.") {
        score += 8;
    }
    if c.name.starts_with('#') {
        score -= 5;
    }
    if c.name.chars().count() > 48 {
        score -= 4;
    }
    score - (c.name.chars().count() as i32) / 24
}

fn chapter_number_for(name: &str, url: &str, override_num: Option<f32>) -> f32 {
    if let Some(n) = override_num {
        if n.is_finite() {
            return n;
        }
    }
    let mut n = chapter_number(name);
    if n <= 0.0 {
        n = chapter_number_from_url(url);
    }
    if !n.is_finite() {
        n = 0.0;
    }
    n
}

fn make_chapter(url: String, name: &str, override_num: Option<f32>, order: usize) -> Chapter {
    let raw_name = clean_chapter_name(name);
    let mut num = chapter_number_for(&raw_name, &url, override_num);
    let no_digits = !raw_name.chars().any(|c| c.is_ascii_digit());
    let generic = raw_name.is_empty() || no_digits || is_generic_chapter_label(&raw_name);
    let final_name = if generic {
        if num > 0.0 {
            format!("Chapter {}", format_num(num))
        } else if raw_name.is_empty() {
            if override_num.is_some() {
                format!("Chapter {}", format_num(num))
            } else {
                "Chapter".to_string()
            }
        } else {
            raw_name.clone()
        }
    } else {
        raw_name.clone()
    };
    if num <= 0.0 && override_num.is_none() {
        num = chapter_number(&final_name);
        if num <= 0.0 {
            num = 0.0;
        }
    }
    Chapter {
        id: hash_id(&url),
        name: final_name,
        chapter_number: num,
        page_count: 0,
        scanlator: None,
        source_order: order as i32,
        is_read: false,
        url,
    }
}

fn number_key(num: f32) -> i64 {
    (num * 1000.0).round() as i64
}

/// Deduplicate by canonical chapter URL AND by chapter number, and normalise
/// names/numbers. When a generic "Read First"/"Read Last" link and a real
/// "Chapter N" link point at the same URL, the real label wins; when a site
/// lists the same chapter twice (canonical slug + internal numeric id, desktop
/// + mobile lists), the canonical URL wins.
fn build_chapters(raws: Vec<(String, String, Option<f32>)>) -> Vec<Chapter> {
    let mut out: Vec<Chapter> = Vec::new();
    let mut pos: HashMap<String, usize> = HashMap::new();
    let mut by_num: HashMap<i64, usize> = HashMap::new();
    for (url, name, override_num) in raws {
        if url.is_empty() {
            continue;
        }
        let key = dedupe_key(&url);
        if let Some(&i) = pos.get(&key) {
            let existing = &mut out[i];
            let cleaned_new = clean_chapter_name(&name);
            let existing_generic = is_generic_chapter_label(&existing.name)
                || !existing.name.chars().any(|c| c.is_ascii_digit());
            let new_generic = is_generic_chapter_label(&cleaned_new)
                || (!cleaned_new.is_empty() && !cleaned_new.chars().any(|c| c.is_ascii_digit()));
            if existing_generic && !new_generic && !cleaned_new.is_empty() && override_num.is_none() {
                let replacement = make_chapter(url.clone(), &name, None, existing.source_order as usize);
                existing.name = replacement.name;
                existing.chapter_number = replacement.chapter_number;
            } else if override_num.is_some() && existing.chapter_number <= 0.0 {
                let replacement =
                    make_chapter(url.clone(), &name, override_num, existing.source_order as usize);
                existing.name = replacement.name;
                existing.chapter_number = replacement.chapter_number;
            }
            continue;
        }
        let ch = make_chapter(url, &name, override_num, out.len());
        if ch.chapter_number > 0.0 && ch.chapter_number.is_finite() {
            let nk = number_key(ch.chapter_number);
            if let Some(&i) = by_num.get(&nk) {
                if chapter_score(&ch) > chapter_score(&out[i]) {
                    let old = std::mem::replace(&mut out[i], ch);
                    pos.remove(&dedupe_key(&old.url));
                    pos.insert(key, i);
                }
                continue;
            }
            by_num.insert(nk, out.len());
        }
        pos.insert(key, out.len());
        out.push(ch);
    }
    for (i, c) in out.iter_mut().enumerate() {
        c.source_order = i as i32;
    }
    out
}

// ------------------------------------------------------------------- pages

fn is_reader_image_noise(url: &str, alt: &str) -> bool {
    if is_noise_image(url) {
        return true;
    }
    if url.starts_with("data:") || url.starts_with("blob:") || url.starts_with("about:") {
        return true;
    }
    let a = alt.to_ascii_lowercase();
    a == "advertisement"
        || a == "ad"
        || a == "ads"
        || a == "sponsor"
        || a == "banner"
        || a == "logo"
        || a == "avatar"
        || a == "web counter"
}

/// Is this image URL plausibly an image (or at least not an obvious tracker)?
fn is_plausible_image_url(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    let path = u.split(['?', '#']).next().unwrap_or(&u);
    if path.ends_with(".js") || path.ends_with(".css") || path.ends_with(".html") || path.ends_with(".php") {
        return false;
    }
    if u.contains("mc.yandex.ru") || u.contains("googletagmanager") || u.contains("google-analytics") {
        return false;
    }
    true
}

/// Images belonging to the reader, absolute and deduplicated, with sane fallbacks.
fn reader_images(page_url: &str, body: &str) -> Vec<String> {
    let doc = Document::parse(body);
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let push_img = |out: &mut Vec<String>, seen: &mut HashSet<String>, id: usize| {
        let el = &doc.nodes[id];
        if el.tag != "img" {
            return;
        }
        if let Some(w) = el.attr("width") {
            if w.trim() == "1" || w.trim() == "0" {
                return;
            }
        }
        if let Some(h) = el.attr("height") {
            if h.trim() == "1" || h.trim() == "0" {
                return;
            }
        }
        let Some(raw) = doc.image_url(id) else { return };
        let abs = resolve_url(page_url, &raw);
        if abs.is_empty() {
            return;
        }
        let alt = el.attr("alt").unwrap_or("");
        if is_reader_image_noise(&abs, alt) || !is_plausible_image_url(&abs) {
            return;
        }
        let key = abs.trim_end_matches('/').to_string();
        if seen.insert(key) {
            out.push(abs);
        }
    };

    // Helper: class token / id check, exact tokens only.
    let node_has_token = |id: usize, token: &str| -> bool {
        let el = &doc.nodes[id];
        el.has_class(token) || el.id().eq_ignore_ascii_case(token)
    };
    let tag_is_container = |id: usize| -> bool {
        matches!(doc.nodes[id].tag.as_str(), "div" | "section" | "article" | "main" | "figure" | "p")
    };

    // 1. Explicit reader containers, most specific family first. Using the
    //    innermost/specific container avoids `reading-content-wrap` wrappers
    //    that also contain recommendation thumbnails and adverts.
    const STRONG_TOKEN_GROUPS: [&[&str]; 4] = [
        &["reading-content", "container-chapter-reader"],
        &[
            "chapter-content",
            "chapter-content-inner",
            "chapter__content",
            "chapter-images",
            "chapter-reader",
            "chapter-reader-container",
            "reader-area",
            "manga-reader",
            "reader-content",
            "chapter-container",
            "reading-content-inner",
        ],
        &["vungdoc", "chapter-img", "chapter-image", "manga-image", "page-content"],
        &["page-break", "pagebreak"],
    ];
    for group in STRONG_TOKEN_GROUPS {
        let mut candidate_nodes: Vec<usize> = Vec::new();
        for &tok in group {
            for id in 0..doc.nodes.len() {
                if tag_is_container(id) && node_has_token(id, tok) {
                    candidate_nodes.push(id);
                }
            }
        }
        if candidate_nodes.is_empty() {
            continue;
        }
        let mut collected: Vec<String> = Vec::new();
        let mut local_seen: HashSet<String> = HashSet::new();
        for id in candidate_nodes {
            let before = out.len();
            for img_id in doc.descendants(id) {
                if doc.nodes[img_id].tag == "img" {
                    push_img(&mut out, &mut seen, img_id);
                }
            }
            for item in &out[before..] {
                if local_seen.insert(item.clone()) {
                    collected.push(item.clone());
                }
            }
        }
        if !collected.is_empty() {
            return collected;
        }
        // Keep `seen`/`out` clean for the next family if this group was all noise.
        out.clear();
        seen.clear();
    }

    // 2. Weak generic containers, only when a strong family was absent.
    const WEAK_TOKENS: [&str; 5] = ["viewer", "chapter-viewer", "reader", "page-list", "pages"];
    for tok in WEAK_TOKENS {
        let mut ids: Vec<usize> = Vec::new();
        for id in 0..doc.nodes.len() {
            if tag_is_container(id) && node_has_token(id, tok) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            continue;
        }
        // Prefer the container with the most images (nested wrappers usually
        // hold extra junk; the direct viewer holds the pages).
        let mut best: Option<(usize, Vec<String>)> = None;
        for id in ids {
            let mut tmp_out: Vec<String> = Vec::new();
            let mut tmp_seen: HashSet<String> = HashSet::new();
            // Reuse push_img by temporarily swapping buffers.
            std::mem::swap(&mut out, &mut tmp_out);
            std::mem::swap(&mut seen, &mut tmp_seen);
            for img_id in doc.descendants(id) {
                if doc.nodes[img_id].tag == "img" {
                    push_img(&mut out, &mut seen, img_id);
                }
            }
            let got = std::mem::take(&mut out);
            std::mem::swap(&mut out, &mut tmp_out);
            std::mem::swap(&mut seen, &mut tmp_seen);
            if got.is_empty() {
                continue;
            }
            // Reject generic containers that are clearly page chrome: many
            // images with unrelated alt/no page URLs is still allowed only if
            // they look like content and are not all tiny.
            let better = match &best {
                None => true,
                Some((n, _)) => got.len() > *n,
            };
            if better {
                best = Some((got.len(), got));
            }
        }
        if let Some((_, got)) = best {
            return got;
        }
    }

    // 3. Page-numbered alts/titles (`alt="… Chapter 12 page 3 …"`). This is how
    //    the Next.js Nato sites (MangaGoku) mark their reader images.
    out.clear();
    seen.clear();
    for id in doc.nodes_by_tag("img") {
        let el = &doc.nodes[id];
        let marker = format!(
            "{} {}",
            el.attr("alt").unwrap_or(""),
            el.attr("title").unwrap_or("")
        )
        .to_ascii_lowercase();
        let looks_like_page = marker.contains("page ")
            || marker.contains("page-")
            || marker.contains("page_")
            || marker.contains("page.")
            || marker.contains("page/")
            || marker.contains(" pg ")
            || (marker.contains("chapter") && marker.contains("page"));
        if !looks_like_page {
            continue;
        }
        if marker.contains("homepage") || marker.contains("this page") {
            continue;
        }
        push_img(&mut out, &mut seen, id);
    }
    if !out.is_empty() {
        return out;
    }

    // 4. Last resort: every plausible image, minus chrome and adverts.
    out.clear();
    seen.clear();
    for id in doc.nodes_by_tag("img") {
        push_img(&mut out, &mut seen, id);
    }
    out
}

// ----------------------------------------------------------- gallery readers

#[derive(Clone, Copy, PartialEq, Eq)]
enum GalleryKind {
    HentaiFox,
    IMHentai,
    AsmHentai,
    Other,
}

fn gallery_kind(url: &str) -> Option<GalleryKind> {
    let host = origin_of(url).to_ascii_lowercase();
    let path = path_of(url).to_ascii_lowercase();
    if host.contains("hentaifox.com") {
        if path.starts_with("/gallery/") || path.starts_with("/g/") {
            return Some(GalleryKind::HentaiFox);
        }
    }
    if host.contains("imhentai.") {
        if path.starts_with("/gallery/") || path.starts_with("/view/") {
            return Some(GalleryKind::IMHentai);
        }
    }
    if host.contains("asmhentai.com") {
        if path.starts_with("/g/") || path.starts_with("/gallery/") {
            return Some(GalleryKind::AsmHentai);
        }
    }
    if host.contains("3hentai.") && path.starts_with("/gallery/") {
        return Some(GalleryKind::Other);
    }
    None
}

fn is_gallery_url(url: &str) -> bool {
    gallery_kind(url).is_some()
}

/// Extract the `g_th` page metadata JSON embedded in HentaiFox/IMHentai reader
/// pages: `var g_th = $.parseJSON('{"1":"w,1280,1838",...,"680":"p,800,1139"}');`
/// Returns page number -> extension for every page.
fn parse_g_th(html_text: &str) -> Vec<(usize, String)> {
    let lower = html_text.to_ascii_lowercase();
    let Some(pos) = lower.find("g_th") else {
        return Vec::new();
    };
    let rest = &html_text[pos..];
    let Some(open) = rest.find('{') else {
        return Vec::new();
    };
    // Find the matching closing brace, respecting JSON strings.
    let bytes = rest.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escape = false;
    let mut close: Option<usize> = None;
    for (i, &b) in bytes.iter().enumerate().skip(open) {
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close else {
        return Vec::new();
    };
    let json = &rest[open..=close];
    let Ok(map) = serde_json::from_str::<HashMap<String, String>>(json) else {
        return Vec::new();
    };
    let mut pages: Vec<(usize, String)> = Vec::new();
    for (k, v) in map {
        let Ok(page) = k.parse::<usize>() else { continue };
        let code = v.chars().next().unwrap_or('j').to_ascii_lowercase();
        let ext = match code {
            'w' => "webp",
            'p' => "png",
            'b' => "bmp",
            'g' => "gif",
            'j' => "jpg",
            _ => "jpg",
        };
        pages.push((page, ext.to_string()));
    }
    pages.sort_by_key(|(p, _)| *p);
    pages
}

fn hidden_input_value(doc: &Document, id_or_name: &str) -> String {
    for id in doc.nodes_by_tag("input") {
        let el = &doc.nodes[id];
        if el.attr("id") == Some(id_or_name) || el.attr("name") == Some(id_or_name) {
            return el.attr("value").unwrap_or("").trim().to_string();
        }
    }
    String::new()
}

/// HentaiFox/IMHentai gallery overviews only show the first 10 thumbnails;
/// the real reader is paginated and page 1 embeds a `g_th` map giving the
/// extension of every full-resolution page. Synthesize the complete list from
/// that map (e.g. 680 pages for a magazine issue).
async fn gallery_reader_pages(
    http: &NativeHttp,
    target: &str,
    body: &str,
) -> Option<Vec<String>> {
    let kind = gallery_kind(target)?;
    if kind == GalleryKind::AsmHentai || kind == GalleryKind::Other {
        return None;
    }
    let origin = origin_of(target);
    let path = path_of(target);
    let id: String = {
        let cleaned = path.trim_end_matches('/');
        let seg = cleaned.rsplit('/').next().unwrap_or("");
        seg.chars().take_while(|c| c.is_ascii_digit()).collect()
    };
    let reader_url = if path.to_ascii_lowercase().starts_with("/gallery/") {
        if id.is_empty() {
            return None;
        }
        match kind {
            GalleryKind::HentaiFox => format!("{origin}/g/{id}/1/"),
            GalleryKind::IMHentai => format!("{origin}/view/{id}/1/"),
            _ => return None,
        }
    } else {
        // Already a reader page (`/g/<id>/<page>/` or `/view/<id>/<page>/`).
        target.to_string()
    };
    let reader = if reader_url == target {
        body.to_string()
    } else {
        match http.get(&reader_url, Some(&origin)).await {
            Ok(b) => b,
            Err(_) => return None,
        }
    };
    let doc = Document::parse(&reader);
    // Full-size URL pattern for page 1, from the reader's own image element.
    let mut full_first = String::new();
    for id in doc.nodes_by_tag("img") {
        let el = &doc.nodes[id];
        let is_main = el.attr("id") == Some("gimg")
            || el.attr("id") == Some("fimg")
            || el.has_class("image_1")
            || el.attr("alt").map(|a| a.to_ascii_lowercase().ends_with("full")).unwrap_or(false);
        if !is_main {
            continue;
        }
        if let Some(raw) = doc.image_url(id) {
            let abs = resolve_url(&reader_url, &raw);
            // Must be a real page image, not a lazy placeholder.
            if abs.starts_with("http") && !is_noise_image(&abs) {
                full_first = abs;
                break;
            }
        }
    }
    if full_first.is_empty() {
        return None;
    }
    let clean = full_first
        .split(['?', '#'])
        .next()
        .unwrap_or(&full_first)
        .to_string();
    let slash = clean.rfind('/')?;
    let prefix = &clean[..=slash];
    let base = &clean[slash + 1..];
    let dot = base.rfind('.')?;
    let default_ext = &base[dot + 1..];
    let page_map = parse_g_th(&reader);
    let mut pages: Vec<String> = Vec::new();
    if !page_map.is_empty() {
        for (page, ext) in page_map {
            if page == 0 || page > 100_000 {
                continue;
            }
            pages.push(format!("{prefix}{page}.{ext}"));
        }
    } else {
        let count_str = {
            let v = hidden_input_value(&doc, "pages");
            if v.is_empty() {
                hidden_input_value(&doc, "load_pages")
            } else {
                v
            }
        };
        let count: usize = count_str.parse().unwrap_or(0);
        if count == 0 || count > 100_000 {
            return None;
        }
        let ext = if default_ext.is_empty() { "jpg" } else { default_ext };
        for page in 1..=count {
            pages.push(format!("{prefix}{page}.{ext}"));
        }
    }
    if pages.is_empty() {
        None
    } else {
        Some(pages)
    }
}

/// AsmHentai's `/g/<id>/` page is an overview with thumbnail links; the full
/// pages are numbered `1.jpg … N.jpg` under the same CDN folder. The page count
/// is shown as `Pages: 1193` and the first thumbnail reveals the folder path.
fn asmhentai_pages(target: &str, doc: &Document) -> Option<Vec<String>> {
    let lower = target.to_ascii_lowercase();
    if !lower.contains("asmhentai.com") {
        return None;
    }
    let path = path_of(target).to_ascii_lowercase();
    let is_gallery = path.starts_with("/g/") || path.starts_with("/gallery/");
    if !is_gallery {
        return None;
    }
    let text = doc.text();
    let lower_text = text.to_ascii_lowercase();
    let pos = lower_text.find("pages:")?;
    let rest = text[pos + "pages:".len()..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let count: usize = digits.parse().ok()?;
    if count == 0 || count > 100_000 {
        return None;
    }
    let mut prefix: Option<String> = None;
    let mut ext = ".jpg".to_string();
    for id in 0..doc.nodes.len() {
        if !doc.nodes[id].has_class("preview_thumb") {
            continue;
        }
        if let Some((_, raw)) = doc.descendant_images(id).into_iter().next() {
            if let Some(idx) = raw.rfind("/1t.") {
                let abs = resolve_url(target, &raw);
                if let Some(aidx) = abs.rfind("/1t.") {
                    prefix = Some(abs[..aidx + 1].to_string());
                    ext = abs[aidx + 3..].to_string();
                } else {
                    prefix = Some(raw[..idx + 1].to_string());
                    ext = raw[idx + 3..].to_string();
                }
                break;
            }
        }
    }
    let prefix = prefix?;
    Some((1..=count).map(|i| format!("{prefix}{i}{ext}")).collect())
}

// ------------------------------------------------------------------- Madara

pub async fn madara_listing(
    http: &NativeHttp,
    src: &SourceDef,
    cfg: &MadaraCfg,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<Vec<Manga>, String> {
    let path = match mode {
        Mode::Popular => template(cfg.popular, page, query),
        Mode::Latest => template(cfg.latest, page, query),
        Mode::Search => template(cfg.search, page, query),
    };
    let url = abs(src.base, &path);
    let body = http
        .get(&url, Some(src.base))
        .await
        .map_err(|e| format!("{}: {e}", src.name))?;
    Ok(to_manga(src, parse_items(&body, src.base)))
}

pub async fn madara_details(
    http: &NativeHttp,
    src: &SourceDef,
    url: &str,
) -> Result<Manga, String> {
    let target = detail_url(src, url);
    let body = http.get(&target, Some(src.base)).await?;
    Ok(manga_from_detail(src, url, &body))
}

/// POST an empty form like Madara's own jQuery chapter loader. We talk to
/// `http.client` directly because `NativeHttp` only exposes GET helpers; the
/// headers below are exactly what the site's `wp_manga_load_chapters()` sends.
async fn post_xhr_empty(http: &NativeHttp, url: &str, referer: &str) -> Result<String, String> {
    let mut req = http
        .client
        .post(url)
        .header(reqwest::header::ACCEPT, "text/html, */*; q=0.01")
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .header(reqwest::header::REFERER, referer)
        .header("X-Requested-With", "XMLHttpRequest")
        .header("Origin", origin_of(referer))
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded; charset=UTF-8",
        )
        .body(String::new());
    if let Some(cookie) = crate::challenge::cookie_header(url) {
        req = req.header(reqwest::header::COOKIE, cookie);
    }
    let referer_owned = referer.to_string();
    let url_owned = url.to_string();
    let via_reqwest = async {
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("http {status} for {url_owned}"));
        }
        Ok::<Vec<u8>, String>(bytes.to_vec())
    }
    .await;
    if let Ok(bytes) = &via_reqwest {
        if !bytes.is_empty() && !crate::challenge::looks_like_challenge(bytes) {
            return Ok(String::from_utf8_lossy(bytes).to_string());
        }
    }
    // Some Cloudflare/WordPress setups reject reqwest's POST fingerprint but
    // accept the Windows Schannel curl (same fallback NativeHttp uses for GET).
    let proxy = http.proxy.trim().to_string();
    let curl = tokio::task::spawn_blocking(move || curl_post_xhr(&url_owned, &referer_owned, &proxy))
        .await
        .map_err(|e| format!("curl task: {e}"))?;
    match curl {
        Ok(bytes) if !bytes.is_empty() && !crate::challenge::looks_like_challenge(&bytes) => {
            Ok(String::from_utf8_lossy(&bytes).to_string())
        }
        Ok(_) => match via_reqwest {
            Ok(bytes) if !bytes.is_empty() => Ok(String::from_utf8_lossy(&bytes).to_string()),
            Ok(_) => Err(format!("empty response for {url}")),
            Err(e) => Err(e),
        },
        Err(e) => match via_reqwest {
            Ok(bytes) if !bytes.is_empty() => Ok(String::from_utf8_lossy(&bytes).to_string()),
            _ => Err(e),
        },
    }
}

fn curl_post_xhr(url: &str, referer: &str, proxy: &str) -> Result<Vec<u8>, String> {
    let curl_bin = if std::path::Path::new("C:\\Windows\\System32\\curl.exe").exists() {
        "C:\\Windows\\System32\\curl.exe"
    } else {
        "curl"
    };
    let mut cmd = std::process::Command::new(curl_bin);
    cmd.args([
        "-g",
        "-sS",
        "-L",
        "--compressed",
        "--max-time",
        "45",
        "-A",
        super::USER_AGENT,
        "-e",
        referer,
        "-H",
        "Accept: text/html, */*; q=0.01",
        "-H",
        "X-Requested-With: XMLHttpRequest",
        "-H",
        "Content-Type: application/x-www-form-urlencoded; charset=UTF-8",
        "-H",
        &format!("Origin: {}", origin_of(referer)),
        "-X",
        "POST",
        "--data-binary",
        "",
    ]);
    if !proxy.is_empty() {
        cmd.args(["--proxy", proxy]);
    }
    cmd.arg(url);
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
}

fn max_data_page(fragment: &str) -> usize {
    let lower = fragment.to_ascii_lowercase();
    let mut max = 1usize;
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("data-page=\"") {
        let start = from + rel + "data-page=\"".len();
        let rest = &fragment[start..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<usize>() {
            if n > max && n <= 5000 {
                max = n;
            }
        }
        from = start;
    }
    max
}

/// Madara's newer lazy chapter list: POST `{series_url}ajax/chapters/?t=N`
/// with `X-Requested-With: XMLHttpRequest` returns an HTML fragment of 24
/// chapters plus pagination. Used when the detail page only holds the
/// "Read First"/"Read Last" links (MangaGG, ManhuaNext, …).
async fn madara_ajax_chapters(
    http: &NativeHttp,
    src: &SourceDef,
    target: &str,
    slug: &str,
) -> Vec<(String, String)> {
    let clean = target.split(['?', '#']).next().unwrap_or(target);
    let base = format!("{}/", clean.trim_end_matches('/'));
    let mut all: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut page = 1usize;
    let mut max_page = 1usize;
    while page <= max_page && page <= 400 {
        let url = format!("{base}ajax/chapters/?t={page}");
        let Ok(fragment) = post_xhr_empty(http, &url, &base).await else {
            break;
        };
        if fragment.trim().is_empty() {
            break;
        }
        let doc = Document::parse(&fragment);
        let links = html_chapter_links(&doc, &base, slug, true);
        let mut added = 0usize;
        for (u, n) in links {
            let key = dedupe_key(&u);
            if seen.insert(key) {
                all.push((u, n));
                added += 1;
            }
        }
        let detected = max_data_page(&fragment);
        if detected > max_page {
            max_page = detected;
        }
        if added == 0 {
            break;
        }
        page += 1;
        let _ = src;
    }
    all
}

pub async fn madara_chapters(
    http: &NativeHttp,
    src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let target = detail_url(src, url);
    let body = http.get(&target, Some(src.base)).await?;
    let slug = slug_of(&target);
    let doc = Document::parse(&body);
    let mut raw: Vec<(String, String, Option<f32>)> = Vec::new();
    let embedded = html_chapter_links(&doc, &target, &slug, false);
    let has_ajax_holder = body.contains("manga-chapters-holder") || body.contains("ajax/chapters");
    let mut embedded_real = 0usize;
    for (u, n) in embedded {
        if !is_generic_chapter_label(&n) {
            embedded_real += 1;
        }
        raw.push((u, n, None));
    }
    // Always consult the AJAX endpoint when the page advertised it; also do so
    // when the embedded list only offered "Read First"/"Read Last" links.
    if has_ajax_holder || embedded_real <= 1 {
        let ajax = madara_ajax_chapters(http, src, &target, &slug).await;
        for (u, n) in ajax {
            raw.push((u, n, None));
        }
    }
    // Drop unrelated-series chapters that might have slipped through a slug
    // that was too generic, then build/dedupe/sort the final list.
    let mut chapters = build_chapters(raw);
    if chapters.is_empty() && !has_ajax_holder {
        // Some Madara sites only expose chapters through the AJAX endpoint
        // even without the holder in the HTML.
        let ajax = madara_ajax_chapters(http, src, &target, &slug).await;
        if !ajax.is_empty() {
            chapters = build_chapters(ajax.into_iter().map(|(u, n)| (u, n, None)).collect());
        }
    }
    Ok(chapters)
}

pub async fn madara_pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let target = url.strip_prefix("web:").unwrap_or(url);
    let body = http.get(target, None).await?;
    Ok(reader_images(target, &body))
}

// -------------------------------------------------------------------- Stream

pub async fn stream_listing(
    http: &NativeHttp,
    src: &SourceDef,
    cfg: &StreamCfg,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<Vec<Manga>, String> {
    let path = match mode {
        Mode::Popular => template(cfg.popular, page, query),
        Mode::Latest => template(cfg.latest, page, query),
        Mode::Search => template(cfg.search, page, query),
    };
    let url = abs(src.base, &path);
    let body = http
        .get(&url, Some(src.base))
        .await
        .map_err(|e| format!("{}: {e}", src.name))?;
    let mut items = parse_items(&body, src.base);
    if items.is_empty() {
        items = stream_fallback_items(&body, src.base);
    }
    if mode == Mode::Search && items.is_empty() {
        // Bot-protected search pages: filter the popular listing instead.
        for p in 1..=3u32 {
            let url = abs(src.base, &template(cfg.popular, p, ""));
            let Ok(body) = http.get(&url, Some(src.base)).await else {
                break;
            };
            let mut found = parse_items(&body, src.base);
            if found.is_empty() {
                found = stream_fallback_items(&body, src.base);
            }
            items.extend(filter_items(found, query));
            if items.len() >= 40 {
                break;
            }
        }
    }
    let _ = cfg.item_hint;
    Ok(to_manga(src, items))
}

/// Fallback for Stream sites whose cards use a URL shape not covered by
/// `series_href`: any image-wrapping anchor that is not a chapter link.
fn stream_fallback_items(body: &str, base_url: &str) -> Vec<(String, String, String)> {
    let doc = Document::parse(body);
    let mut out: Vec<(String, String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for ai in doc.nodes_by_tag("a") {
        let a = &doc.nodes[ai];
        let Some(href_raw) = a.attr("href") else { continue };
        let href_raw = href_raw.trim();
        if href_raw.is_empty() || href_raw.starts_with('#') || chapter_href(href_raw) {
            continue;
        }
        let abs = resolve_url(base_url, href_raw);
        if abs.is_empty() {
            continue;
        }
        let imgs = collect_images(&doc, ai, base_url, false);
        let Some(first) = imgs.first() else { continue };
        let mut title = clean_text(a.attr("title").unwrap_or(""));
        if title.is_empty() {
            for id in doc.descendants(ai) {
                let el = &doc.nodes[id];
                if el.tag == "img" {
                    for attr in ["alt", "title"] {
                        let t = clean_text(el.attr(attr).unwrap_or(""));
                        if t.chars().count() >= 2 && !is_generic_title(&t) {
                            title = t;
                            break;
                        }
                    }
                }
                if !title.is_empty() {
                    break;
                }
            }
        }
        if title.is_empty() {
            title = clean_text(&a.text());
        }
        if title.chars().count() < 2 || is_generic_title(&title) {
            continue;
        }
        let key = dedupe_key(&abs);
        if !seen.insert(key) {
            continue;
        }
        out.push((href_raw.to_string(), title, first.url.clone()));
    }
    out
}

pub async fn stream_details(
    http: &NativeHttp,
    src: &SourceDef,
    url: &str,
) -> Result<Manga, String> {
    let target = detail_url(src, url);
    let body = http.get(&target, Some(src.base)).await?;
    Ok(manga_from_detail(src, url, &body))
}

pub async fn stream_chapters(
    http: &NativeHttp,
    src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let target = detail_url(src, url);
    let body = http.get(&target, Some(src.base)).await?;
    let slug = slug_of(&target);
    let doc = Document::parse(&body);

    // Gallery engines have no chapter links: the overview page is the single
    // implicit "chapter" and stream_pages resolves its full-size reader pages.
    if is_gallery_url(&target) {
        return Ok(vec![Chapter {
            id: hash_id(&target),
            name: "Full gallery".to_string(),
            chapter_number: 1.0,
            page_count: 0,
            scanlator: None,
            source_order: 0,
            is_read: false,
            url: target,
        }]);
    }

    let links = html_chapter_links(&doc, &target, &slug, false);
    let raw: Vec<(String, String, Option<f32>)> = links.into_iter().map(|(u, n)| (u, n, None)).collect();
    let chapters = build_chapters(raw);
    if !chapters.is_empty() {
        return Ok(chapters);
    }
    // Unknown single-page entry: keep the old graceful fallback only when the
    // page really looks like a gallery/oneshot (never for a plain detail page
    // that merely failed to expose chapters, which caused false-positive tests).
    if body.contains("display_gallery")
        || body.contains("preview_thumb")
        || body.contains("gallery_first")
        || body.contains("gallery_place")
        || body.contains("append_thumbs")
    {
        return Ok(vec![Chapter {
            id: hash_id(&target),
            name: "Full gallery".to_string(),
            chapter_number: 1.0,
            page_count: 0,
            scanlator: None,
            source_order: 0,
            is_read: false,
            url: target,
        }]);
    }
    Ok(Vec::new())
}

pub async fn stream_pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let target = url.strip_prefix("web:").unwrap_or(url);
    let body = http.get(target, None).await?;
    let doc = Document::parse(&body);
    if let Some(pages) = asmhentai_pages(target, &doc) {
        return Ok(pages);
    }
    if let Some(pages) = gallery_reader_pages(http, target, &body).await {
        return Ok(pages);
    }
    Ok(reader_images(target, &body))
}

// ---------------------------------------------------------------------- Nato

fn normalize_nato_chapter(entry: &serde_json::Value) -> Option<(String, String, Option<f32>)> {
    let slug = entry
        .get("chapter_slug")
        .or_else(|| entry.get("slug"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    if slug.is_empty() {
        return None;
    }
    let num = entry
        .get("chapter_num")
        .or_else(|| entry.get("chapter_number"))
        .or_else(|| entry.get("number"))
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        })
        .map(|n| n as f32);
    let name = entry
        .get("chapter_name")
        .or_else(|| entry.get("name"))
        .or_else(|| entry.get("title"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Some((slug.to_string(), name, num))
}

fn nato_chapter_parts(json: &serde_json::Value) -> (Vec<serde_json::Value>, bool, usize) {
    let data = json.get("data").unwrap_or(json);
    let list = data
        .get("chapters")
        .or_else(|| data.get("chapter_list"))
        .or_else(|| json.get("chapters"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let pag = data
        .get("pagination")
        .or_else(|| data.get("meta"))
        .or_else(|| json.get("pagination"));
    let has_more = pag
        .and_then(|p| p.get("has_more").or_else(|| p.get("hasMore")))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let total = pag
        .and_then(|p| p.get("total").or_else(|| p.get("total_items")))
        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(0) as usize;
    (list, has_more, total)
}

/// Some Nato-family front-ends put a Cloudflare challenge on their `/manga/`
/// pages while serving the same database (identical slugs and chapter lists)
/// unchallenged on a sibling domain. When a reader/detail fetch is challenged
/// or fails, transparently retry on that sibling: MangaKakalot → MangaGoku and
/// Natomanga → Mangabat. Images stay on the same shared 2xstorage/waitst CDNs.
fn nato_reader_alias(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let (host, tail) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    let h = host.to_ascii_lowercase();
    let alt = if h.contains("mangakakalot") {
        "www.mangagoku.com"
    } else if h.contains("natomanga") {
        "www.mangabats.com"
    } else {
        return None;
    };
    if tail.is_empty() {
        Some(format!("https://{alt}"))
    } else {
        Some(format!("https://{alt}/{tail}"))
    }
}

async fn fetch_nato_page(
    http: &NativeHttp,
    url: &str,
    referer: Option<&str>,
) -> Result<String, String> {
    let first = http.get(url, referer).await;
    match &first {
        Ok(body) if !crate::challenge::looks_like_challenge(body.as_bytes()) => return first,
        _ => {}
    }
    if let Some(alt) = nato_reader_alias(url) {
        if let Ok(body) = http.get(&alt, referer).await {
            if !crate::challenge::looks_like_challenge(body.as_bytes()) {
                return Ok(body);
            }
        }
    }
    first
}

pub async fn nato_listing(
    http: &NativeHttp,
    src: &SourceDef,
    cfg: &NatoCfg,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<Vec<Manga>, String> {
    let path = match mode {
        Mode::Popular => template(cfg.popular, page, query),
        Mode::Latest => template(cfg.latest, page, query),
        Mode::Search => template(cfg.search, page, query),
    };
    let url = abs(src.base, &path);
    match http.get(&url, Some(src.base)).await {
        Ok(body) => {
            let items = parse_items(&body, src.base);
            if mode == Mode::Search && items.is_empty() {
                return Ok(to_manga(src, nato_search_fallback(http, src, cfg, query).await?));
            }
            Ok(to_manga(src, items))
        }
        Err(e) => {
            if mode != Mode::Search {
                return Err(format!("{}: {e}", src.name));
            }
            let items = nato_search_fallback(http, src, cfg, query).await?;
            if items.is_empty() {
                return Err(format!("{}: {e}", src.name));
            }
            Ok(to_manga(src, items))
        }
    }
}

async fn nato_search_fallback(
    http: &NativeHttp,
    src: &SourceDef,
    cfg: &NatoCfg,
    query: &str,
) -> Result<Vec<(String, String, String)>, String> {
    let mut found = Vec::new();
    for page in 1..=3u32 {
        let url = abs(src.base, &template(cfg.popular, page, ""));
        let Ok(body) = http.get(&url, Some(src.base)).await else {
            break;
        };
        found.extend(filter_items(parse_items(&body, src.base), query));
        if found.len() >= 40 {
            break;
        }
    }
    Ok(found)
}

pub async fn nato_details(
    http: &NativeHttp,
    src: &SourceDef,
    url: &str,
) -> Result<Manga, String> {
    let target = detail_url(src, url);
    let body = fetch_nato_page(http, &target, Some(src.base)).await?;
    Ok(manga_from_detail(src, url, &body))
}

pub async fn nato_chapters(
    http: &NativeHttp,
    src: &SourceDef,
    cfg: &NatoCfg,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let slug = slug_of(url);
    if slug.is_empty() {
        return Err("could not read the series slug".to_string());
    }
    let api = abs(src.base, &cfg.chapters_api.replace("{slug}", &slug));
    let mut raw: Vec<(String, String, Option<f32>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut offset = 0usize;
    let mut first_error: Option<String> = None;
    let mut any_ok = false;

    // The API defaults to 50 chapters per page. Ask for a large page first,
    // then follow `pagination.has_more` with offset so long series (3000+
    // chapters) are never truncated to the latest 50.
    for _round in 0..200 {
        let sep = if api.contains('?') { '&' } else { '?' };
        let page_url = format!("{api}{sep}limit=5000&offset={offset}");
        let json = match http.get_json(&page_url, Some(src.base)).await {
            Ok(j) => j,
            Err(e) => {
                if first_error.is_none() {
                    first_error = Some(e);
                }
                break;
            }
        };
        any_ok = true;
        let (list, has_more, total) = nato_chapter_parts(&json);
        let got = list.len();
        let before = raw.len();
        for entry in &list {
            let Some((chapter_slug, name, num)) = normalize_nato_chapter(entry) else {
                continue;
            };
            let href = abs(
                src.base,
                &cfg.chapter_url
                    .replace("{slug}", &slug)
                    .replace("{chapter}", &chapter_slug),
            );
            if href.is_empty() {
                continue;
            }
            let key = dedupe_key(&href);
            if seen.insert(key) {
                raw.push((href, name, num));
            }
        }
        if got == 0 || !has_more {
            break;
        }
        // An endpoint that ignores `offset` would otherwise loop forever.
        if raw.len() == before {
            break;
        }
        let next = offset + got;
        if total > 0 && next >= total {
            // Still fetch once more only if has_more says there is more; trust
            // `has_more` over a stale total but stop runaway loops.
        }
        if next <= offset {
            break;
        }
        offset = next;
    }

    let mut out = build_chapters(raw);
    if out.is_empty() {
        // The endpoint changed or the series is a one-shot: read the detail page.
        let target = detail_url(src, url);
        let body = match fetch_nato_page(http, &target, Some(src.base)).await {
            Ok(b) => b,
            Err(e) => {
                if let Some(api_err) = first_error {
                    if any_ok {
                        return Ok(out);
                    }
                    return Err(format!("{} chapters: {api_err} ({e})", src.name));
                }
                return Ok(out);
            }
        };
        let doc = Document::parse(&body);
        let detail_slug = slug_of(&target);
        let links = html_chapter_links(&doc, &target, &detail_slug, false);
        let raws: Vec<(String, String, Option<f32>)> =
            links.into_iter().map(|(u, n)| (u, n, None)).collect();
        out = build_chapters(raws);
    }
    Ok(out)
}

pub async fn nato_pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let target = url.strip_prefix("web:").unwrap_or(url);
    let body = fetch_nato_page(http, target, None).await?;
    Ok(reader_images(target, &body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_absolute_protocol_relative_and_relative_urls() {
        let base = "https://example.com/manga/series/chapter-1/";
        assert_eq!(resolve_url(base, "https://cdn.x/a.jpg"), "https://cdn.x/a.jpg");
        assert_eq!(resolve_url(base, "//cdn.x/a.jpg"), "https://cdn.x/a.jpg");
        assert_eq!(resolve_url(base, "/images/a.jpg"), "https://example.com/images/a.jpg");
        assert_eq!(resolve_url(base, "../a.jpg"), "https://example.com/manga/series/a.jpg");
        assert_eq!(resolve_url("https://example.com", "c/1.jpg"), "https://example.com/c/1.jpg");
        assert_eq!(resolve_url(base, "data:image/png;base64,AAAA"), "");
        assert_eq!(resolve_url("http://example.com", "//cdn.x/a.jpg"), "http://cdn.x/a.jpg");
    }

    #[test]
    fn finds_series_items() {
        let body = r#"<div class="row">
            <a href="/manga/one-piece/" title="One Piece"><img src="/c/1.jpg"></a>
            <a href="/manga/one-piece/chapter-1/">Chapter 1</a>
        </div>"#;
        let items = parse_items(body, "https://example.com");
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].1, "One Piece");
        assert_eq!(items[0].2, "https://example.com/c/1.jpg");
    }

    #[test]
    fn skips_category_chrome() {
        let body = r#"<nav>
            <a href="/manga/"><img src="/i/manga.png"></a>
            <a href="/comic/">Comic</a>
            <a href="/webtoon/">Webtoon</a>
            <a href="/comic/?m_orderby=latest" title="CHAPTER RELEASE">CHAPTER RELEASE</a>
            <a href="/tags/one-piece-chapters/">one piece chapters</a>
            <a href="/manga/one-piece/" title="One Piece"><img src="/c/1.jpg"></a>
        </nav>"#;
        let items = parse_items(body, "https://example.com");
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].1, "One Piece");
    }

    #[test]
    fn card_cover_outside_anchor_is_found() {
        // Carousel slide (Nato family): <img> is a sibling of the caption link.
        let body = r#"<div id="owl-demo" class="owl-carousel">
            <div class="item">
                <img src="https://img-r1.2xstorage.com/thumb/a-kind-intruder.webp" loading="lazy" alt="A Kind Intruder">
                <div class="slide-caption">
                    <h3><a href="https://www.manganato.gg/manga/a-kind-intruder" title="A Kind Intruder">A Kind Intruder</a></h3>
                    <a rel="nofollow" href="https://www.mangakakalot.gg/manga/a-kind-intruder/chapter-80">Chapter 80</a>
                </div>
            </div>
            <div class="item">
                <img src="https://img-r1.2xstorage.com/thumb/jeans-of-destiny.webp" alt="Jeans of Destiny">
                <div class="slide-caption"><h3><a href="https://www.manganato.gg/manga/jeans-of-destiny" title="Jeans of Destiny">Jeans of Destiny</a></h3></div>
            </div>
        </div>"#;
        let items = parse_items(body, "https://www.manganato.gg");
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!(items[0].2, "https://img-r1.2xstorage.com/thumb/a-kind-intruder.webp");
        assert_eq!(items[1].2, "https://img-r1.2xstorage.com/thumb/jeans-of-destiny.webp");
    }

    #[test]
    fn nextjs_card_cover_in_group_and_short_title_kept() {
        let body = r#"<div class="grid gap-3">
            <div class="group relative flex flex-col">
                <img src="https://img-r1.2xstorage.com/thumb/martial-peak.webp" alt="Martial Peak">
                <h3 class="line-clamp-2"><a href="/manga/martial-peak" title="Martial Peak" class="after:absolute">Martial Peak</a></h3>
            </div>
            <div class="group relative flex flex-col">
                <img data-src="https://cdn.example/cover.jpg" src="data:image/svg+xml,placeholder" alt="Mato Seihei no Slave Chapter 190">
                <div class="px-1"><a href="/manga/3420/pastel" class="mt-1.5">GUL</a></div>
            </div>
        </div>"#;
        let items = parse_items(body, "https://mangapill.com");
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!(items[0].1, "Martial Peak");
        assert_eq!(items[0].2, "https://img-r1.2xstorage.com/thumb/martial-peak.webp");
        assert_eq!(items[1].1, "GUL");
        assert_eq!(items[1].2, "https://cdn.example/cover.jpg");
    }

    #[test]
    fn gallery_image_and_title_anchors_merge_by_href() {
        let body = r#"
        <div class="thumb">
          <div class="inner_thumb"><a href="/gallery/180724/"><img class="lazy" src="data:image/svg+xml,xxx" data-src="https://i3.hentaifoxcd.com/005/4432171/thumb.jpg" alt=""></a></div>
          <div class="caption"><h2 class="g_title"><a href="/gallery/180724/">COMIC BAVEL 2027-02</a></h2></div>
        </div>
        <div class="preview_item">
          <div class="image"><a href="/g/710019/"><img class="lazy" src="data:image/png;base64,AAA" data-src="//images.asmhentai.com/019/710019/thumb.jpg" alt="Beautiful Days 1-104"></a></div>
          <div class="cpt"><a href="/g/710019/">[June] Beautiful Days 1-104 [Chinese]</a></div>
        </div>"#;
        let items = parse_items(body, "https://hentaifox.com");
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!(items[0].0, "/gallery/180724/");
        assert_eq!(items[0].1, "COMIC BAVEL 2027-02");
        assert_eq!(items[0].2, "https://i3.hentaifoxcd.com/005/4432171/thumb.jpg");
        assert_eq!(items[1].0, "/g/710019/");
        assert_eq!(items[1].1, "[June] Beautiful Days 1-104 [Chinese]");
        // Protocol-relative covers must be resolved correctly, not glued onto the base.
        assert_eq!(items[1].2, "https://images.asmhentai.com/019/710019/thumb.jpg");
    }

    #[test]
    fn ambiguous_shared_container_does_not_assign_neighbour_cover() {
        let body = r#"<div class="widget-content">
            <div class="widget"><a href="/manga/alpha-title/"><img src="/uploads/alpha.jpg" alt="Alpha Title"></a><a href="/manga/alpha-title/">Alpha Title</a></div>
            <div class="widget"><a href="/manga/beta-title/">Beta Title</a><a href="/manga/beta-title/">Read more</a></div>
        </div>"#;
        let items = parse_items(body, "https://www.mangaread.org");
        let alpha = items.iter().find(|i| i.1 == "Alpha Title").unwrap();
        let beta = items.iter().find(|i| i.1 == "Beta Title").unwrap();
        assert_eq!(alpha.2, "https://www.mangaread.org/uploads/alpha.jpg");
        // Beta's nearest image containers span multiple series and none matches its title.
        assert_eq!(beta.2, "");
    }

    #[test]
    fn extracts_chapter_numbers_from_names_and_urls() {
        assert_eq!(chapter_number("Chapter 12.5"), 12.5);
        assert_eq!(chapter_number("Ch. 3"), 3.0);
        assert_eq!(chapter_number("Vol. 3 Chapter 12"), 12.0);
        assert_eq!(chapter_number("CHapter 3860"), 3860.0);
        assert_eq!(chapter_number_from_url("https://x/manga/a/chapter-148/"), 148.0);
        assert_eq!(chapter_number_from_url("https://x/manga/a/chapter-542-1/"), 542.1);
        assert_eq!(chapter_number_from_url("https://x/manga/a/chapter-189.5"), 189.5);
        assert_eq!(chapter_number_from_url("https://x/manga/a/chapter-0"), 0.0);
    }

    #[test]
    fn chapter_href_rejects_navigation_roots_and_tags() {
        assert!(chapter_href("/manga/a/chapter-12/"));
        assert!(chapter_href("/chapters/2819-10190000/mato-seihei-no-slave-chapter-190"));
        assert!(chapter_href("https://mangahub.io/chapter/slug/chapter-10"));
        assert!(!chapter_href("/chapters"));
        assert!(!chapter_href("/chapters/"));
        assert!(!chapter_href("/chapter-list/"));
        assert!(!chapter_href("/reading-history"));
        assert!(!chapter_href("https://mangagg.com/tags/into-the-light-once-again-chapters/"));
        assert!(!chapter_href("https://x/genre/action-chapter/"));
        assert!(!chapter_href("https://manhuaplus.com/manga-tag/martial-peak-chapter/"));
        assert!(!chapter_href("https://manga18fx.com/manga-tag/read-milf-hunting-in-another-world-raw-raw"));
        assert!(chapter_href("https://manhuahot.com/manga/x/chap-412/"));
    }

    #[test]
    fn series_href_accepts_gallery_paths_and_rejects_chapter_links() {
        assert!(series_href("/gallery/180724/"));
        assert!(series_href("/g/710019/"));
        assert!(series_href("/manga/martial-peak/"));
        assert!(!series_href("/manga/martial-peak/chapter-12/"));
        assert!(!series_href("/chap-12/"));
        assert!(!series_href("/tags/foo-chapters/"));
        assert!(!series_href("/manga-genre/comic/"));
        assert!(!series_href("/g/"));
    }

    #[test]
    fn madara_chapters_keep_only_current_series_and_normalise_read_links() {
        let detail = "https://manga18fx.com/manga/milf-hunting-in-another-world-raw";
        let body = r#"
          <a href="/manga/milf-hunting-in-another-world-raw/chapter-1">Read First</a>
          <a href="/manga/milf-hunting-in-another-world-raw/chapter-148">Read Last</a>
          <a href="/manga/milf-hunting-in-another-world-raw/chapter-147">Chapter 147</a>
          <a href="/manga/milf-hunting-in-another-world-raw/chapter-2">Chapter 2</a>
          <div class="widget"><a href="/manga/my-girlfriend-was-already-fully-trained-raw/chapter-54">Chapter 54</a></div>
          <div class="tags"><a href="/tags/milf-hunting-in-another-world-raw-chapters/">milf hunting chapters</a></div>
        "#;
        let doc = Document::parse(body);
        let raw = html_chapter_links(&doc, detail, &slug_of(detail), false);
        assert_eq!(raw.len(), 4, "{raw:?}");
        let chapters = build_chapters(raw.into_iter().map(|(u, n)| (u, n, None)).collect());
        assert_eq!(chapters.len(), 4);
        let first = chapters.iter().find(|c| c.url.ends_with("/chapter-1")).unwrap();
        assert_eq!(first.name, "Chapter 1");
        assert_eq!(first.chapter_number, 1.0);
        let last = chapters.iter().find(|c| c.url.ends_with("/chapter-148")).unwrap();
        assert_eq!(last.name, "Chapter 148");
        assert_eq!(last.chapter_number, 148.0);
        let c147 = chapters.iter().find(|c| c.url.ends_with("/chapter-147")).unwrap();
        assert_eq!(c147.chapter_number, 147.0);
        // No recommendation chapter from another series survived.
        assert!(chapters.iter().all(|c| c.url.contains("/manga/milf-hunting-in-another-world-raw/")));
    }

    #[test]
    fn duplicate_chapter_urls_prefer_real_chapter_label() {
        let raws = vec![
            ("https://x/manga/a/chapter-1/".to_string(), "Read First".to_string(), None),
            ("https://x/manga/a/chapter-1/".to_string(), "Chapter 1".to_string(), None),
            ("https://x/manga/a/chapter-2".to_string(), "Chapter 2".to_string(), None),
            ("https://x/manga/a/chapter-2/".to_string(), "Read".to_string(), None),
        ];
        let out = build_chapters(raws);
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(out[0].name, "Chapter 1");
        assert_eq!(out[1].name, "Chapter 2");
        assert_eq!(out[1].chapter_number, 2.0);
    }

    #[test]
    fn stream_chapters_drop_recommendation_sidebars() {
        let detail = "https://mangadna.com/manga/solo-leveling";
        let body = r#"
          <h1>Solo Leveling</h1>
          <div class="chapters">
            <a href="/manga/solo-leveling/chapter-180">Chapter 180</a>
            <a href="/manga/solo-leveling/chapter-179">Chapter 179</a>
            <a href="/manga/other-series/chapter-50">Chapter 50</a>
          </div>
          <aside><a href="/manga/other-series/chapter-50">Chapter 50</a><a href="/manga/other-series/chapter-49">Chapter 49</a></aside>
        "#;
        let doc = Document::parse(body);
        let raw = html_chapter_links(&doc, detail, &slug_of(detail), false);
        assert_eq!(raw.len(), 2, "{raw:?}");
        assert!(raw.iter().all(|(u, _)| u.contains("/manga/solo-leveling/")));
    }

    #[test]
    fn mangapill_chapters_accept_id_routes_and_ignore_recent_nav() {
        let detail = "https://mangapill.com/manga/2819/mato-seihei-no-slave";
        let body = r#"
          <a href="/chapters">Recent Chapters</a>
          <div class="chapters">
            <a href="/chapters/2819-10190000/mato-seihei-no-slave-chapter-190">Chapter 190</a>
            <a href="/chapters/2819-10189500/mato-seihei-no-slave-chapter-189.5">Chapter 189.5</a>
            <a href="/chapters/9999-1/other-manga-chapter-5">Chapter 5</a>
          </div>
        "#;
        let doc = Document::parse(body);
        let raw = html_chapter_links(&doc, detail, &slug_of(detail), false);
        assert_eq!(raw.len(), 2, "{raw:?}");
        let chapters = build_chapters(raw.into_iter().map(|(u, n)| (u, n, None)).collect());
        assert_eq!(chapters[0].chapter_number, 190.0);
        assert_eq!(chapters[1].chapter_number, 189.5);
    }

    #[test]
    fn reader_images_prefers_specific_container_over_outer_wrapper() {
        // `.reading-content-wrap` holds recommendation thumbnails; only the
        // inner `.reading-content` is the actual chapter.
        let body = r#"<div class="c-page-content reading-content-wrap">
            <div class="related"><img src="/uploads/rec1.jpg" alt="rec"><img src="/uploads/rec2.jpg" alt="rec"></div>
            <div class="reading-content">
                <img src=" https://s3.example/manga/chapter_0/c_0_1.jpg " class="wp-manga-chapter-img">
                <img data-src="https://s3.example/manga/chapter_0/c_0_2.jpg" src="data:image/svg+xml,xxx">
                <img data-lazy-src="//s3.example/manga/chapter_0/c_0_3.jpg">
            </div>
        </div>"#;
        let imgs = reader_images("https://mangagg.com/comic/a/chapter-1/", body);
        assert_eq!(
            imgs,
            vec![
                "https://s3.example/manga/chapter_0/c_0_1.jpg".to_string(),
                "https://s3.example/manga/chapter_0/c_0_2.jpg".to_string(),
                "https://s3.example/manga/chapter_0/c_0_3.jpg".to_string()
            ]
        );
    }

    #[test]
    fn reader_images_handles_lazy_only_mangapill_pages() {
        let body = r#"<div class="container">
            <img class="js-page" data-src="https://cdn.readdetectiveconan.com/file/mangap/2026/52/2819/10190000/uuid/1.jpeg" alt="Mato Seihei no Slave Chapter 190 Page 1">
            <img class="js-page" data-src="https://cdn.readdetectiveconan.com/file/mangap/2026/52/2819/10190000/uuid/2.jpeg" alt="Mato Seihei no Slave Chapter 190 Page 2">
        </div>"#;
        let imgs = reader_images("https://mangapill.com/chapters/2819-10190000/mato-seihei-no-slave-chapter-190", body);
        assert_eq!(imgs.len(), 2, "{imgs:?}");
        assert!(imgs[0].ends_with("/1.jpeg"));
    }

    #[test]
    fn reader_images_handles_nextjs_alt_marked_pages_and_ignores_recommendations() {
        let body = r#"
          <img src="/images/goku/logo-header.webp" alt="MangaGoku">
          <div class="group"><img src="https://img-r1.2xstorage.com/thumb/martial-peak.webp" alt="Martial Peak"></div>
          <div class="reader">
            <img src="https://img-r1.2xstorage.com/a-kind-intruder/80/0.webp" alt="A Kind Intruder Chapter 80 page 1 - MangaGoku" loading="eager">
            <img src="https://img-r1.2xstorage.com/a-kind-intruder/80/1.webp" alt="A Kind Intruder Chapter 80 page 2 - MangaGoku" loading="lazy">
          </div>
        "#;
        let imgs = reader_images("https://www.mangagoku.com/manga/a-kind-intruder/chapter-80", body);
        // `.reader` is a weak container with the real pages; recommendation
        // thumbs are outside it.
        assert_eq!(imgs.len(), 2, "{imgs:?}");
        assert!(imgs[0].ends_with("/80/0.webp"));
    }

    #[test]
    fn reader_images_unions_page_break_containers() {
        let body = r#"<div class="page-break"><img data-src="https://img02.manga18fx.com/uploads/3905/1/1.jpg" class="loading p1"></div>
            <div class="page-break"><img data-src="https://img02.manga18fx.com/uploads/3905/1/2.jpg" class="loading p2"></div>
            <img src="/images/manga18fx.png" alt="Read Manga Online"><img src="/images/search-loading.gif" alt="loading...">"#;
        let imgs = reader_images("https://manga18fx.com/manga/x/chapter-1", body);
        assert_eq!(imgs.len(), 2, "{imgs:?}");
        assert_eq!(imgs[0], "https://img02.manga18fx.com/uploads/3905/1/1.jpg");
        assert_eq!(imgs[1], "https://img02.manga18fx.com/uploads/3905/1/2.jpg");
    }

    #[test]
    fn reader_images_relative_urls_are_resolved_against_chapter_page() {
        let body = r#"<div id="chapter-content"><img data-src="../pages/01.jpg"><img src="//cdn.example/02.png"></div>"#;
        let imgs = reader_images("https://example.com/manga/series/chapter-3/", body);
        assert_eq!(
            imgs,
            vec![
                "https://example.com/manga/series/pages/01.jpg".to_string(),
                "https://cdn.example/02.png".to_string()
            ]
        );
    }

    #[test]
    fn g_th_metadata_builds_full_resolution_page_urls() {
        let reader = r#"<input type="hidden" name="pages" id="pages" value="3" />
            <img id="gimg" data-src="https://i3.hentaifoxcd.com/005/4432171/1.webp" alt="x page 1 full">
            <script type="text/javascript"> var g_th = $.parseJSON('{"1":"w,1280,1838","2":"j,1280,1838","3":"p,800,1139"}'); </script>"#;
        let pages = parse_g_th(reader);
        assert_eq!(
            pages,
            vec![(1, "webp".to_string()), (2, "jpg".to_string()), (3, "png".to_string())]
        );
    }

    #[test]
    fn nato_alias_maps_challenged_frontends_to_working_siblings() {
        assert_eq!(
            nato_reader_alias("https://www.mangakakalot.gg/manga/a-kind-intruder/chapter-80").as_deref(),
            Some("https://www.mangagoku.com/manga/a-kind-intruder/chapter-80")
        );
        assert_eq!(
            nato_reader_alias("https://www.natomanga.com/manga/a-kind-intruder/chapter-80").as_deref(),
            Some("https://www.mangabats.com/manga/a-kind-intruder/chapter-80")
        );
        assert_eq!(
            nato_reader_alias("https://www.mangagoku.com/manga/a-kind-intruder/chapter-80"),
            None
        );
        assert_eq!(nato_reader_alias("https://example.com/manga/x"), None);
    }

    #[test]
    fn cleans_listing_titles_with_type_and_rating_suffix() {
        assert_eq!(clean_listing_title("Magic Emperor Manhua 3.7"), "Magic Emperor");
        assert_eq!(clean_listing_title("Nano Machine Manhwa 4.6"), "Nano Machine");
        // Real titles ending in a number are not touched.
        assert_eq!(clean_listing_title("Mob Psycho 100"), "Mob Psycho 100");
        assert_eq!(clean_listing_title("Kingdom 2"), "Kingdom 2");
        assert_eq!(clean_listing_title("Solo Leveling"), "Solo Leveling");
    }

    #[test]
    fn cleans_chapter_names_from_aqua_mangahub_and_reader_site() {
        assert_eq!(clean_chapter_name("Chapter 944 3 weeks ago"), "Chapter 944");
        assert_eq!(clean_chapter_name("Chapter 12 1 day ago"), "Chapter 12");
        assert_eq!(clean_chapter_name("Chapter 7 just now"), "Chapter 7");
        assert_eq!(clean_chapter_name("#3862 - Chapter 386212-22-2025"), "Chapter 3862");
        assert_eq!(clean_chapter_name("#3859 - Chapter 3859"), "Chapter 3859");
        assert_eq!(clean_chapter_name("#204 - Ch.20405-11-2020"), "Ch.204");
        assert_eq!(clean_chapter_name("#1 - Martial Peak 1"), "Martial Peak 1");
        assert_eq!(clean_chapter_name("#2578 - Small Universe"), "Chapter 2578 - Small Universe");
        assert_eq!(clean_chapter_name("#203 - A Multitude of Stimulations04-28-2020"), "Chapter 203 - A Multitude of Stimulations");
        assert_eq!(clean_chapter_name("Read First"), "Read First");
        // Multibyte characters near the end must not panic when checking for a date suffix.
        assert_eq!(clean_chapter_name("Chapter’s End"), "Chapter’s End");
        assert_eq!(clean_chapter_name("Chapter’s End 12-03-2025"), "Chapter’s End");
    }

    #[test]
    fn chapter_numbers_from_cleaned_labels_and_numeric_urls() {
        let c = make_chapter(
            "https://mangahub.io/chapter/martial-peak/chapter-367230".to_string(),
            "#1 - Martial Peak 1",
            None,
            0,
        );
        assert_eq!(c.name, "Martial Peak 1");
        assert_eq!(c.chapter_number, 1.0);
        let c = make_chapter(
            "https://mangareader.site/chapter/kimetsu-no-yaiba_106/chapter-205.6".to_string(),
            "#205.6 - Kimetsu no Yaiba 205.612-06-2020",
            None,
            0,
        );
        assert_eq!(c.name, "Kimetsu no Yaiba 205.6");
        assert_eq!(c.chapter_number, 205.6);
    }

    #[test]
    fn duplicate_chapter_numbers_prefer_canonical_url() {
        let raws = vec![
            (
                "https://mangahub.io/chapter/martial-peak/chapter-1".to_string(),
                "Start Reading".to_string(),
                None,
            ),
            (
                "https://mangahub.io/chapter/martial-peak/chapter-367230".to_string(),
                "#1 - Martial Peak 1".to_string(),
                None,
            ),
            (
                "https://mangahub.io/chapter/martial-peak/chapter-2321739".to_string(),
                "#3859 - Chapter 3859".to_string(),
                None,
            ),
            (
                "https://mangahub.io/chapter/martial-peak/chapter-3859".to_string(),
                "#3859 - Chapter 385912-03-2025".to_string(),
                None,
            ),
            (
                "https://mangahub.io/chapter/martial-peak/chapter-3860".to_string(),
                "#3860 - CHapter 386012-08-2025".to_string(),
                None,
            ),
            (
                "https://mangahub.io/chapter/martial-peak/chapter-1255655".to_string(),
                "#2578 - Small Universe".to_string(),
                None,
            ),
            (
                "https://mangahub.io/chapter/martial-peak/chapter-2578".to_string(),
                "#2578 - Small Universe".to_string(),
                None,
            ),
        ];
        let out = build_chapters(raws);
        assert_eq!(out.len(), 4, "{out:?}");
        let c2578 = out.iter().find(|c| c.chapter_number == 2578.0).unwrap();
        assert_eq!(c2578.url, "https://mangahub.io/chapter/martial-peak/chapter-2578");
        assert_eq!(c2578.name, "Chapter 2578 - Small Universe");
        let names: Vec<String> = out.iter().map(|c| c.name.to_ascii_lowercase()).collect();
        assert!(names.contains(&"chapter 1".to_string()), "{names:?}");
        assert!(names.contains(&"chapter 3859".to_string()), "{names:?}");
        assert!(names.iter().any(|n| n == "chapter 3860"), "{names:?}");
        let c1 = out.iter().find(|c| c.chapter_number == 1.0).unwrap();
        assert_eq!(c1.url, "https://mangahub.io/chapter/martial-peak/chapter-1");
        let c3859 = out.iter().find(|c| c.chapter_number == 3859.0).unwrap();
        assert_eq!(c3859.url, "https://mangahub.io/chapter/martial-peak/chapter-3859");
    }

    #[test]
    fn URL_number_matching_handles_decimals_and_slug_prefixes() {
        assert!(url_matches_chapter_number("https://x/chapter/a/chapter-3862", 3862.0));
        assert!(url_matches_chapter_number("https://x/chapters/2819-10190000/mato-chapter-190", 190.0));
        assert!(url_matches_chapter_number("https://x/manga/a/chapter-311-5", 311.5));
        assert!(!url_matches_chapter_number("https://x/chapter/a/chapter-2321739", 3859.0));
        assert!(!url_matches_chapter_number("https://x/chapter/a/chapter-615966.6", 204.0));
    }

    #[test]
    fn meta_cover_and_summary_parsing() {
        let body = r#"<html><head><meta property="og:image" content="//cdn.example/cover.jpg"><meta property="og:description" content="A short description that is definitely longer than thirty characters for the test."></head>
            <body><h1>Some Manga</h1><div class="summary__content"><p>Long summary text that is well over forty characters long and should be picked up by the parser.</p></div>
            <a href="/genre/action/">Action</a><a href="/manga-genre/comedy/">Comedy</a></body></html>"#;
        let src = SourceDef {
            id: 1,
            status: "unverified",
            name: "Test",
            lang: "en",
            nsfw: false,
            base: "https://example.com",
            kind: super::super::Kind::Stream(&StreamCfg {
                popular: "/",
                latest: "/",
                search: "/",
                item_hint: "item",
            }),
        };
        let m = manga_from_detail(&src, "web:/manga/some-manga/", body);
        assert_eq!(m.title, "Some Manga");
        assert_eq!(m.thumbnail_url, "https://cdn.example/cover.jpg");
        assert!(m.description.as_deref().unwrap_or("").contains("Long summary"));
        assert_eq!(m.genre, vec!["Action".to_string(), "Comedy".to_string()]);
    }
}
