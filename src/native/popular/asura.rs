//! Asura Scans — public JSON endpoints used by the site's own reader.
//!
//! The public web pages are Cloudflare-protected, but the API behind them is
//! open and returns clean JSON for series, chapters and pages. Free chapters
//! are direct WebP URLs (no browser, account or signing required).

use super::{absolute_url, chapter_row, iso_timestamp_epoch, value_bool, value_f64, value_text};
use crate::model::{Chapter, Manga};
use crate::native::popular::basic_manga;
use crate::native::{hash_id, Mode, NativeHttp, SourceDef};
use serde_json::Value;

const BASE: &str = "https://asurascans.com/";
const API: &str = "https://api.asurascans.com/api";

fn series_url(slug: &str) -> String {
    format!("{BASE}series/{slug}")
}

fn series_from_item(src: &SourceDef, item: &Value) -> Option<Manga> {
    let slug = value_text(item.get("slug").unwrap_or(&Value::Null));
    let title = value_text(item.get("title").unwrap_or(&Value::Null));
    if slug.is_empty() || title.is_empty() {
        return None;
    }
    let cover = absolute_url(BASE, &value_text(item.get("cover").unwrap_or(&Value::Null)));
    Some(basic_manga(src, series_url(&slug), title, cover))
}

fn parse_listing(src: &SourceDef, json: &Value) -> (Vec<Manga>, bool) {
    let items = json
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let list = items
        .iter()
        .filter_map(|item| series_from_item(src, item))
        .collect();
    let has_more = json
        .pointer("/meta/has_more")
        .map(value_bool)
        .unwrap_or(false);
    (list, has_more)
}

pub async fn listing(
    http: &NativeHttp,
    src: &SourceDef,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<(Vec<Manga>, bool), String> {
    let page = page.max(1);
    let sort = match mode {
        Mode::Popular => "popular",
        Mode::Latest => "latest",
        Mode::Search => "latest",
    };
    let mut url = format!(
        "{API}/series?offset={}&limit=20&sort={sort}&order=desc",
        (page - 1) * 20
    );
    if mode == Mode::Search {
        let q = query.trim();
        if q.is_empty() {
            return Ok((Vec::new(), false));
        }
        url.push_str(&format!("&search={}", super::query_encode(q)));
    }
    let json = http
        .get_json(&url, Some(BASE))
        .await
        .map_err(|e| format!("Asura Scans: {e}"))?;
    Ok(parse_listing(src, &json))
}

fn parse_details(src: &SourceDef, series: &Value) -> Option<Manga> {
    let slug = value_text(series.get("slug").unwrap_or(&Value::Null));
    let title = value_text(series.get("title").unwrap_or(&Value::Null));
    if slug.is_empty() || title.is_empty() {
        return None;
    }
    let url = series_url(&slug);
    let mut genres: Vec<String> = Vec::new();
    let kind = value_text(series.get("type").unwrap_or(&Value::Null));
    if !kind.is_empty() {
        let mut chars = kind.chars();
        if let Some(first) = chars.next() {
            genres.push(first.to_uppercase().collect::<String>() + chars.as_str());
        }
    }
    for g in series
        .get("genres")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let name = value_text(g.get("name").unwrap_or(g));
        if !name.is_empty() && !genres.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
            genres.push(name);
        }
    }
    let opt = |key: &str| {
        let s = value_text(series.get(key).unwrap_or(&Value::Null));
        (!s.is_empty()).then_some(s)
    };
    Some(Manga {
        id: hash_id(&url),
        source_id: src.id as i64,
        title,
        thumbnail_url: absolute_url(
            BASE,
            &value_text(series.get("cover").unwrap_or(&Value::Null)),
        ),
        author: opt("author"),
        artist: opt("artist"),
        description: opt("description"),
        genre: genres,
        status: value_text(series.get("status").unwrap_or(&Value::Null)).to_ascii_lowercase(),
        in_library: false,
        url,
    })
}

pub async fn details(http: &NativeHttp, src: &SourceDef, url: &str) -> Result<Manga, String> {
    let slug = url
        .trim()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty() && !s.contains(':'))
        .ok_or_else(|| "Asura Scans: malformed series URL".to_string())?;
    let json = http
        .get_json(&format!("{API}/series/{slug}"), Some(BASE))
        .await
        .map_err(|e| format!("Asura Scans: {e}"))?;
    let series = json
        .get("series")
        .ok_or_else(|| "Asura Scans: series details were missing".to_string())?;
    parse_details(src, series).ok_or_else(|| "Asura Scans: malformed series details".to_string())
}

fn parse_chapters(slug: &str, json: &Value, now: i64) -> Vec<Chapter> {
    let items = json
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut out = Vec::new();
    for c in items {
        if value_bool(c.get("is_premium").unwrap_or(&Value::Null))
            || value_bool(c.get("is_locked").unwrap_or(&Value::Null))
        {
            continue;
        }
        // Early-access chapters become readable when their unlock time passes.
        let early = value_text(c.get("early_access_until").unwrap_or(&Value::Null));
        if let Some(ts) = iso_timestamp_epoch(&early) {
            if ts > now {
                continue;
            }
        }
        let Some(number) = c.get("number").and_then(value_f64) else {
            continue;
        };
        let number = number as f32;
        let num = super::number_text(number);
        let title = value_text(c.get("title").unwrap_or(&Value::Null));
        let name = if title.is_empty() {
            format!("Chapter {num}")
        } else {
            format!("Chapter {num} - {title}")
        };
        let url = format!("{BASE}series/{slug}/chapter/{num}");
        let page_count = c
            .get("page_count")
            .and_then(value_f64)
            .map(|n| n.max(0.0) as i32)
            .unwrap_or(0);
        out.push(chapter_row(url, name, number, out.len(), page_count, None));
    }
    out
}

pub async fn chapters(
    http: &NativeHttp,
    _src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let slug = url
        .trim()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Asura Scans: malformed series URL".to_string())?;
    let json = http
        .get_json(&format!("{API}/series/{slug}/chapters"), Some(BASE))
        .await
        .map_err(|e| format!("Asura Scans: {e}"))?;
    let list = parse_chapters(slug, &json, crate::store::now_secs());
    if list.is_empty() {
        return Err("Asura Scans: no free chapters found for this title".to_string());
    }
    Ok(list)
}

fn parse_chapter_ref(url: &str) -> Option<(&str, &str)> {
    let after = url.split("/series/").nth(1)?;
    let after = after.split(['?', '#']).next()?.trim_end_matches('/');
    let (slug, tail) = after.split_once("/chapter/")?;
    let number = tail.trim_matches('/');
    if slug.is_empty() || number.is_empty() || number.contains('/') {
        return None;
    }
    Some((slug, number))
}

fn parse_pages(json: &Value) -> Result<Vec<String>, String> {
    let data = json
        .get("data")
        .ok_or_else(|| "Asura Scans: page response had no data".to_string())?;
    if value_bool(data.get("is_locked").unwrap_or(&Value::Null)) {
        return Err("Asura Scans: this chapter is locked".to_string());
    }
    let gate = value_text(data.get("access_gate").unwrap_or(&Value::Null));
    if !gate.is_empty() {
        return Err("Asura Scans: this chapter requires site access".to_string());
    }
    let pages = data
        .pointer("/chapter/pages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut out = Vec::with_capacity(pages.len());
    for p in pages {
        if p.get("tiles")
            .and_then(Value::as_array)
            .map(|t| !t.is_empty())
            .unwrap_or(false)
        {
            return Err(
                "Asura Scans: this chapter uses tile-scrambled pages that this reader cannot decode yet"
                    .to_string(),
            );
        }
        let raw = value_text(p.get("url").unwrap_or(&Value::Null));
        if raw.is_empty() {
            continue;
        }
        out.push(absolute_url(BASE, &raw));
    }
    if out.is_empty() {
        return Err("Asura Scans: this chapter has no pages".to_string());
    }
    Ok(out)
}

pub async fn pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let (slug, number) =
        parse_chapter_ref(url).ok_or_else(|| "Asura Scans: malformed chapter URL".to_string())?;
    let json = http
        .get_json(
            &format!("{API}/series/{slug}/chapters/{number}"),
            Some(BASE),
        )
        .await
        .map_err(|e| format!("Asura Scans: {e}"))?;
    parse_pages(&json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn source() -> &'static SourceDef {
        crate::native::registry()
            .iter()
            .find(|s| s.name == "Asura Scans")
            .unwrap()
    }

    #[test]
    fn listing_and_details_parse_api_fields() {
        let listing = json!({
            "data": [{
                "slug": "overgeared",
                "title": "Overgeared",
                "cover": "https://cdn.asurascans.com/covers/overgeared.webp",
                "public_url": "/comics/overgeared-c987e2a8"
            }],
            "meta": {"has_more": true}
        });
        let (list, more) = parse_listing(source(), &listing);
        assert!(more);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "Overgeared");
        assert_eq!(list[0].url, "https://asurascans.com/series/overgeared");
        assert_eq!(list[0].source_id, source().id as i64);

        let detail = json!({
            "slug": "overgeared",
            "title": "Overgeared",
            "cover": "https://cdn.example/overgeared.webp",
            "description": "A story.",
            "author": "LEE Dong Wook",
            "artist": "REDICE Studio",
            "status": "ongoing",
            "type": "manhwa",
            "genres": [{"name":"Action"},{"name":"Fantasy"}]
        });
        let m = parse_details(source(), &detail).unwrap();
        assert_eq!(m.author.as_deref(), Some("LEE Dong Wook"));
        assert_eq!(m.artist.as_deref(), Some("REDICE Studio"));
        assert_eq!(m.genre, vec!["Manhwa", "Action", "Fantasy"]);
        assert_eq!(m.status, "ongoing");
    }

    #[test]
    fn chapters_hide_premium_and_future_early_access() {
        let json = json!({"data": [
            {"number": "3", "title": "Free", "is_premium": false, "early_access_until": "2020-01-01T00:00:00Z", "page_count": 22},
            {"number": "4", "title": "Locked", "is_premium": true, "page_count": 20},
            {"number": "5", "title": "Early", "is_premium": false, "early_access_until": "2030-01-01T00:00:00Z"},
            {"number": "2.5", "title": "", "is_premium": "false", "page_count": 12}
        ]});
        let list = parse_chapters("example", &json, 1_800_000_000);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "Chapter 3 - Free");
        assert_eq!(list[0].chapter_number, 3.0);
        assert_eq!(list[0].page_count, 22);
        assert_eq!(
            list[0].url,
            "https://asurascans.com/series/example/chapter/3"
        );
        assert_eq!(list[1].name, "Chapter 2.5");
    }

    #[test]
    fn pages_are_direct_and_locked_or_tiled_chapters_error() {
        let parsed =
            parse_chapter_ref("https://asurascans.com/series/overgeared/chapter/353").unwrap();
        assert_eq!(parsed, ("overgeared", "353"));
        let pages = json!({"data": {"is_locked": false, "access_gate": "", "chapter": {"pages": [
            {"url": "https://cdn.example/001.webp"},
            {"url": "/chapter/002.webp"}
        ]}}});
        assert_eq!(
            parse_pages(&pages).unwrap(),
            vec![
                "https://cdn.example/001.webp",
                "https://asurascans.com/chapter/002.webp"
            ]
        );
        let mut locked = pages.clone();
        locked["data"]["is_locked"] = json!(true);
        assert!(parse_pages(&locked).unwrap_err().contains("locked"));
        let tiled = json!({"data": {"chapter": {"pages": [{"url": "https://x/1.webp", "tiles": [1,0], "tile_cols": 2, "tile_rows": 1}]}}});
        assert!(parse_pages(&tiled).unwrap_err().contains("tile-scrambled"));
    }
}
