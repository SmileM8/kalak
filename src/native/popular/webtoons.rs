//! Webtoons.com (English) — official Originals and Canvas catalogue.
//!
//! Ranking/search/detail/reader pages are server-rendered HTML. The complete
//! episode list comes from the mobile web API used by WEBTOON's own apps.

use super::{
    absolute_url, chapter_row, number_text, query_encode, query_param, value_f64, value_text,
};
use crate::model::{Chapter, Manga};
use crate::native::html::{decode_entities, Document};
use crate::native::popular::basic_manga;
use crate::native::{hash_id, Mode, NativeHttp, SourceDef};
use serde_json::Value;
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

const BASE: &str = "https://www.webtoons.com/";
const MOBILE: &str = "https://m.webtoons.com/";
const WEEKDAYS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

/// UTC weekday used by the daily Originals schedule.
fn weekday_slug(unix_secs: i64) -> &'static str {
    let days = unix_secs.div_euclid(86_400);
    // 1970-01-01 was a Thursday (index 3 when Monday is 0).
    let idx = (days + 3).rem_euclid(7) as usize;
    WEEKDAYS[idx]
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn parse_cards(src: &SourceDef, html: &str) -> Vec<Manga> {
    let doc = Document::parse(html);
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for idx in doc.nodes_by_tag("a") {
        let node = &doc.nodes[idx];
        let Some(href) = node.attr("href") else {
            continue;
        };
        if !href.contains("title_no=") || !href.contains("/list?") {
            continue;
        }
        if node
            .attr("data-title-no")
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
        {
            continue;
        }
        let url = absolute_url(BASE, href);
        if !seen.insert(url.clone()) {
            continue;
        }
        let descendants = doc.descendants(idx);
        let title_node = descendants.iter().copied().find(|&id| {
            let n = &doc.nodes[id];
            (n.tag == "strong" || n.tag == "span" || n.tag == "p")
                && (n.has_class("title") || n.has_class("subj"))
        });
        let cover_node = descendants
            .iter()
            .copied()
            .find(|&id| doc.nodes[id].tag == "img");
        let mut title = title_node
            .map(|id| doc.nodes[id].text())
            .unwrap_or_default();
        if title.is_empty() {
            title = cover_node
                .and_then(|id| doc.nodes[id].attr("alt"))
                .unwrap_or("")
                .trim()
                .to_string();
        }
        if title.is_empty() {
            continue;
        }
        let cover = cover_node
            .and_then(|id| doc.image_url(id))
            .map(|raw| absolute_url(BASE, &raw))
            .unwrap_or_default();
        out.push(basic_manga(src, url, title, cover));
    }
    out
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
        Mode::Popular => {
            let ranking = match page {
                1 => "trending",
                2 => "popular",
                3 => "originals",
                4 => "canvas",
                _ => return Err("Webtoons.com: no more Popular pages".to_string()),
            };
            let html = http
                .get(&format!("{BASE}en/ranking/{ranking}"), Some(BASE))
                .await
                .map_err(|e| format!("Webtoons.com: {e}"))?;
            // The site exposes four ranking tabs rather than numbered pages;
            // Canvas is the last one.
            Ok((parse_cards(src, &html), ranking != "canvas"))
        }
        Mode::Latest => {
            let day = weekday_slug(now_secs());
            let html = http
                .get(
                    &format!("{BASE}en/originals/{day}?sortOrder=UPDATE"),
                    Some(BASE),
                )
                .await
                .map_err(|e| format!("Webtoons.com: {e}"))?;
            Ok((parse_cards(src, &html), false))
        }
        Mode::Search => {
            let q = query.trim();
            if q.is_empty() {
                return Ok((Vec::new(), false));
            }
            let html = http
                .get(
                    &format!("{BASE}en/search?keyword={}", query_encode(q)),
                    Some(BASE),
                )
                .await
                .map_err(|e| format!("Webtoons.com: {e}"))?;
            // The current search page returns its top matches from Originals
            // and Canvas in one document, with no next-page control.
            Ok((parse_cards(src, &html), false))
        }
    }
}

fn meta_content(doc: &Document, property: &str) -> String {
    doc.nodes
        .iter()
        .find(|n| {
            n.tag == "meta"
                && n.attr("property")
                    .map(|p| p.eq_ignore_ascii_case(property))
                    .unwrap_or(false)
        })
        .and_then(|n| n.attr("content"))
        .unwrap_or("")
        .trim()
        .to_string()
}

fn parse_details(src: &SourceDef, url: &str, html: &str) -> Option<Manga> {
    let doc = Document::parse(html);
    // Prefer og:title: the visible <h1> contains a <br> that the lightweight
    // DOM represents without inserting whitespace, e.g. "Hunter’sPeaceful".
    let mut title = decode_entities(&meta_content(&doc, "og:title"));
    if let Some(stripped) = title.strip_suffix(" | WEBTOON") {
        title = stripped.trim().to_string();
    }
    title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        let heading = doc
            .nodes
            .iter()
            .find(|n| (n.tag == "h1" || n.tag == "h3") && n.has_class("subj"))?;
        title = heading.text();
    }
    if title.is_empty() {
        return None;
    }
    let author = doc
        .nodes
        .iter()
        .find(|n| n.has_class("author_area"))
        .map(|n| {
            let text = n.text();
            let text = text
                .trim_end_matches("author info")
                .trim()
                .trim_end_matches("author info");
            text.split(',')
                .map(|part| part.trim().trim_matches('.').trim())
                .filter(|part| !part.is_empty() && *part != "author info")
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|s| !s.is_empty());
    let description = doc
        .nodes
        .iter()
        .find(|n| n.has_class("summary"))
        .map(|n| n.text())
        .filter(|s| !s.is_empty());
    let mut genres: Vec<String> = Vec::new();
    for n in &doc.nodes {
        if n.tag == "h2" && n.has_class("genre") {
            let g = n.text();
            if !g.is_empty() && !genres.iter().any(|x| x.eq_ignore_ascii_case(&g)) {
                genres.push(g);
            }
        }
    }
    let status = if doc.nodes.iter().any(|n| n.has_class("txt_ico_up")) {
        "ongoing"
    } else if doc.nodes.iter().any(|n| n.has_class("txt_ico_completed")) {
        "completed"
    } else {
        ""
    };
    let cover = meta_content(&doc, "og:image");
    Some(Manga {
        id: hash_id(url),
        source_id: src.id as i64,
        title,
        thumbnail_url: absolute_url(BASE, &cover),
        author,
        description,
        genre: genres,
        status: status.to_string(),
        in_library: false,
        url: url.to_string(),
        ..Default::default()
    })
}

pub async fn details(http: &NativeHttp, src: &SourceDef, url: &str) -> Result<Manga, String> {
    if !url.starts_with("https://www.webtoons.com/en/") || query_param(url, "title_no").is_none() {
        return Err("Webtoons.com: malformed series URL".to_string());
    }
    let html = http
        .get(url, Some(BASE))
        .await
        .map_err(|e| format!("Webtoons.com: {e}"))?;
    parse_details(src, url, &html)
        .ok_or_else(|| "Webtoons.com: malformed series details".to_string())
}

fn parse_episodes(json: &Value) -> Result<Vec<Chapter>, String> {
    let items = json
        .pointer("/result/episodeList")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            let msg = value_text(json.pointer("/result/message").unwrap_or(&Value::Null));
            if msg.is_empty() {
                "Webtoons.com: episode list was missing".to_string()
            } else {
                format!("Webtoons.com: {msg}")
            }
        })?;
    let mut list: Vec<Chapter> = Vec::new();
    for (i, ep) in items.iter().enumerate() {
        let link = value_text(ep.get("viewerLink").unwrap_or(&Value::Null));
        if link.is_empty() {
            continue;
        }
        let url = absolute_url(BASE, &link);
        let raw_title = value_text(ep.get("episodeTitle").unwrap_or(&Value::Null));
        let title = decode_entities(&raw_title);
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        let number = ep
            .get("episodeNo")
            .and_then(value_f64)
            .unwrap_or((i + 1) as f64) as f32;
        let name = format!(
            "{} (ch. {})",
            if title.is_empty() { "Episode" } else { &title },
            number_text(number)
        );
        list.push(chapter_row(url, name, number, i, 0, None));
    }
    // The mobile API lists oldest first; Present newest first like the site.
    list.reverse();
    for (i, c) in list.iter_mut().enumerate() {
        c.source_order = i as i32;
    }
    if list.is_empty() {
        return Err("Webtoons.com: no episodes found for this title".to_string());
    }
    Ok(list)
}

pub async fn chapters(
    http: &NativeHttp,
    _src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    let title_id = query_param(url, "title_no")
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| "Webtoons.com: malformed series URL".to_string())?;
    let kind = if url.contains("/canvas/") {
        "canvas"
    } else {
        "webtoon"
    };
    let mut api = format!("{MOBILE}api/v1/{kind}/{title_id}/episodes?pageSize=99999");
    if kind == "canvas" {
        api.push_str("&readingLanguageCode=en");
    }
    let json = http
        .get_json(&api, Some(MOBILE))
        .await
        .map_err(|e| format!("Webtoons.com: {e}"))?;
    parse_episodes(&json)
}

fn parse_pages(html: &str) -> Vec<String> {
    let doc = Document::parse(html);
    let Some(list) = doc.nodes.iter().position(|n| n.id() == "_imageList") else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for idx in doc.descendants(list) {
        if doc.nodes[idx].tag != "img" {
            continue;
        }
        let raw = doc.nodes[idx]
            .attr("data-url")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| doc.image_url(idx));
        if let Some(raw) = raw {
            let url = absolute_url(BASE, &raw);
            if !url.is_empty() && !out.contains(&url) {
                out.push(url);
            }
        }
    }
    out
}

pub async fn pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    if !url.starts_with("https://www.webtoons.com/en/") || !url.contains("/viewer?") {
        return Err("Webtoons.com: malformed chapter URL".to_string());
    }
    let html = http
        .get(url, Some(BASE))
        .await
        .map_err(|e| format!("Webtoons.com: {e}"))?;
    let pages = parse_pages(&html);
    if pages.is_empty() {
        return Err(
            "Webtoons.com: this episode has no free image pages (it may be locked or a motion-toon)"
                .to_string(),
        );
    }
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn source() -> &'static SourceDef {
        crate::native::registry()
            .iter()
            .find(|s| s.name == "Webtoons.com")
            .unwrap()
    }

    #[test]
    fn weekday_mapping_is_stable() {
        assert_eq!(weekday_slug(0), "thursday");
        assert_eq!(weekday_slug(4 * 86_400), "monday");
        assert_eq!(weekday_slug(6 * 86_400), "wednesday");
    }

    #[test]
    fn cards_parse_ranking_markup_without_extra_links() {
        let html = r#"
            <ul class="webtoon_list"><li>
              <a href="https://www.webtoons.com/en/romance/campus/list?title_no=11014" data-title-no="11014">
                <div class="image_wrap"><img src="https://webtoon-phinf.pstatic.net/poster.jpg?type=q90" alt="Unofficial Campus Couple"></div>
                <div class="info_text"><strong class="title">Unofficial Campus Couple</strong><div class="genre">Romance</div></div>
              </a>
            </li></ul>
        "#;
        let list = parse_cards(source(), html);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "Unofficial Campus Couple");
        assert_eq!(
            list[0].url,
            "https://www.webtoons.com/en/romance/campus/list?title_no=11014"
        );
        assert_eq!(
            list[0].thumbnail_url,
            "https://webtoon-phinf.pstatic.net/poster.jpg?type=q90"
        );
    }

    #[test]
    fn details_parse_title_cover_creator_and_summary() {
        let html = r#"
            <meta property="og:title" content="The S-Class Hunter&rsquo;s Peaceful Life">
            <meta property="og:image" content="https://webtoon-phinf.pstatic.net/poster.jpg?type=crop540_540">
            <div class="detail_header"><div class="info"><h2 class="genre g_heartwarming">Heartwarming</h2>
              <h1 class="subj">The S-Class Hunter’s<br>Peaceful Life</h1>
              <div class="author_area">Team the JICK , Sonido , Dagi205 ...<button>author info</button></div></div></div>
            <div id="_asideDetail"><p class="summary">A hunter keeps fighting.</p><p class="day_info"><span class="txt_ico_up">UP</span>EVERY MONDAY</p></div>
        "#;
        let url = "https://www.webtoons.com/en/heartwarming/test/list?title_no=8946";
        let m = parse_details(source(), url, html).unwrap();
        assert_eq!(m.title, "The S-Class Hunter’s Peaceful Life");
        assert_eq!(m.author.as_deref(), Some("Team the JICK, Sonido, Dagi205"));
        assert_eq!(m.description.as_deref(), Some("A hunter keeps fighting."));
        assert_eq!(m.genre, vec!["Heartwarming"]);
        assert_eq!(m.status, "ongoing");
        assert!(m.thumbnail_url.ends_with("poster.jpg?type=crop540_540"));
    }

    #[test]
    fn mobile_episode_list_is_oldest_first_from_api_but_newest_first_for_ui() {
        let json = json!({"result": {"episodeList": [
            {"episodeNo": 1, "episodeTitle": "Prologue", "viewerLink": "/en/a/b/prologue/viewer?title_no=1&episode_no=1"},
            {"episodeNo": 2, "episodeTitle": "Chapter &quot;Two&quot;", "viewerLink": "/en/a/b/two/viewer?title_no=1&episode_no=2"}
        ]}});
        let list = parse_episodes(&json).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].chapter_number, 2.0);
        assert_eq!(list[0].name, "Chapter \"Two\" (ch. 2)");
        assert_eq!(
            list[0].url,
            "https://www.webtoons.com/en/a/b/two/viewer?title_no=1&episode_no=2"
        );
        assert_eq!(list[1].name, "Prologue (ch. 1)");
        assert!(parse_episodes(&json!({"result": {"episodeList": []}})).is_err());
    }

    #[test]
    fn reader_pages_come_only_from_the_image_list() {
        let html = r#"
            <div class="ads"><img data-url="https://ads.example/banner.jpg"></div>
            <div id="_imageList">
              <img src="https://webtoon-phinf.pstatic.net/1.jpg?type=q90" data-url="https://webtoon-phinf.pstatic.net/1.jpg?type=q90">
              <img data-url="https://webtoon-phinf.pstatic.net/2.jpg">
            </div>
        "#;
        assert_eq!(
            parse_pages(html),
            vec![
                "https://webtoon-phinf.pstatic.net/1.jpg?type=q90",
                "https://webtoon-phinf.pstatic.net/2.jpg"
            ]
        );
    }
}
