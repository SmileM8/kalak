//! MangaDot — the public JSON API behind mangadot.to.
//!
//! Listings, search, details, chapters and image manifests are all JSON.
//! The image-manifest endpoint requires the chapter page as Referer. English
//! uploads often include several scan groups for the same chapter number, so
//! we keep the upload with the most pages (newest upload breaks ties).

use super::{
    absolute_url, chapter_row, number_text, query_encode, query_param, value_f64, value_text,
};
use crate::model::{Chapter, Manga};
use crate::native::popular::basic_manga;
use crate::native::{hash_id, Mode, NativeHttp, SourceDef};
use serde_json::Value;
use std::collections::HashMap;

const BASE: &str = "https://mangadot.to/";

fn manga_url(id: &str) -> String {
    format!("{BASE}manga/{id}")
}

fn thumbnail(raw: &str) -> String {
    absolute_url(BASE, raw)
}

fn parse_listing(src: &SourceDef, json: &Value) -> (Vec<Manga>, bool) {
    let items = json
        .get("manga_list")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let list: Vec<Manga> = items
        .iter()
        .filter_map(|item| {
            let id = value_text(item.get("id").unwrap_or(&Value::Null));
            let title = value_text(item.get("title").unwrap_or(&Value::Null));
            if id.is_empty() || title.is_empty() {
                return None;
            }
            let photo = value_text(item.get("photo").unwrap_or(&Value::Null));
            Some(basic_manga(src, manga_url(&id), title, thumbnail(&photo)))
        })
        .collect();
    let current = json.pointer("/pagination/current_page").and_then(value_f64);
    let total = json.pointer("/pagination/total_pages").and_then(value_f64);
    let cursor = json
        .pointer("/pagination/next_cursor")
        .map(value_text)
        .unwrap_or_default();
    let has_more = !list.is_empty()
        && (matches!((current, total), (Some(c), Some(t)) if c < t)
            || (current.is_none() && total.is_none() && !cursor.is_empty()));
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
    let mut url = format!("{BASE}api/search?lang=en&page={page}&limit=56&adult=0");
    match mode {
        Mode::Popular => url.push_str("&sortBy=tracked&sortOrder=desc"),
        Mode::Latest => url.push_str("&sortBy=latest&sortOrder=desc"),
        Mode::Search => {
            let q = query.trim();
            if q.is_empty() {
                return Ok((Vec::new(), false));
            }
            url.push_str(&format!("&search={}", query_encode(q)));
        }
    }
    let json = http
        .get_json(&url, Some(BASE))
        .await
        .map_err(|e| format!("MangaDot: {e}"))?;
    Ok(parse_listing(src, &json))
}

fn collect_people(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Array(items) => {
            for item in items {
                collect_people(item, out);
            }
        }
        // The live API returns author/artist arrays as JSON-encoded strings:
        // "authors": "[\"Sing-Shong\"]". Accept both that and real arrays.
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with('[') {
                if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                    if parsed.is_array() {
                        collect_people(&parsed, out);
                        return;
                    }
                }
            }
            if !trimmed.is_empty() && !out.iter().any(|x| x == trimmed) {
                out.push(trimmed.to_string());
            }
        }
        Value::Object(map) => {
            if let Some(name) = map.get("name") {
                collect_people(name, out);
            }
        }
        _ => {}
    }
}

fn people_names(v: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(v) = v {
        collect_people(v, &mut out);
    }
    out
}

fn parse_details(src: &SourceDef, json: &Value) -> Option<Manga> {
    let m = json.get("manga")?;
    let id = value_text(m.get("id").unwrap_or(&Value::Null));
    let title = value_text(m.get("title").unwrap_or(&Value::Null));
    if id.is_empty() || title.is_empty() {
        return None;
    }
    let url = manga_url(&id);
    let mut genres: Vec<String> = Vec::new();
    let origin_label = match value_text(m.get("country_of_origin").unwrap_or(&Value::Null)).as_str()
    {
        "KR" => "Manhwa",
        "JP" => "Manga",
        "CN" => "Manhua",
        "EN" => "OEL",
        _ => "",
    };
    let mut add = |name: &str| {
        let name = name.trim();
        if !name.is_empty() && !genres.iter().any(|g| g.eq_ignore_ascii_case(name)) {
            genres.push(name.to_string());
        }
    };
    add(origin_label);
    if let Some(list) = m.get("genres").and_then(Value::as_array) {
        for g in list {
            add(&value_text(g));
        }
    }
    if let Some(categories) = m.get("tags").and_then(Value::as_array) {
        for cat in categories {
            if let Some(tags) = cat.get("tags").and_then(Value::as_array) {
                for tag in tags {
                    add(&value_text(tag.get("name").unwrap_or(tag)));
                }
            }
        }
    }
    let author = people_names(m.get("authors"));
    let artist = people_names(m.get("artists"));
    let description = value_text(m.get("description").unwrap_or(&Value::Null));
    Some(Manga {
        id: hash_id(&url),
        source_id: src.id as i64,
        title,
        thumbnail_url: thumbnail(&value_text(m.get("photo").unwrap_or(&Value::Null))),
        author: (!author.is_empty()).then(|| author.join(", ")),
        artist: (!artist.is_empty()).then(|| artist.join(", ")),
        description: (!description.is_empty()).then_some(description),
        genre: genres,
        status: value_text(m.get("status").unwrap_or(&Value::Null)).to_ascii_lowercase(),
        in_library: false,
        url,
    })
}

fn manga_id_from_url(url: &str) -> Option<&str> {
    let after = url.split("/manga/").nth(1)?;
    let id = after.split(['/', '?', '#']).next().unwrap_or("").trim();
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

pub async fn details(http: &NativeHttp, src: &SourceDef, url: &str) -> Result<Manga, String> {
    let id = manga_id_from_url(url).ok_or_else(|| "MangaDot: malformed manga URL".to_string())?;
    let json = http
        .get_json(&format!("{BASE}api/manga/{id}"), Some(BASE))
        .await
        .map_err(|e| format!("MangaDot: {e}"))?;
    parse_details(src, &json).ok_or_else(|| "MangaDot: malformed manga details".to_string())
}

fn clean_chapter_title(title: &str, number: f32) -> String {
    let title = title.trim();
    if title.is_empty() {
        return format!("Chapter {}", number_text(number));
    }
    if let Some(stem) = title.strip_suffix(".0") {
        if stem.ends_with(|c: char| c.is_ascii_digit()) {
            return stem.to_string();
        }
    }
    title.to_string()
}

fn parse_chapters(json: &Value) -> Vec<Chapter> {
    let items = json.as_array().map(Vec::as_slice).unwrap_or(&[]);
    // number key -> (page count, date_added, chapter)
    let mut chosen: HashMap<i64, (i32, String, Chapter)> = HashMap::new();
    for c in items {
        let language = value_text(c.get("language").unwrap_or(&Value::Null));
        if !language.is_empty() && !language.eq_ignore_ascii_case("en") {
            continue;
        }
        let id = value_text(c.get("id").unwrap_or(&Value::Null));
        if id.is_empty() {
            continue;
        }
        let number = c.get("chapter_number").and_then(value_f64).unwrap_or(0.0) as f32;
        let key = (number * 1000.0).round() as i64;
        let source = {
            let s = value_text(c.get("source").unwrap_or(&Value::Null));
            if s.is_empty() {
                "user".to_string()
            } else {
                s
            }
        };
        let url = format!("{BASE}chapter/{id}?source={source}");
        let name = clean_chapter_title(
            &value_text(c.get("chapter_title").unwrap_or(&Value::Null)),
            number,
        );
        let page_count = c
            .get("page_count")
            .and_then(value_f64)
            .map(|n| n.max(0.0) as i32)
            .unwrap_or(0);
        let scanlator = {
            let s = value_text(c.get("group_name").unwrap_or(&Value::Null));
            (!s.is_empty()).then_some(s)
        };
        let date = value_text(c.get("date_added").unwrap_or(&Value::Null));
        let chapter = chapter_row(url, name, number, 0, page_count, scanlator);
        let replace = match chosen.get(&key) {
            None => true,
            Some((best_pages, best_date, _)) => {
                page_count > *best_pages || (page_count == *best_pages && date > *best_date)
            }
        };
        if replace {
            chosen.insert(key, (page_count, date, chapter));
        }
    }
    let mut list: Vec<Chapter> = chosen.into_values().map(|(_, _, c)| c).collect();
    // Newest chapter first; equal numbers keep a deterministic title order.
    list.sort_by(|a, b| {
        b.chapter_number
            .partial_cmp(&a.chapter_number)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    for (i, c) in list.iter_mut().enumerate() {
        c.source_order = i as i32;
    }
    list
}

pub async fn chapters(
    http: &NativeHttp,
    _src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let id = manga_id_from_url(url).ok_or_else(|| "MangaDot: malformed manga URL".to_string())?;
    let json = http
        .get_json(
            &format!("{BASE}api/manga/{id}/chapters/list?lang=en"),
            Some(BASE),
        )
        .await
        .map_err(|e| format!("MangaDot: {e}"))?;
    let list = parse_chapters(&json);
    if list.is_empty() {
        return Err("MangaDot: no English chapters found for this title".to_string());
    }
    Ok(list)
}

fn chapter_id_from_url(url: &str) -> Option<&str> {
    let after = url.split("/chapter/").nth(1)?;
    let id = after.split(['/', '?', '#']).next().unwrap_or("").trim();
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

fn parse_pages(json: &Value) -> Result<Vec<String>, String> {
    let images = json
        .get("images")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut out = Vec::with_capacity(images.len());
    for image in images {
        let raw = match image {
            Value::String(s) => s.trim(),
            _ => image
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim(),
        };
        if raw.is_empty() {
            continue;
        }
        out.push(absolute_url(BASE, raw));
    }
    if out.is_empty() {
        return Err("MangaDot: this chapter has no pages".to_string());
    }
    Ok(out)
}

pub async fn pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let chapter_url = url.trim();
    let id = chapter_id_from_url(chapter_url)
        .ok_or_else(|| "MangaDot: malformed chapter URL".to_string())?;
    let source = query_param(chapter_url, "source").unwrap_or("user");
    let segment = if source.eq_ignore_ascii_case("user") {
        "uploads"
    } else {
        "chapters"
    };
    let json = http
        .get_json(
            &format!("{BASE}api/{segment}/{id}/images"),
            Some(chapter_url),
        )
        .await
        .map_err(|e| format!("MangaDot: {e}"))?;
    parse_pages(&json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn source() -> &'static SourceDef {
        crate::native::registry()
            .iter()
            .find(|s| s.name == "MangaDot")
            .unwrap()
    }

    #[test]
    fn listing_uses_tracking_pagination_and_absolute_covers() {
        let json = json!({
            "manga_list": [{"id": 175, "title": "Omniscient Reader’s Viewpoint", "photo": "/uploads/cover.webp"}],
            "pagination": {"current_page": 1, "total_pages": 2, "next_cursor": "abc"}
        });
        let (list, more) = parse_listing(source(), &json);
        assert!(more);
        assert_eq!(list[0].url, "https://mangadot.to/manga/175");
        assert_eq!(
            list[0].thumbnail_url,
            "https://mangadot.to/uploads/cover.webp"
        );
        assert_eq!(list[0].source_id, source().id as i64);
    }

    #[test]
    fn details_decode_people_genres_and_tags() {
        let json = json!({"manga": {
            "id": 175, "title": "Omniscient Reader’s Viewpoint", "photo": "/uploads/cover.webp",
            "description": "A story.", "status": "Ongoing", "country_of_origin": "KR",
            "authors": "[\"Sing-Shong\", \"Second Author\"]", "artists": ["3B2S"],
            "genres": ["Action", "Fantasy"],
            "tags": [{"category": "Themes", "tags": [{"name": "Survival"}, {"name": "Action"}]}]
        }});
        let m = parse_details(source(), &json).unwrap();
        assert_eq!(m.author.as_deref(), Some("Sing-Shong, Second Author"));
        assert_eq!(m.artist.as_deref(), Some("3B2S"));
        assert_eq!(m.genre, vec!["Manhwa", "Action", "Fantasy", "Survival"]);
        assert_eq!(m.status, "ongoing");
    }

    #[test]
    fn chapters_pick_most_complete_upload_and_order_newest_first() {
        let json = json!([
            {"id": 1, "chapter_number": 0, "chapter_title": "Chapter 0", "language": "en", "source": "user", "page_count": 7, "group_name": "Short", "date_added": "2026-12-05"},
            {"id": 2, "chapter_number": 0, "chapter_title": "Chapter 0", "language": "en", "source": "user", "page_count": 64, "group_name": "Complete", "date_added": "2026-12-04"},
            {"id": 3, "chapter_number": 321.0, "chapter_title": "Chapter 321.0", "language": "en", "source": "chapters", "page_count": 12, "date_added": "2026-12-22"},
            {"id": 4, "chapter_number": 321, "chapter_title": "Chapter 321", "language": "en", "source": "user", "page_count": 25, "date_added": "2026-12-20"},
            {"id": 5, "chapter_number": 2, "chapter_title": "Deux", "language": "fr", "page_count": 30}
        ]);
        let list = parse_chapters(&json);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].chapter_number, 321.0);
        assert_eq!(list[0].name, "Chapter 321");
        assert_eq!(list[0].page_count, 25);
        assert_eq!(list[0].url, "https://mangadot.to/chapter/4?source=user");
        assert_eq!(list[1].chapter_number, 0.0);
        assert_eq!(list[1].scanlator.as_deref(), Some("Complete"));
        assert_eq!(list[0].source_order, 0);
    }

    #[test]
    fn page_manifest_uris_are_resolved_against_the_site() {
        let json = json!({"images": [{"url": "/chapters/manga_175/chapter_0_en_g1/001.webp"}, {"url": "https://cdn.example/002.webp"}]});
        assert_eq!(
            parse_pages(&json).unwrap(),
            vec![
                "https://mangadot.to/chapters/manga_175/chapter_0_en_g1/001.webp",
                "https://cdn.example/002.webp"
            ]
        );
        assert_eq!(
            chapter_id_from_url("https://mangadot.to/chapter/4?source=user"),
            Some("4")
        );
    }
}
