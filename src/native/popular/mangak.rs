//! MangaK (the current MangaBuddy network, mangak.io).
//!
//! Listings, search, details and chapter indexes are plain JSON on
//! api.mangak.io. Reader pages are server-rendered Next.js documents whose
//! `__NEXT_DATA__` payload contains the complete page list.

use super::{
    absolute_url, chapter_number_from_label, chapter_row, query_encode, value_bool, value_text,
};
use crate::model::{Chapter, Manga};
use crate::native::popular::basic_manga;
use crate::native::{hash_id, Mode, NativeHttp, SourceDef};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

const BASE: &str = "https://mangak.io/";
const API: &str = "https://api.mangak.io";
const PAGE_LIMIT: u32 = 24;

fn canonical_url(item: &Value) -> Option<String> {
    let raw = value_text(item.get("url").unwrap_or(&Value::Null));
    if !raw.is_empty() {
        return Some(absolute_url(BASE, &raw));
    }
    let id = value_text(item.get("id").unwrap_or(&Value::Null));
    let slug = value_text(item.get("slug").unwrap_or(&Value::Null));
    (!id.is_empty() && !slug.is_empty()).then(|| format!("{BASE}titles/{id}-{slug}"))
}

fn parse_listing(src: &SourceDef, json: &Value) -> Result<(Vec<Manga>, bool), String> {
    if json.get("success").map(value_bool) == Some(false) {
        return Err(format!(
            "MangaK: {}",
            json.get("message")
                .map(value_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "search request failed".to_string())
        ));
    }
    let items = json
        .pointer("/data/items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let list = items
        .iter()
        .filter_map(|item| {
            let title = value_text(item.get("name").unwrap_or(&Value::Null));
            let url = canonical_url(item)?;
            if title.is_empty() {
                return None;
            }
            let cover = absolute_url(BASE, &value_text(item.get("cover").unwrap_or(&Value::Null)));
            Some(basic_manga(src, url, title, cover))
        })
        .collect();
    let has_more = json
        .pointer("/data/pagination/has_next")
        .map(value_bool)
        .unwrap_or(false);
    Ok((list, has_more))
}

pub async fn listing(
    http: &NativeHttp,
    src: &SourceDef,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<(Vec<Manga>, bool), String> {
    let page = page.max(1);
    let mut url = format!("{API}/titles/search?page={page}&limit={PAGE_LIMIT}");
    match mode {
        Mode::Popular => url.push_str("&sort=views_today"),
        Mode::Latest => url.push_str("&sort=latest"),
        Mode::Search => {
            let q = query.trim();
            if q.is_empty() {
                return Ok((Vec::new(), false));
            }
            url.push_str(&format!("&q={}", query_encode(q)));
        }
    }
    let json = http
        .get_json(&url, Some(BASE))
        .await
        .map_err(|e| format!("MangaK: {e}"))?;
    parse_listing(src, &json)
}

fn names(value: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Some(Value::Array(items)) = value else {
        return out;
    };
    for item in items {
        let name = item
            .get("name")
            .map(value_text)
            .unwrap_or_else(|| value_text(item));
        if !name.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
            out.push(name);
        }
    }
    out
}

fn capitalized(s: &str) -> String {
    let mut chars = s.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn parse_details(src: &SourceDef, json: &Value) -> Option<Manga> {
    if json.get("success").map(value_bool) == Some(false) {
        return None;
    }
    let title = json.pointer("/data/title")?;
    let name = value_text(title.get("name").unwrap_or(&Value::Null));
    let url = canonical_url(title)?;
    if name.is_empty() {
        return None;
    }
    let mut genres: Vec<String> = Vec::new();
    let mut add = |raw: &str| {
        let raw = raw.trim();
        if !raw.is_empty() && !genres.iter().any(|g| g.eq_ignore_ascii_case(raw)) {
            genres.push(raw.to_string());
        }
    };
    let kind = title
        .get("type")
        .map(|v| {
            v.get("name")
                .map(value_text)
                .unwrap_or_else(|| value_text(v))
        })
        .unwrap_or_default();
    if !kind.is_empty() && !kind.eq_ignore_ascii_case("other") {
        add(&capitalized(&kind));
    }
    for key in ["demographics", "formats", "genres"] {
        for genre in names(title.get(key)) {
            add(&genre);
        }
    }
    let authors = names(title.get("authors"));
    let artists = names(title.get("artists"));
    let summary = value_text(title.get("summary").unwrap_or(&Value::Null));
    Some(Manga {
        id: hash_id(&url),
        source_id: src.id as i64,
        title: name,
        thumbnail_url: absolute_url(
            BASE,
            &value_text(title.get("cover").unwrap_or(&Value::Null)),
        ),
        author: (!authors.is_empty()).then(|| authors.join(", ")),
        artist: (!artists.is_empty()).then(|| artists.join(", ")),
        description: (!summary.is_empty()).then_some(summary),
        genre: genres,
        status: value_text(title.get("status").unwrap_or(&Value::Null)).to_ascii_lowercase(),
        in_library: false,
        url,
    })
}

fn title_id_from_url(url: &str) -> Option<&str> {
    let after = url.split("/titles/").nth(1)?;
    let first = after.split(['/', '?', '#']).next().unwrap_or("");
    let id = first.split('-').next().unwrap_or("");
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(id)
}

pub async fn details(http: &NativeHttp, src: &SourceDef, url: &str) -> Result<Manga, String> {
    let id = title_id_from_url(url).ok_or_else(|| "MangaK: malformed title URL".to_string())?;
    let json = http
        .get_json(&format!("{API}/titles/{id}"), Some(BASE))
        .await
        .map_err(|e| format!("MangaK: {e}"))?;
    parse_details(src, &json).ok_or_else(|| "MangaK: malformed title details".to_string())
}

fn parse_chapters(json: &Value) -> Vec<Chapter> {
    if json.get("success").map(value_bool) == Some(false) {
        return Vec::new();
    }
    let items = json
        .pointer("/data/chapters")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut out = Vec::new();
    for c in items {
        let raw_url = value_text(c.get("url").unwrap_or(&Value::Null));
        if raw_url.is_empty() {
            continue;
        }
        let url = absolute_url(BASE, &raw_url);
        let name = value_text(c.get("name").unwrap_or(&Value::Null));
        let slug = value_text(c.get("slug").unwrap_or(&Value::Null));
        let number = chapter_number_from_label(&name)
            .or_else(|| chapter_number_from_label(&slug))
            .unwrap_or(0.0);
        let name = if name.is_empty() {
            format!("Chapter {}", super::number_text(number))
        } else {
            name
        };
        out.push(chapter_row(url, name, number, out.len(), 0, None));
    }
    out
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub async fn chapters(
    http: &NativeHttp,
    _src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let id = title_id_from_url(url).ok_or_else(|| "MangaK: malformed title URL".to_string())?;
    let json = http
        .get_json(
            &format!("{API}/titles/{id}/chapters?cv={}", now_millis()),
            Some(BASE),
        )
        .await
        .map_err(|e| format!("MangaK: {e}"))?;
    let list = parse_chapters(&json);
    if list.is_empty() {
        return Err("MangaK: no chapters found for this title".to_string());
    }
    Ok(list)
}

fn next_data(html: &str) -> Option<Value> {
    let marker = html.find("id=\"__NEXT_DATA__\"")?;
    let open = html[marker..].find('>')? + marker + 1;
    let close = html[open..].find("</script>")? + open;
    serde_json::from_str(&html[open..close]).ok()
}

fn parse_pages(json: &Value) -> Result<Vec<String>, String> {
    let chapter = json
        .pointer("/props/pageProps/initialChapter")
        .ok_or_else(|| "MangaK: reader payload was missing".to_string())?;
    let mut out: Vec<String> = Vec::new();
    if let Some(pages) = chapter.get("pages").and_then(Value::as_array) {
        for page in pages {
            let raw = value_text(page.get("url").unwrap_or(page));
            if !raw.is_empty() {
                out.push(absolute_url(BASE, &raw));
            }
        }
    }
    if out.is_empty() {
        if let Some(images) = chapter.get("images").and_then(Value::as_array) {
            for image in images {
                let raw = value_text(image.get("url").unwrap_or(image));
                if !raw.is_empty() {
                    out.push(absolute_url(BASE, &raw));
                }
            }
        }
    }
    if out.is_empty() {
        return Err("MangaK: this chapter has no pages".to_string());
    }
    Ok(out)
}

pub async fn pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let chapter_url = url.trim();
    let tail = chapter_url
        .split("/titles/")
        .nth(1)
        .and_then(|s| s.split(['?', '#']).next())
        .and_then(|s| s.trim_end_matches('/').split_once('/'));
    if tail.map(|(manga, chapter)| manga.is_empty() || chapter.is_empty()) != Some(false) {
        return Err("MangaK: malformed chapter URL".to_string());
    }
    let html = http
        .get(chapter_url, Some(BASE))
        .await
        .map_err(|e| format!("MangaK: {e}"))?;
    let json = next_data(&html)
        .ok_or_else(|| "MangaK: reader page did not contain chapter data".to_string())?;
    parse_pages(&json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn source() -> &'static SourceDef {
        crate::native::registry()
            .iter()
            .find(|s| s.name == "MangaK")
            .unwrap()
    }

    #[test]
    fn listing_and_details_parse_mangak_envelopes() {
        let json = json!({
            "success": true,
            "data": {
                "items": [{
                    "id": "z8dqVbMY", "name": "Example", "slug": "example",
                    "url": "/titles/z8dqVbMY-example", "cover": "https://rx.example/cover.webp"
                }],
                "pagination": {"has_next": true}
            }
        });
        let (list, more) = parse_listing(source(), &json).unwrap();
        assert!(more);
        assert_eq!(list[0].url, "https://mangak.io/titles/z8dqVbMY-example");
        assert_eq!(title_id_from_url(&list[0].url), Some("z8dqVbMY"));

        let detail = json!({"success": true, "data": {"title": {
            "id": "z8dqVbMY", "name": "Example", "slug": "example",
            "url": "/titles/z8dqVbMY-example", "cover": "https://rx.example/cover.webp",
            "summary": "Summary.", "status": "Ongoing", "type": {"name": "manhwa"},
            "demographics": [], "formats": [{"name": "Long Strip"}],
            "genres": [{"name": "Action"}],
            "authors": [{"name": "Writer A"}, {"name": "Writer B"}],
            "artists": [{"name": "Artist One"}]
        }}});
        let m = parse_details(source(), &detail).unwrap();
        assert_eq!(m.author.as_deref(), Some("Writer A, Writer B"));
        assert_eq!(m.artist.as_deref(), Some("Artist One"));
        assert_eq!(m.genre, vec!["Manhwa", "Long Strip", "Action"]);
        assert_eq!(m.status, "ongoing");
        assert!(parse_listing(source(), &json!({"success": false, "message": "no"})).is_err());
    }

    #[test]
    fn chapters_use_canonical_urls_and_real_numbers() {
        let json = json!({"success": true, "data": {"chapters": [
            {"id": "DQMJjrPD", "url": "/titles/z8dqVbMY-example/DQMJjrPD-chapter-15", "name": "Chapter 15", "slug": "chapter-15", "number": 16},
            {"id": "abc12345", "url": "/titles/z8dqVbMY-example/abc12345-prologue", "name": "Prologue", "slug": "prologue", "number": 1}
        ]}});
        let list = parse_chapters(&json);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].chapter_number, 15.0);
        assert_eq!(
            list[0].url,
            "https://mangak.io/titles/z8dqVbMY-example/DQMJjrPD-chapter-15"
        );
        assert_eq!(list[1].chapter_number, 0.0);
    }

    #[test]
    fn next_data_pages_and_images_fallback_decode() {
        let doc = json!({"props": {"pageProps": {"initialChapter": {
            "pages": [{"url": "https://rx.qvzre.org/1.webp"}, {"url": "https://tx.example/2.webp"}]
        }}}});
        let html = format!(
            "<html><body><script id=\"__NEXT_DATA__\" type=\"application/json\">{doc}</script></body></html>"
        );
        let parsed = next_data(&html).unwrap();
        assert_eq!(
            parse_pages(&parsed).unwrap(),
            vec!["https://rx.qvzre.org/1.webp", "https://tx.example/2.webp"]
        );
        let images = json!({"props": {"pageProps": {"initialChapter": {"images": ["https://cdn.example/a.jpg"]}}}});
        assert_eq!(
            parse_pages(&images).unwrap(),
            vec!["https://cdn.example/a.jpg"]
        );
    }
}
