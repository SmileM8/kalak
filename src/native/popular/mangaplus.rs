//! MANGA Plus by SHUEISHA — official English catalogue and reader API.
//!
//! The public API speaks protobuf. A small wire-format reader below decodes
//! only the fields kalak needs (no codegen or extra dependency). Page images
//! are XOR-encrypted with a per-chapter key and require the viewer token as a
//! header; [`image_marker`] carries both to `NativeHttp` in the URL fragment.

use super::{absolute_url, chapter_row};
use crate::model::{Chapter, Manga};
use crate::native::{hash_id, Mode, NativeHttp, SourceDef};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const BASE: &str = "https://mangaplus.shueisha.co.jp/";
const API: &str = "https://jumpg-webapi.tokyo-cdn.com/api";
const LANG_ENGLISH: i64 = 0;

// --------------------------------------------------------- protobuf reader

#[derive(Debug, Clone, Copy)]
enum Wire<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed64,
    Fixed32,
}

fn take_varint(input: &mut &[u8]) -> Result<u64, String> {
    let mut value = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let (&byte, rest) = input
            .split_first()
            .ok_or_else(|| "truncated varint".to_string())?;
        *input = rest;
        value |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
    Err("varint is too long".to_string())
}

fn decode_fields(mut input: &[u8]) -> Result<Vec<(u32, Wire<'_>)>, String> {
    let mut out = Vec::new();
    while !input.is_empty() {
        let key = take_varint(&mut input)?;
        let number = (key >> 3) as u32;
        let wire = (key & 7) as u8;
        if number == 0 {
            return Err("invalid field number 0".to_string());
        }
        let value = match wire {
            0 => Wire::Varint(take_varint(&mut input)?),
            1 => {
                if input.len() < 8 {
                    return Err("truncated fixed64".to_string());
                }
                input = &input[8..];
                Wire::Fixed64
            }
            2 => {
                let len = take_varint(&mut input)? as usize;
                if len > input.len() {
                    return Err("truncated length-delimited field".to_string());
                }
                let (value, rest) = input.split_at(len);
                input = rest;
                Wire::Bytes(value)
            }
            5 => {
                if input.len() < 4 {
                    return Err("truncated fixed32".to_string());
                }
                input = &input[4..];
                Wire::Fixed32
            }
            other => return Err(format!("unsupported protobuf wire type {other}")),
        };
        out.push((number, value));
    }
    Ok(out)
}

fn wire_bytes<'a>(fields: &[(u32, Wire<'a>)], number: u32) -> Option<&'a [u8]> {
    fields.iter().find_map(|(n, w)| match (n, w) {
        (n, Wire::Bytes(b)) if *n == number => Some(*b),
        _ => None,
    })
}

fn all_wire_bytes<'a>(fields: &[(u32, Wire<'a>)], number: u32) -> Vec<&'a [u8]> {
    fields
        .iter()
        .filter_map(|(n, w)| match (n, w) {
            (n, Wire::Bytes(b)) if *n == number => Some(*b),
            _ => None,
        })
        .collect()
}

fn wire_varint(fields: &[(u32, Wire<'_>)], number: u32) -> Option<u64> {
    fields.iter().find_map(|(n, w)| match (n, w) {
        (n, Wire::Varint(v)) if *n == number => Some(*v),
        _ => None,
    })
}

fn wire_string(fields: &[(u32, Wire<'_>)], number: u32) -> Option<String> {
    wire_bytes(fields, number).map(|b| String::from_utf8_lossy(b).trim().to_string())
}

fn error_from_top(top: &[(u32, Wire<'_>)]) -> String {
    let Some(error) = wire_bytes(top, 2) else {
        return "the request was rejected".to_string();
    };
    let Ok(error_fields) = decode_fields(error) else {
        return "the request was rejected".to_string();
    };
    // field 2 is the English popup {1: subject, 2: body}
    if let Some(popup) = wire_bytes(&error_fields, 2) {
        if let Ok(p) = decode_fields(popup) {
            for key in [2, 1] {
                if let Some(text) = wire_string(&p, key) {
                    if !text.is_empty() {
                        return text;
                    }
                }
            }
        }
    }
    "the request was rejected".to_string()
}

fn success_field<'a>(bytes: &'a [u8], kind: u32) -> Result<&'a [u8], String> {
    let top = decode_fields(bytes).map_err(|e| format!("MANGA Plus: bad response: {e}"))?;
    let Some(success) = wire_bytes(&top, 1) else {
        return Err(format!("MANGA Plus: {}", error_from_top(&top)));
    };
    let fields = decode_fields(success).map_err(|e| format!("MANGA Plus: bad response: {e}"))?;
    wire_bytes(&fields, kind)
        .ok_or_else(|| "MANGA Plus: response did not include the requested data".to_string())
}

// ------------------------------------------------------------- typed models

#[derive(Debug, Clone)]
struct MpTitle {
    id: u64,
    name: String,
    author: String,
    cover: String,
    lang: i64,
}

fn parse_title(raw: &[u8]) -> Option<MpTitle> {
    let f = decode_fields(raw).ok()?;
    let id = wire_varint(&f, 1).unwrap_or(0);
    if id == 0 {
        return None;
    }
    let name = wire_string(&f, 2).unwrap_or_default();
    let author = wire_string(&f, 3).unwrap_or_default();
    let cover = wire_string(&f, 4).unwrap_or_default();
    let lang = wire_varint(&f, 7).unwrap_or(0) as i64;
    Some(MpTitle {
        id,
        name,
        author,
        cover,
        lang,
    })
}

fn title_url(id: u64) -> String {
    format!("{BASE}titles/{id}")
}

fn title_to_manga(src: &SourceDef, t: &MpTitle) -> Manga {
    let url = title_url(t.id);
    let author = t.author.replace(" / ", ", ");
    Manga {
        id: hash_id(&url),
        source_id: src.id as i64,
        title: t.name.clone(),
        thumbnail_url: absolute_url(BASE, &t.cover),
        author: (!author.is_empty()).then(|| author.clone()),
        artist: (!author.is_empty()).then_some(author),
        genre: Vec::new(),
        status: String::new(),
        in_library: false,
        url,
        ..Default::default()
    }
}

fn push_unique_en(seen: &mut std::collections::HashSet<u64>, out: &mut Vec<MpTitle>, t: MpTitle) {
    if t.lang == LANG_ENGLISH && t.id != 0 && seen.insert(t.id) {
        out.push(t);
    }
}

// --------------------------------------------------------------- API calls

fn session_token() -> &'static str {
    static SESSION: OnceLock<String> = OnceLock::new();
    SESSION.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seed =
            (nanos as u64) ^ ((std::process::id() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mixed = seed ^ seed.rotate_left(29) ^ 0xa076_1d64_78bd_642f;
        let hex = format!("{:016x}{:016x}", mixed, seed.rotate_right(17));
        format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        )
    })
}

async fn api_get(http: &NativeHttp, url: &str) -> Result<Vec<u8>, String> {
    let resp = http
        .client
        .get(url)
        .header("SESSION-TOKEN", session_token())
        .header(reqwest::header::ACCEPT, "application/json, text/plain, */*")
        .header(reqwest::header::REFERER, BASE)
        .send()
        .await
        .map_err(|e| format!("MANGA Plus: {e}"))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("MANGA Plus: {e}"))?
        .to_vec();
    if !status.is_success() {
        let detail = decode_fields(&bytes)
            .map(|top| error_from_top(&top))
            .unwrap_or_else(|_| "request failed".to_string());
        return Err(format!("MANGA Plus: HTTP {status}: {detail}"));
    }
    Ok(bytes)
}

fn parse_ranking(src: &SourceDef, bytes: &[u8]) -> Result<Vec<Manga>, String> {
    let view = success_field(bytes, 37)?;
    let vf = decode_fields(view).map_err(|e| format!("MANGA Plus: bad ranking: {e}"))?;
    let mut seen = std::collections::HashSet::new();
    let mut titles = Vec::new();
    for ranked in all_wire_bytes(&vf, 3) {
        let Ok(rf) = decode_fields(ranked) else {
            continue;
        };
        for raw in all_wire_bytes(&rf, 2) {
            if let Some(t) = parse_title(raw) {
                push_unique_en(&mut seen, &mut titles, t);
            }
        }
    }
    Ok(titles.iter().map(|t| title_to_manga(src, t)).collect())
}

fn updated_item_titles(item: &[(u32, Wire<'_>)], updated: &mut Vec<(u64, Vec<MpTitle>)>) {
    let at = wire_varint(item, 6).unwrap_or(0);
    let mut titles = Vec::new();
    for latest in all_wire_bytes(item, 3) {
        let Ok(lf) = decode_fields(latest) else {
            continue;
        };
        if let Some(raw) = wire_bytes(&lf, 1) {
            if let Some(t) = parse_title(raw) {
                titles.push(t);
            }
        }
    }
    if !titles.is_empty() {
        updated.push((at, titles));
    }
}

fn parse_latest(src: &SourceDef, bytes: &[u8]) -> Result<Vec<Manga>, String> {
    let home = success_field(bytes, 38)?;
    let hf = decode_fields(home).map_err(|e| format!("MANGA Plus: bad home payload: {e}"))?;
    let mut updated: Vec<(u64, Vec<MpTitle>)> = Vec::new();
    for group in all_wire_bytes(&hf, 2) {
        let Ok(gf) = decode_fields(group) else {
            continue;
        };
        for item in all_wire_bytes(&gf, 2) {
            if let Ok(item_fields) = decode_fields(item) {
                updated_item_titles(&item_fields, &mut updated);
            }
        }
    }
    // The featured update is a single UpdatedTitle directly in field 7.
    for featured in all_wire_bytes(&hf, 7) {
        if let Ok(item_fields) = decode_fields(featured) {
            updated_item_titles(&item_fields, &mut updated);
        }
    }
    updated.sort_by(|a, b| b.0.cmp(&a.0)); // stable: ties keep site order
    let mut seen = std::collections::HashSet::new();
    let mut titles = Vec::new();
    for (_, list) in updated {
        for t in list {
            push_unique_en(&mut seen, &mut titles, t);
        }
    }
    Ok(titles.iter().map(|t| title_to_manga(src, t)).collect())
}

fn parse_all_titles(bytes: &[u8]) -> Result<Vec<MpTitle>, String> {
    let view = success_field(bytes, 25)?;
    let vf = decode_fields(view).map_err(|e| format!("MANGA Plus: bad catalogue: {e}"))?;
    let mut seen = std::collections::HashSet::new();
    let mut titles = Vec::new();
    for group in all_wire_bytes(&vf, 1) {
        let Ok(gf) = decode_fields(group) else {
            continue;
        };
        for raw in all_wire_bytes(&gf, 2) {
            if let Some(t) = parse_title(raw) {
                push_unique_en(&mut seen, &mut titles, t);
            }
        }
    }
    Ok(titles)
}

pub async fn listing(
    http: &NativeHttp,
    src: &SourceDef,
    mode: Mode,
    page: u32,
    query: &str,
) -> Result<(Vec<Manga>, bool), String> {
    if page.max(1) > 1 {
        return Ok((Vec::new(), false));
    }
    match mode {
        Mode::Popular => {
            let url = format!("{API}/title_list/rankingV2?lang=eng&type=hottest&clang=eng");
            let bytes = api_get(http, &url).await?;
            Ok((parse_ranking(src, &bytes)?, false))
        }
        Mode::Latest => {
            let url = format!("{API}/web/web_homeV4?lang=eng&clang=eng");
            let bytes = api_get(http, &url).await?;
            Ok((parse_latest(src, &bytes)?, false))
        }
        Mode::Search => {
            let q = query.trim().to_lowercase();
            if q.is_empty() {
                return Ok((Vec::new(), false));
            }
            let url = format!("{API}/title_list/allV2");
            let bytes = api_get(http, &url).await?;
            let list = parse_all_titles(&bytes)?
                .into_iter()
                .filter(|t| {
                    t.name.to_lowercase().contains(&q) || t.author.to_lowercase().contains(&q)
                })
                .map(|t| title_to_manga(src, &t))
                .collect();
            Ok((list, false))
        }
    }
}

async fn title_detail_bytes(http: &NativeHttp, id: &str) -> Result<Vec<u8>, String> {
    let url = format!("{API}/title_detailV3?title_id={id}&clang=eng");
    api_get(http, &url).await
}

fn title_id_from_url(url: &str) -> Option<&str> {
    let id = url
        .split("/titles/")
        .nth(1)?
        .split(['/', '?', '#'])
        .next()?
        .trim();
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

fn chapter_id_from_url(url: &str) -> Option<&str> {
    let id = url
        .split("/viewer/")
        .nth(1)?
        .split(['/', '?', '#'])
        .next()?
        .trim();
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

fn parse_details(src: &SourceDef, url: &str, bytes: &[u8]) -> Result<Manga, String> {
    let detail = success_field(bytes, 8)?;
    let df = decode_fields(detail).map_err(|e| format!("MANGA Plus: bad title details: {e}"))?;
    let raw_title = wire_bytes(&df, 1)
        .and_then(parse_title)
        .ok_or_else(|| "MANGA Plus: title details had no title".to_string())?;
    let mut genres: Vec<String> = Vec::new();
    for raw in all_wire_bytes(&df, 31) {
        if let Ok(gf) = decode_fields(raw) {
            let name = wire_string(&gf, 1).unwrap_or_default();
            if !name.is_empty() && !genres.iter().any(|g| g.eq_ignore_ascii_case(&name)) {
                genres.push(name);
            }
        }
    }
    let schedule = wire_bytes(&df, 32)
        .and_then(|raw| decode_fields(raw).ok())
        .and_then(|lf| wire_varint(&lf, 1))
        .unwrap_or(0);
    let note = wire_string(&df, 8).unwrap_or_default().to_lowercase();
    let status = match schedule {
        8 | 9 => "completed",
        10 => "hiatus",
        _ if note.contains("hiatus")
            || note.contains("suspended")
            || note.contains("suspendid")
            || note.contains("suspendu") =>
        {
            "hiatus"
        }
        _ => "ongoing",
    };
    let overview = wire_string(&df, 3).unwrap_or_default();
    let period = wire_string(&df, 7).unwrap_or_default();
    let description = [overview, period]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut manga = title_to_manga(src, &raw_title);
    manga.id = hash_id(url);
    manga.url = url.to_string();
    manga.description = (!description.is_empty()).then_some(description);
    manga.genre = genres;
    manga.status = status.to_string();
    Ok(manga)
}

pub async fn details(http: &NativeHttp, src: &SourceDef, url: &str) -> Result<Manga, String> {
    let id = title_id_from_url(url).ok_or_else(|| "MANGA Plus: malformed title URL".to_string())?;
    let bytes = title_detail_bytes(http, id).await?;
    parse_details(src, url, &bytes)
}

fn parse_chapters_from_detail(detail: &[u8], now: u64) -> Result<Vec<Chapter>, String> {
    let df = decode_fields(detail).map_err(|e| format!("MANGA Plus: bad chapter list: {e}"))?;
    let mut list = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for group in all_wire_bytes(&df, 28) {
        let Ok(gf) = decode_fields(group) else {
            continue;
        };
        for (_, wire) in gf {
            let Wire::Bytes(raw) = wire else { continue };
            let Ok(cf) = decode_fields(raw) else {
                continue;
            };
            let Some(id) = wire_varint(&cf, 2) else {
                continue;
            };
            if id == 0 || !seen.insert(id) {
                continue;
            }
            // field 4 is the full chapter subtitle/title. It is absent for
            // chapters retired from the viewing window.
            let Some(title) = wire_string(&cf, 4).filter(|s| !s.is_empty()) else {
                continue;
            };
            let expires = wire_varint(&cf, 7).unwrap_or(0);
            if expires > 0 && expires < now {
                continue;
            }
            let short = wire_string(&cf, 3).unwrap_or_default();
            let number = short
                .strip_prefix('#')
                .and_then(|s| s.trim().parse::<f32>().ok())
                .or_else(|| super::chapter_number_from_label(&title))
                .unwrap_or(0.0);
            let url = format!("{BASE}viewer/{id}");
            list.push(chapter_row(
                url,
                title,
                number,
                0,
                0,
                Some("MANGA Plus".to_string()),
            ));
        }
    }
    list.reverse();
    // The API appends unnumbered bonuses after the numbered run; reversing
    // alone would put a #0 extra above the newest chapter. Sort numbered
    // chapters newest-first (stable for ties) and leave extras at the end.
    list.sort_by(|a, b| {
        b.chapter_number
            .partial_cmp(&a.chapter_number)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for (i, c) in list.iter_mut().enumerate() {
        c.source_order = i as i32;
    }
    if list.is_empty() {
        return Err("MANGA Plus: no readable chapters are available for this title".to_string());
    }
    Ok(list)
}

pub async fn chapters(
    http: &NativeHttp,
    _src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let id = title_id_from_url(url).ok_or_else(|| "MANGA Plus: malformed title URL".to_string())?;
    let bytes = title_detail_bytes(http, id).await?;
    let detail = success_field(&bytes, 8)?;
    parse_chapters_from_detail(detail, crate::store::now_secs().max(0) as u64)
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if s.is_empty() || s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

/// Decode the fragment attached to MANGA Plus image URLs. Returns the clean
/// URL, repeating XOR key and viewer token.
pub fn image_marker(url: &str) -> Option<(String, Vec<u8>, String)> {
    let marker = "#kalak-mp=";
    let (base, data) = url.split_once(marker)?;
    let (key_hex, token) = data.split_once(':')?;
    let key = decode_hex(key_hex)?;
    if key.is_empty()
        || token.len() > 256
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    Some((base.to_string(), key, token.to_string()))
}

/// XOR-decrypt a MANGA Plus page in place; the key repeats across the image.
pub fn xor_decrypt(bytes: &mut [u8], key: &[u8]) {
    if key.is_empty() {
        return;
    }
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte ^= key[i % key.len()];
    }
}

fn parse_viewer(bytes: &[u8]) -> Result<Vec<String>, String> {
    let viewer = success_field(bytes, 10)?;
    let vf = decode_fields(viewer).map_err(|e| format!("MANGA Plus: bad viewer payload: {e}"))?;
    let token = wire_string(&vf, 19).unwrap_or_default();
    let mut pages = Vec::new();
    for wrapper in all_wire_bytes(&vf, 1) {
        let Ok(wf) = decode_fields(wrapper) else {
            continue;
        };
        let Some(page_raw) = wire_bytes(&wf, 1) else {
            continue;
        };
        let Ok(pf) = decode_fields(page_raw) else {
            continue;
        };
        let Some(url) = wire_string(&pf, 1).filter(|s| !s.is_empty()) else {
            continue;
        };
        let key = wire_string(&pf, 5).unwrap_or_default();
        if !key.is_empty() && decode_hex(&key).is_some() {
            pages.push(format!("{url}#kalak-mp={key}:{token}"));
        } else {
            pages.push(url);
        }
    }
    if pages.is_empty() {
        return Err("MANGA Plus: this chapter has no pages available".to_string());
    }
    Ok(pages)
}

pub async fn pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    let id =
        chapter_id_from_url(url).ok_or_else(|| "MANGA Plus: malformed chapter URL".to_string())?;
    let api =
        format!("{API}/manga_viewer_v3?chapter_id={id}&split=yes&img_quality=super_high&clang=eng");
    let bytes = api_get(http, &api).await?;
    parse_viewer(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint_bytes(mut n: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut b = (n & 0x7f) as u8;
            n >>= 7;
            if n != 0 {
                b |= 0x80;
            }
            out.push(b);
            if n == 0 {
                break;
            }
        }
        out
    }

    fn f_var(n: u32, v: u64) -> Vec<u8> {
        let mut out = varint_bytes(((n << 3) | 0) as u64);
        out.extend(varint_bytes(v));
        out
    }

    fn f_bytes(n: u32, b: &[u8]) -> Vec<u8> {
        let mut out = varint_bytes(((n << 3) | 2) as u64);
        out.extend(varint_bytes(b.len() as u64));
        out.extend_from_slice(b);
        out
    }

    fn cat(parts: Vec<Vec<u8>>) -> Vec<u8> {
        parts.into_iter().flatten().collect()
    }

    fn title(id: u64, name: &str, lang: Option<u64>) -> Vec<u8> {
        let mut p = vec![
            f_var(1, id),
            f_bytes(2, name.as_bytes()),
            f_bytes(3, b"Author / Artist"),
            f_bytes(4, b"https://example.test/cover.webp"),
        ];
        if let Some(lang) = lang {
            p.push(f_var(7, lang));
        }
        cat(p)
    }

    fn success(field: u32, payload: &[u8]) -> Vec<u8> {
        let s = f_bytes(field, payload);
        cat(vec![f_bytes(1, &s)])
    }

    fn source() -> &'static SourceDef {
        crate::native::registry()
            .iter()
            .find(|s| s.name == "MANGA Plus by SHUEISHA")
            .unwrap()
    }

    #[test]
    fn ranking_keeps_unique_english_titles_in_rank_order() {
        let t1 = title(100, "One Piece", None);
        let t2 = title(79, "วันพีซ", Some(6));
        let t3 = title(200, "Boruto", None);
        let t1_again = title(100, "One Piece", None);
        let ranked = |raw: &[u8]| f_bytes(3, &f_bytes(2, raw));
        let view = cat(vec![
            ranked(&t1),
            ranked(&t2),
            ranked(&t1_again),
            ranked(&t3),
        ]);
        let bytes = success(37, &view);
        let list = parse_ranking(source(), &bytes).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].title, "One Piece");
        assert_eq!(list[0].author.as_deref(), Some("Author, Artist"));
        assert_eq!(list[0].url, "https://mangaplus.shueisha.co.jp/titles/100");
        assert!(list[0]
            .thumbnail_url
            .starts_with("https://example.test/cover.webp"));
        assert_eq!(list[1].title, "Boruto");
    }

    #[test]
    fn latest_orders_updates_and_deduplicates() {
        let item = |updated: u64, id: u64, name: &str, lang: Option<u64>| {
            let t = title(id, name, lang);
            let latest = f_bytes(1, &t);
            cat(vec![f_var(6, updated), f_bytes(3, &latest)])
        };
        let group_old = f_bytes(2, &f_bytes(2, &item(100, 1, "Older", None)));
        let group_new = f_bytes(
            2,
            &cat(vec![
                f_bytes(2, &item(200, 2, "Newer", None)),
                f_bytes(2, &item(250, 3, "Spanish", Some(1))),
            ]),
        );
        let home = cat(vec![
            group_old,
            group_new,
            f_bytes(7, &item(300, 4, "Featured", None)),
        ]);
        let bytes = success(38, &home);
        let list = parse_latest(source(), &bytes).unwrap();
        let names: Vec<&str> = list.iter().map(|m| m.title.as_str()).collect();
        assert_eq!(names, vec!["Featured", "Newer", "Older"]);
    }

    #[test]
    fn detail_chapters_skip_retired_and_expired_and_reverse_order() {
        let ch = |id: u64, name: &str, subtitle: Option<&str>, expiry: Option<u64>| {
            let mut p = vec![
                f_var(2, id),
                f_bytes(3, name.as_bytes()),
                f_var(6, 1_700_000_000),
            ];
            if let Some(s) = subtitle {
                p.push(f_bytes(4, s.as_bytes()));
            }
            if let Some(e) = expiry {
                p.push(f_var(7, e));
            }
            cat(p)
        };
        let first = f_bytes(2, &ch(10, "#001", Some("Chapter 1: Start"), None));
        let last = cat(vec![
            f_bytes(4, &ch(100, "#010", Some("Chapter 10: End"), Some(2_000))),
            f_bytes(4, &ch(101, "#011", Some("Chapter 11: Old"), Some(500))),
            f_bytes(4, &ch(102, "#012", None, None)),
        ]);
        let group1 = cat(vec![f_var(1, 1), first]);
        let p = vec![
            f_bytes(1, &title(7, "Title", None)),
            f_bytes(3, b"Overview"),
            f_bytes(7, b"Latest chapters note"),
            f_bytes(31, &f_bytes(1, b"Action")),
            f_bytes(32, &f_var(1, 10)),
            f_bytes(28, &group1),
            f_bytes(28, &last),
        ];
        let raw_detail = cat(p);
        let bytes = success(8, &raw_detail);
        let detail = success_field(&bytes, 8).unwrap();
        let list = parse_chapters_from_detail(detail, 1_000).unwrap();
        let labels: Vec<&str> = list.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(labels, vec!["Chapter 10: End", "Chapter 1: Start"]);
        assert_eq!(list[0].chapter_number, 10.0);
        assert_eq!(list[1].chapter_number, 1.0);
        assert_eq!(list[0].url, "https://mangaplus.shueisha.co.jp/viewer/100");
        assert_eq!(list[0].scanlator.as_deref(), Some("MANGA Plus"));

        let m = parse_details(
            source(),
            "https://mangaplus.shueisha.co.jp/titles/7",
            &bytes,
        )
        .unwrap();
        assert_eq!(m.title, "Title");
        assert_eq!(m.status, "hiatus");
        assert_eq!(m.genre, vec!["Action"]);
        assert!(m.description.unwrap().contains("Latest chapters note"));
    }

    #[test]
    fn viewer_pages_carry_key_and_token_and_xor_recovers_bytes() {
        let key = vec![0xaa, 0xbb, 0xcc, 0xdd];
        let key_hex = "aabbccdd";
        let page = cat(vec![
            f_bytes(1, b"https://example.test/1.jpg"),
            f_bytes(5, key_hex.as_bytes()),
        ]);
        let viewer = cat(vec![
            f_bytes(1, &f_bytes(1, &page)),
            f_bytes(19, b"token123"),
        ]);
        let bytes = success(10, &viewer);
        let pages = parse_viewer(&bytes).unwrap();
        assert_eq!(
            pages,
            vec!["https://example.test/1.jpg#kalak-mp=aabbccdd:token123"]
        );
        let (clean, parsed_key, token) = image_marker(&pages[0]).unwrap();
        assert_eq!(clean, "https://example.test/1.jpg");
        assert_eq!(token, "token123");
        let mut cipher: Vec<u8> = b"hello world"
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ key[i % key.len()])
            .collect();
        xor_decrypt(&mut cipher, &parsed_key);
        assert_eq!(&cipher, b"hello world");
        assert!(image_marker("https://example.test/a.jpg").is_none());
        assert!(image_marker("https://example.test/a.jpg#kalak-mp=zz:tok").is_none());
    }

    #[test]
    fn error_popup_is_surfaced() {
        let popup = cat(vec![
            f_bytes(1, b"Not Found"),
            f_bytes(2, b"This title is not available."),
        ]);
        let error = f_bytes(2, &popup);
        let bytes = f_bytes(2, &error);
        let msg = success_field(&bytes, 8).unwrap_err();
        assert!(msg.contains("This title is not available."), "{msg}");
    }
}
