//! Bespoke native adapters for widely read sources from the Keiyoushi index.
//!
//! Each submodule owns one site family and keeps its parsing helpers pure so
//! they can be tested against representative fixtures without the network.
//! `api.rs` and `theme.rs` continue to serve the older generic engines.

pub mod asura;
pub mod flame;
pub mod mangadot;
pub mod mangak;
pub mod mangaplus;
pub mod tcb;
pub mod webtoons;

use super::{hash_id, SourceDef};
use crate::model::{Chapter, Manga};
use serde_json::Value;

/// String or number as trimmed text (APIs in this family mix both).
pub(super) fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// Numeric value from either a JSON number or a numeric string.
pub(super) fn value_f64(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

/// Tolerant boolean for APIs that encode flags as `true`, `1` or `"true"`.
pub(super) fn value_bool(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        Value::String(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"),
        _ => false,
    }
}

/// Compact chapter number for labels and URLs: `321.0` -> `321`, `4.5` -> `4.5`.
pub(super) fn number_text(n: f32) -> String {
    if !n.is_finite() {
        return "0".to_string();
    }
    if (n.fract()).abs() < 0.0001 {
        format!("{}", n.round() as i64)
    } else {
        let mut s = format!("{n:.3}");
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
        s
    }
}

/// Percent-encode one query-string value. Spaces become `%20`, which every
/// query parser here accepts (including APIs that reject `+`).
pub(super) fn query_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Resolve protocol-relative, root-relative and plain relative URLs.
pub(super) fn absolute_url(base: &str, raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return raw.to_string();
    }
    if let Some(rest) = raw.strip_prefix("//") {
        return format!("https://{rest}");
    }
    let base = base.trim();
    if raw.starts_with('/') {
        if let Some(pos) = base.find("://") {
            let after = &base[pos + 3..];
            let origin = match after.find('/') {
                Some(slash) => &base[..pos + 3 + slash],
                None => base,
            };
            return format!("{origin}{raw}");
        }
    }
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        raw.trim_start_matches('/')
    )
}

/// Find an ASCII query parameter in a URL (`?a=1&b=2`), without decoding `%xx`.
pub(super) fn query_param<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    let query = url.split_once('?')?.1.split('#').next()?;
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k.eq_ignore_ascii_case(key)).then_some(v)
    })
}

/// Extract a chapter number from labels such as `Chapter 1203: Title`,
/// `one-piece-chapter-15`, `Ch. 4.5` or `#009`. Returns the first numeric
/// token following a chapter marker, never a year or a trailing slug id.
pub(super) fn chapter_number_from_label(label: &str) -> Option<f32> {
    let lower = label.to_ascii_lowercase();
    let mut search_at = 0usize;
    let mut marker_end = None;
    while let Some(pos) = lower[search_at..].find("chapter") {
        let start = search_at + pos;
        // Accept "chapter" and the abbreviation "ch." / "ch " when followed by
        // a number; skip words like "chapters" that are not labels.
        marker_end = Some(start + "chapter".len());
        search_at = start + "chapter".len();
    }
    let after = if let Some(end) = marker_end {
        &lower[end..]
    } else {
        let text = lower.trim_start();
        if let Some(rest) = text
            .strip_prefix("ch.")
            .or_else(|| text.strip_prefix("ch "))
            .or_else(|| text.strip_prefix('#'))
        {
            rest
        } else {
            return None;
        }
    };
    let start = after.find(|c: char| c.is_ascii_digit())?;
    let tail = &after[start..];
    let end = tail
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(tail.len());
    tail[..end].trim_matches('.').parse::<f32>().ok()
}

/// Plain metadata row for a listing; detail calls fill in the rest.
pub(super) fn basic_manga(src: &SourceDef, url: String, title: String, thumb: String) -> Manga {
    Manga {
        id: hash_id(&url),
        source_id: src.id as i64,
        title,
        thumbnail_url: thumb,
        url,
        ..Default::default()
    }
}

/// Chapter row with stable id derived from its canonical URL.
pub(super) fn chapter_row(
    url: String,
    name: String,
    number: f32,
    order: usize,
    page_count: i32,
    scanlator: Option<String>,
) -> Chapter {
    Chapter {
        id: hash_id(&url),
        name,
        chapter_number: number,
        page_count,
        scanlator,
        source_order: order as i32,
        is_read: false,
        url,
    }
}

/// Parse the `YYYY-MM-DDTHH:MM:SS` prefix of an ISO-8601 UTC timestamp.
/// Fractional seconds and the `Z` suffix are ignored; offsets are not needed
/// by the APIs this serves (all timestamps are UTC).
pub(super) fn iso_timestamp_epoch(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 19 {
        return None;
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b't' || b[10] == b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |a: usize, z: usize| s.get(a..z)?.parse::<i64>().ok();
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute, second) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    Some(
        days_from_civil(year, month as u32, day as u32) * 86_400
            + hour * 3_600
            + minute * 60
            + second,
    )
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// civil-from-days inverse, integer-only and platform independent).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encoding_and_absolute_urls() {
        assert_eq!(query_encode("solo leveling"), "solo%20leveling");
        assert_eq!(query_encode("a/b?c"), "a%2Fb%3Fc");
        assert_eq!(
            absolute_url("https://mangadot.to/", "/uploads/a.webp"),
            "https://mangadot.to/uploads/a.webp"
        );
        assert_eq!(
            absolute_url("https://mangak.io/", "https://rx.example/a.webp"),
            "https://rx.example/a.webp"
        );
        assert_eq!(
            absolute_url("https://example.test", "/x/y"),
            "https://example.test/x/y"
        );
        assert_eq!(
            query_param("https://x.test/chapter/1?source=user", "source"),
            Some("user")
        );
        assert_eq!(
            query_param("https://x.test/list?title_no=8946", "title_no"),
            Some("8946")
        );
    }

    #[test]
    fn chapter_numbers_from_real_labels() {
        assert_eq!(
            chapter_number_from_label("One Piece  Chapter 1203"),
            Some(1203.0)
        );
        assert_eq!(
            chapter_number_from_label("one-piece-chapter-15"),
            Some(15.0)
        );
        assert_eq!(chapter_number_from_label("Chapter 321.0"), Some(321.0));
        assert_eq!(chapter_number_from_label("Ch. 4.5 - Aftermath"), Some(4.5));
        assert_eq!(chapter_number_from_label("#009: Start"), Some(9.0));
        assert_eq!(chapter_number_from_label("Prologue"), None);
        assert_eq!(number_text(321.0), "321");
        assert_eq!(number_text(4.5), "4.5");
        assert_eq!(number_text(4.25), "4.25");
    }

    #[test]
    fn iso_timestamps_are_converted_to_utc_seconds() {
        assert_eq!(iso_timestamp_epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            iso_timestamp_epoch("2000-01-01T00:00:00Z"),
            Some(946_684_800)
        );
        assert_eq!(
            iso_timestamp_epoch("2026-12-18T16:22:14.928745Z"),
            Some(1_797_610_934)
        );
        assert_eq!(iso_timestamp_epoch("not a timestamp"), None);
    }

    fn search_word(title: &str) -> String {
        title
            .split_whitespace()
            .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
            .find(|w| w.chars().count() >= 3)
            .unwrap_or("manga")
            .to_string()
    }

    /// Full live audit for the popular-source update. Ignored by default; run:
    /// `cargo test --offline live_popular_sources_full_flow -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "hits the live internet"]
    async fn live_popular_sources_full_flow() {
        use crate::native::{self, Mode, NativeHttp};

        let http = NativeHttp::new();
        let names = [
            "Asura Scans",
            "Flame Comics",
            "MangaDot",
            "MangaK",
            "MANGA Plus by SHUEISHA",
            "TCB Scans",
            "Webtoons.com",
        ];
        let mut failures: Vec<String> = Vec::new();
        for name in names {
            let src = native::registry()
                .iter()
                .find(|s| s.name == name)
                .expect("source registered");
            println!("\n=== {name} (id {}, nsfw {}) ===", src.id, src.nsfw);

            let popular = match native::listing_page(&http, src, Mode::Popular, 1, "").await {
                Ok((list, more)) if !list.is_empty() => {
                    println!(
                        "popular[1]: {} titles, has_more={more}, first={:?}",
                        list.len(),
                        list[0].title
                    );
                    list
                }
                other => {
                    failures.push(format!("{name}: popular failed {other:?}"));
                    continue;
                }
            };
            let first = &popular[0];
            assert!(native::source(first.source_id as usize).is_some());
            assert!(!first.url.is_empty());
            assert!(!first.thumbnail_url.is_empty());

            // Details must return the same canonical URL/title with metadata.
            match native::details(&http, src, &first.url).await {
                Ok(full) => {
                    println!(
                        "details: title={:?}, author={:?}, genres={}, desc={} chars, status={:?}",
                        full.title,
                        full.author,
                        full.genre.len(),
                        full.description.as_deref().map(str::len).unwrap_or(0),
                        full.status
                    );
                    if full.title.is_empty() || full.url != first.url {
                        failures.push(format!(
                            "{name}: details title/url mismatch ({:?}, {})",
                            full.title, full.url
                        ));
                    }
                }
                Err(e) => failures.push(format!("{name}: details failed: {e}")),
            }

            // Chapters must have unique ids, links and sensible order.
            let chapters = match native::chapters(&http, src, &first.url).await {
                Ok(list) if !list.is_empty() => {
                    println!(
                        "chapters: {} (first={:?} #{}, last={:?} #{})",
                        list.len(),
                        list[0].name,
                        list[0].chapter_number,
                        list.last().unwrap().name,
                        list.last().unwrap().chapter_number
                    );
                    list
                }
                other => {
                    failures.push(format!("{name}: chapters failed {other:?}"));
                    continue;
                }
            };
            if chapters
                .iter()
                .any(|c| c.url.is_empty() || c.name.is_empty())
            {
                failures.push(format!("{name}: empty chapter name/url"));
            }
            let mut ids = std::collections::HashSet::new();
            if chapters.iter().any(|c| !ids.insert(c.id)) {
                failures.push(format!("{name}: duplicate chapter ids"));
            }
            if chapters
                .windows(2)
                .any(|w| w[0].chapter_number < w[1].chapter_number)
            {
                failures.push(format!("{name}: chapters are not newest-first"));
            }

            // Pages for the newest chapter (the first card in the reader).
            match native::pages(&http, src, &chapters[0].url).await {
                Ok(pages) if !pages.is_empty() => {
                    println!("pages: {}", pages.len());
                    // Decode the first, middle and last images as the reader
                    // would (this also exercises MANGA Plus decryption).
                    let mut indices = vec![0, pages.len() / 2, pages.len() - 1];
                    indices.sort_unstable();
                    indices.dedup();
                    for idx in indices {
                        match http.get_bytes(&pages[idx], Some(src.base)).await {
                            Ok(bytes) => match crate::images::decode(&bytes, 512) {
                                Ok(img) => {
                                    println!("  image[{idx}]: {}x{}", img.width(), img.height())
                                }
                                Err(e) => failures
                                    .push(format!("{name}: image[{idx}] decode failed: {e}")),
                            },
                            Err(e) => {
                                failures.push(format!("{name}: image[{idx}] fetch failed: {e}"))
                            }
                        }
                    }
                }
                other => failures.push(format!("{name}: pages failed {other:?}")),
            }

            if src.supports_latest() {
                match native::listing_page(&http, src, Mode::Latest, 1, "").await {
                    Ok((list, more)) if !list.is_empty() => {
                        println!(
                            "latest[1]: {} titles, has_more={more}, first={:?}",
                            list.len(),
                            list[0].title
                        )
                    }
                    other => failures.push(format!("{name}: latest failed {other:?}")),
                }
            } else {
                println!("latest: intentionally unsupported (UI disables the tab)");
            }

            // Search using a meaningful word from the first Popular title.
            let word = search_word(&first.title);
            match native::listing_page(&http, src, Mode::Search, 1, &word).await {
                Ok((list, _)) if !list.is_empty() => {
                    println!(
                        "search({word:?}): {} results, first={:?}",
                        list.len(),
                        list[0].title
                    );
                }
                other => failures.push(format!("{name}: search({word:?}) failed {other:?}")),
            }

            // Second page where the adapter reports more.
            let (_, more) = native::listing_page(&http, src, Mode::Popular, 1, "")
                .await
                .unwrap();
            if more {
                match native::listing_page(&http, src, Mode::Popular, 2, "").await {
                    Ok((list, more2)) if !list.is_empty() => {
                        let overlap = list
                            .iter()
                            .filter(|m| popular.iter().any(|p| p.id == m.id))
                            .count();
                        println!(
                            "popular[2]: {} titles, has_more={more2}, overlap_with_p1={overlap}",
                            list.len()
                        );
                        if overlap == list.len() {
                            failures.push(format!("{name}: popular page 2 repeats page 1"));
                        }
                    }
                    other => failures.push(format!("{name}: popular[2] failed {other:?}")),
                }
            } else {
                println!("popular: single page (has_more=false)");
            }
        }
        println!("\n{}", "=".repeat(60));
        for failure in &failures {
            println!("FAILURE: {failure}");
        }
        assert!(
            failures.is_empty(),
            "{} live source checks failed",
            failures.len()
        );
        println!("all live popular-source checks passed");
    }
}
