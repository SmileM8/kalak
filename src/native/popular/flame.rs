//! Flame Comics — Next.js data routes plus its public image CDN.
//!
//! Next.js embeds a build id in the home page; every data route is keyed by
//! it and the id changes on deploy. We cache the id and refresh it once when a
//! route answers 404, mirroring Keiyoushi's retry interceptor.

use super::{chapter_row, number_text, query_encode, value_f64, value_text};
use crate::model::{Chapter, Manga};
use crate::native::html::text_of;
use crate::native::popular::basic_manga;
use crate::native::{hash_id, Mode, NativeHttp, SourceDef};
use serde_json::Value;
use std::sync::{Mutex, OnceLock};

const BASE: &str = "https://flamecomics.xyz/";
const CDN: &str = "https://cdn.flamecomics.xyz/uploads/images/series";
const PAGE_SIZE: usize = 20;

static BUILD_ID: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn build_cache() -> &'static Mutex<Option<String>> {
    BUILD_ID.get_or_init(|| Mutex::new(None))
}

fn parse_build_id(html: &str) -> Option<String> {
    let marker = "\"buildId\":\"";
    let start = html.find(marker)? + marker.len();
    let rest = &html[start..];
    let end = rest.find('"')?;
    let id = &rest[..end];
    if !id.is_empty()
        && id.len() <= 160
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        Some(id.to_string())
    } else {
        None
    }
}

async fn data_json(http: &NativeHttp, path: &str, query: &str) -> Result<Value, String> {
    let cached = build_cache().lock().ok().and_then(|guard| guard.clone());
    let id = match cached {
        Some(id) => id,
        None => refresh_build_id(http).await?,
    };
    let url_for = |id: &str| format!("{BASE}_next/data/{id}/{path}.json{query}");
    match http.get_json(&url_for(&id), Some(BASE)).await {
        Ok(json) => Ok(json),
        Err(first) if first.contains("http 404") => {
            // The site deployed since the id was cached. Fetch the home page
            // once more and retry with the new build id.
            let fresh = refresh_build_id(http).await?;
            http.get_json(&url_for(&fresh), Some(BASE))
                .await
                .map_err(|e| format!("Flame Comics: {e}"))
        }
        Err(e) => Err(format!("Flame Comics: {e}")),
    }
}

async fn refresh_build_id(http: &NativeHttp) -> Result<String, String> {
    let home = http
        .get(BASE, None)
        .await
        .map_err(|e| format!("Flame Comics: {e}"))?;
    let id = parse_build_id(&home)
        .ok_or_else(|| "Flame Comics: could not read the site build id".to_string())?;
    if let Ok(mut guard) = build_cache().lock() {
        *guard = Some(id.clone());
    }
    Ok(id)
}

fn cover_url(item: &Value) -> String {
    let raw = value_text(item.get("cover").unwrap_or(&Value::Null));
    if raw.is_empty() {
        return String::new();
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return raw;
    }
    let id = value_text(item.get("series_id").unwrap_or(&Value::Null));
    let stamp = value_text(item.get("last_edit").unwrap_or(&Value::Null));
    format!("{CDN}/{id}/{}?{stamp}", raw.trim_start_matches('/'))
}

fn series_from_item(src: &SourceDef, item: &Value) -> Option<Manga> {
    let id = value_text(item.get("series_id").unwrap_or(&Value::Null));
    let title = value_text(item.get("title").unwrap_or(&Value::Null));
    if id.is_empty() || title.is_empty() {
        return None;
    }
    let url = format!("{BASE}series/{id}");
    Some(basic_manga(src, url, title, cover_url(item)))
}

fn page_of<T: Clone>(items: &[T], page: u32) -> (Vec<T>, bool) {
    let start = (page.max(1) as usize - 1).saturating_mul(PAGE_SIZE);
    if start >= items.len() {
        return (Vec::new(), false);
    }
    let end = (start + PAGE_SIZE).min(items.len());
    (items[start..end].to_vec(), end < items.len())
}

fn sorted_by_popularity(items: &[Value]) -> Vec<&Value> {
    let mut refs: Vec<&Value> = items.iter().collect();
    refs.sort_by_key(|item| {
        item.get("popularityRank")
            .and_then(value_f64)
            .map(|n| n as i64)
            .unwrap_or(i64::MAX)
    });
    refs
}

fn normalize_title(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ')
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_popular(src: &SourceDef, json: &Value, page: u32) -> (Vec<Manga>, bool) {
    let items = json
        .pointer("/pageProps/series")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let sorted = sorted_by_popularity(items);
    let (slice, more) = page_of(&sorted, page);
    let list = slice
        .into_iter()
        .filter_map(|item| series_from_item(src, item))
        .collect();
    (list, more)
}

fn parse_latest(src: &SourceDef, json: &Value, page: u32) -> (Vec<Manga>, bool) {
    let items = json
        .pointer("/pageProps/allSeries")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let (slice, more) = page_of(items, page);
    let list = slice
        .iter()
        .filter_map(|item| series_from_item(src, item))
        .collect();
    (list, more)
}

fn parse_search(src: &SourceDef, json: &Value, page: u32, query: &str) -> (Vec<Manga>, bool) {
    let needle = normalize_title(query);
    if needle.is_empty() {
        return (Vec::new(), false);
    }
    let items = json
        .pointer("/pageProps/series")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let sorted = sorted_by_popularity(items);
    let matches: Vec<&Value> = sorted
        .into_iter()
        .filter(|item| {
            let title = value_text(item.get("title").unwrap_or(&Value::Null));
            normalize_title(&title).contains(&needle)
        })
        .collect();
    let (slice, more) = page_of(&matches, page);
    let list = slice
        .into_iter()
        .filter_map(|item| series_from_item(src, item))
        .collect();
    (list, more)
}

pub async fn listing(
    http: &NativeHttp,
    src: &SourceDef,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<(Vec<Manga>, bool), String> {
    let page = page.max(1);
    match mode {
        Mode::Popular | Mode::Search => {
            let json = data_json(http, "browse", "").await?;
            Ok(match mode {
                Mode::Popular => parse_popular(src, &json, page),
                _ => parse_search(src, &json, page, query),
            })
        }
        Mode::Latest => {
            let json = data_json(http, "latest", "").await?;
            Ok(parse_latest(src, &json, page))
        }
    }
}

fn join_names(value: Option<&Value>) -> Option<String> {
    let mut names: Vec<String> = Vec::new();
    match value {
        Some(Value::Array(items)) => {
            for item in items {
                let s = value_text(item);
                if !s.is_empty() && !names.iter().any(|x| x == &s) {
                    names.push(s);
                }
            }
        }
        Some(v) => {
            let s = value_text(v);
            if !s.is_empty() {
                names.push(s);
            }
        }
        None => {}
    }
    (!names.is_empty()).then(|| names.join(", "))
}

fn parse_details(src: &SourceDef, json: &Value) -> Option<Manga> {
    let series = json.pointer("/pageProps/series")?;
    let id = value_text(series.get("series_id").unwrap_or(&Value::Null));
    let title = value_text(series.get("title").unwrap_or(&Value::Null));
    if id.is_empty() || title.is_empty() {
        return None;
    }
    let url = format!("{BASE}series/{id}");
    let mut genres: Vec<String> = Vec::new();
    let mut add = |raw: &str| {
        let name = raw.trim();
        if !name.is_empty() && !genres.iter().any(|g| g.eq_ignore_ascii_case(name)) {
            genres.push(name.to_string());
        }
    };
    add(&value_text(series.get("type").unwrap_or(&Value::Null)));
    if let Some(tags) = series
        .get("tags")
        .or_else(|| series.get("categories"))
        .and_then(Value::as_array)
    {
        for tag in tags {
            add(&value_text(tag));
        }
    }
    let description = value_text(series.get("description").unwrap_or(&Value::Null));
    let description = if description.is_empty() {
        None
    } else {
        let plain = text_of(&description);
        (!plain.is_empty()).then_some(plain)
    };
    Some(Manga {
        id: hash_id(&url),
        source_id: src.id as i64,
        title,
        thumbnail_url: cover_url(series),
        author: join_names(series.get("author")),
        artist: join_names(series.get("artist")),
        description,
        genre: genres,
        status: value_text(series.get("status").unwrap_or(&Value::Null)).to_ascii_lowercase(),
        in_library: false,
        url,
    })
}

fn series_id_from_url(url: &str) -> Option<String> {
    let after = url.split("/series/").nth(1)?;
    let id = after.split(['/', '?', '#']).next().unwrap_or("").trim();
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_string())
}

pub async fn details(http: &NativeHttp, src: &SourceDef, url: &str) -> Result<Manga, String> {
    let id =
        series_id_from_url(url).ok_or_else(|| "Flame Comics: malformed series URL".to_string())?;
    let json = data_json(http, &format!("series/{id}"), &format!("?id={id}")).await?;
    parse_details(src, &json).ok_or_else(|| "Flame Comics: malformed series details".to_string())
}

fn parse_chapters(series_id: &str, json: &Value) -> Vec<Chapter> {
    let items = json
        .pointer("/pageProps/chapters")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut out = Vec::new();
    for c in items {
        let token = value_text(c.get("token").unwrap_or(&Value::Null));
        let Some(number) = c.get("chapter").and_then(value_f64) else {
            continue;
        };
        if token.is_empty() {
            continue;
        }
        let series = {
            let n = value_text(c.get("series_id").unwrap_or(&Value::Null));
            if n.is_empty() {
                series_id.to_string()
            } else {
                n
            }
        };
        let num = number_text(number as f32);
        let title = value_text(c.get("title").unwrap_or(&Value::Null));
        let name = if title.is_empty() {
            format!("Chapter {num}")
        } else {
            format!("Chapter {num} - {title}")
        };
        let url = format!("{BASE}series/{series}/{token}");
        out.push(chapter_row(url, name, number as f32, out.len(), 0, None));
    }
    out
}

pub async fn chapters(
    http: &NativeHttp,
    _src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let id =
        series_id_from_url(url).ok_or_else(|| "Flame Comics: malformed series URL".to_string())?;
    let json = data_json(http, &format!("series/{id}"), &format!("?id={id}")).await?;
    let list = parse_chapters(&id, &json);
    if list.is_empty() {
        return Err("Flame Comics: no chapters found for this title".to_string());
    }
    Ok(list)
}

fn parse_chapter_ref(url: &str) -> Option<(&str, &str)> {
    let after = url.split("/series/").nth(1)?;
    let after = after.split(['?', '#']).next()?.trim_end_matches('/');
    let (series, token) = after.split_once('/')?;
    if series.is_empty()
        || token.is_empty()
        || token.contains('/')
        || !series.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((series, token))
}

fn parse_pages(json: &Value) -> Result<Vec<String>, String> {
    let chapter = json
        .pointer("/pageProps/chapter")
        .ok_or_else(|| "Flame Comics: chapter payload was missing".to_string())?;
    let series = value_text(chapter.get("series_id").unwrap_or(&Value::Null));
    let token = value_text(chapter.get("token").unwrap_or(&Value::Null));
    let release = value_text(chapter.get("release_date").unwrap_or(&Value::Null));
    let Some(images) = chapter.get("images").and_then(Value::as_object) else {
        return Err("Flame Comics: chapter has no image list".to_string());
    };
    if series.is_empty() || token.is_empty() {
        return Err("Flame Comics: chapter payload was incomplete".to_string());
    }
    // serde_json's default map is sorted lexicographically ("0", "1", "10"),
    // so restore the server's numeric page order explicitly.
    let mut entries: Vec<(u64, &String, String)> = images
        .iter()
        .filter_map(|(key, value)| {
            let name = value
                .get("name")
                .map(value_text)
                .filter(|s| !s.is_empty())?;
            Some((key.parse::<u64>().unwrap_or(u64::MAX), key, name))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    let pages = entries
        .into_iter()
        .map(|(_, _, name)| {
            format!(
                "{CDN}/{series}/{token}/{}?{release}",
                query_encode(&name).replace("%2F", "/")
            )
        })
        .collect::<Vec<_>>();
    if pages.is_empty() {
        return Err("Flame Comics: chapter has no pages".to_string());
    }
    Ok(pages)
}

pub async fn pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let (series, token) =
        parse_chapter_ref(url).ok_or_else(|| "Flame Comics: malformed chapter URL".to_string())?;
    let json = data_json(
        http,
        &format!("series/{series}/{token}"),
        &format!("?id={series}&token={token}"),
    )
    .await?;
    parse_pages(&json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn source() -> &'static SourceDef {
        crate::native::registry()
            .iter()
            .find(|s| s.name == "Flame Comics")
            .unwrap()
    }

    #[test]
    fn build_id_is_extracted_and_validated() {
        assert_eq!(
            parse_build_id(r#"<script>{"buildId":"6dQNV_FT-1","other":1}</script>"#).as_deref(),
            Some("6dQNV_FT-1")
        );
        assert!(parse_build_id(r#"{"buildId":""}"#).is_none());
        assert!(parse_build_id("no data").is_none());
    }

    #[test]
    fn popular_is_ranked_and_paginated_locally() {
        let mut series = Vec::new();
        for rank in (1..=25).rev() {
            series.push(json!({
                "series_id": rank,
                "title": format!("Series {rank}"),
                "cover": "thumbnail.webp",
                "last_edit": 123,
                "popularityRank": rank
            }));
        }
        let json = json!({"pageProps": {"series": series}});
        let (first, more1) = parse_popular(source(), &json, 1);
        assert_eq!(first.len(), 20);
        assert_eq!(first[0].title, "Series 1");
        assert!(first[0]
            .thumbnail_url
            .contains("/series/1/thumbnail.webp?123"));
        assert!(more1);
        let (second, more2) = parse_popular(source(), &json, 2);
        assert_eq!(second.len(), 5);
        assert_eq!(second[4].title, "Series 25");
        assert!(!more2);
        assert!(parse_popular(source(), &json, 3).0.is_empty());
    }

    #[test]
    fn chapters_and_images_keep_numeric_order() {
        let json = json!({"pageProps": {"chapters": [
            {"chapter": "23.00", "title": "Latest", "series_id": 165, "token": "tok23"},
            {"chapter": 22.5, "title": null, "series_id": 165, "token": "tok22"}
        ]}});
        let list = parse_chapters("165", &json);
        assert_eq!(list[0].name, "Chapter 23 - Latest");
        assert_eq!(list[0].url, "https://flamecomics.xyz/series/165/tok23");
        assert_eq!(list[1].chapter_number, 22.5);
        assert_eq!(list[1].name, "Chapter 22.5");

        let json = json!({"pageProps": {"chapter": {
            "series_id": 165, "token": "tok23", "release_date": 1793849382,
            "images": {"10": {"name": "10.jpg"}, "2": {"name": "2.jpg"}, "0": {"name": "0.jpg"}}
        }}});
        let pages = parse_pages(&json).unwrap();
        assert!(pages[0].ends_with("/tok23/0.jpg?1793849382"));
        assert!(pages[1].ends_with("/tok23/2.jpg?1793849382"));
        assert!(pages[2].ends_with("/tok23/10.jpg?1793849382"));
    }
}
