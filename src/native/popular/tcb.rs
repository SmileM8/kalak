//! TCB Scans — project listing, chapter indexes and reader pages in plain HTML.
//!
//! The site has no Latest feed and no server-side search; like Keiyoushi's
//! extension we expose projects as Popular and filter them locally for Search.

use super::{absolute_url, chapter_number_from_label, chapter_row};
use crate::model::{Chapter, Manga};
use crate::native::html::Document;
use crate::native::popular::basic_manga;
use crate::native::{hash_id, Mode, NativeHttp, SourceDef};
use std::collections::HashSet;

const BASE: &str = "https://tcbonepiecechapters.com/";

fn parse_project_list(src: &SourceDef, html: &str) -> Vec<Manga> {
    let doc = Document::parse(html);
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for idx in doc.nodes_by_tag("a") {
        let node = &doc.nodes[idx];
        let Some(href) = node.attr("href") else {
            continue;
        };
        if !href.starts_with("/mangas/") || !node.has_class("text-white") {
            continue;
        }
        let title = node.text();
        if title.trim().is_empty() {
            continue;
        }
        let url = absolute_url(BASE, href.split(['?', '#']).next().unwrap_or(href));
        if !seen.insert(url.clone()) {
            continue;
        }
        let mut cover = String::new();
        for anc in doc.ancestors(idx) {
            if !doc.nodes[anc].has_class("bg-card") {
                continue;
            }
            for child in doc.descendants(anc) {
                if doc.nodes[child].tag == "img" {
                    if let Some(raw) = doc.image_url(child) {
                        cover = absolute_url(BASE, &raw);
                        break;
                    }
                }
            }
            if !cover.is_empty() {
                break;
            }
        }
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
    if page.max(1) > 1 {
        return Ok((Vec::new(), false));
    }
    match mode {
        Mode::Popular => {
            let html = http
                .get(&format!("{BASE}projects"), Some(BASE))
                .await
                .map_err(|e| format!("TCB Scans: {e}"))?;
            Ok((parse_project_list(src, &html), false))
        }
        Mode::Search => {
            let needle = query.trim().to_lowercase();
            let html = http
                .get(&format!("{BASE}projects"), Some(BASE))
                .await
                .map_err(|e| format!("TCB Scans: {e}"))?;
            let mut list = parse_project_list(src, &html);
            if !needle.is_empty() {
                list.retain(|m| m.title.to_lowercase().contains(&needle));
            }
            Ok((list, false))
        }
        Mode::Latest => {
            Err("TCB Scans does not have a Latest listing; choose Popular or Search".to_string())
        }
    }
}

fn parse_details(src: &SourceDef, url: &str, html: &str) -> Option<Manga> {
    let doc = Document::parse(html);
    let h1 = doc.nodes.iter().find(|n| n.tag == "h1")?;
    let title = h1.text();
    if title.is_empty() {
        return None;
    }
    let description = h1
        .parent
        .and_then(|parent| {
            doc.descendants(parent)
                .into_iter()
                .find(|&id| doc.nodes[id].tag == "p")
                .map(|id| doc.nodes[id].text())
        })
        .filter(|s| !s.is_empty());
    // The large illustration above the title is the series cover. Site logos
    // live under /files/ and are not inside the detail card.
    let mut cover = String::new();
    for idx in doc.nodes_by_tag("img") {
        if let Some(raw) = doc.image_url(idx) {
            if !raw.contains("/files/") && !raw.is_empty() {
                cover = absolute_url(BASE, &raw);
                break;
            }
        }
    }
    Some(Manga {
        id: hash_id(url),
        source_id: src.id as i64,
        title,
        thumbnail_url: cover,
        description,
        in_library: false,
        url: url.to_string(),
        ..Default::default()
    })
}

pub async fn details(http: &NativeHttp, src: &SourceDef, url: &str) -> Result<Manga, String> {
    if !url.starts_with("https://tcbonepiecechapters.com/mangas/") {
        return Err("TCB Scans: malformed series URL".to_string());
    }
    let html = http
        .get(url, Some(BASE))
        .await
        .map_err(|e| format!("TCB Scans: {e}"))?;
    parse_details(src, url, &html).ok_or_else(|| "TCB Scans: malformed series details".to_string())
}

fn parse_chapters(html: &str) -> Vec<Chapter> {
    let doc = Document::parse(html);
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for idx in doc.nodes_by_tag("a") {
        let node = &doc.nodes[idx];
        let Some(href) = node.attr("href") else {
            continue;
        };
        if !href.starts_with("/chapters/") {
            continue;
        }
        let url = absolute_url(BASE, href.split(['?', '#']).next().unwrap_or(href));
        if !seen.insert(url.clone()) {
            continue;
        }
        let descendants = doc.descendants(idx);
        let heading = descendants
            .iter()
            .copied()
            .find(|&id| {
                let n = &doc.nodes[id];
                n.tag == "div" && n.has_class("font-bold") && !n.has_class("flex")
            })
            .map(|id| doc.nodes[id].text())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| node.text());
        let subtitle = descendants
            .iter()
            .copied()
            .find(|&id| doc.nodes[id].has_class("text-gray-500"))
            .map(|id| doc.nodes[id].text())
            .unwrap_or_default();
        let number = chapter_number_from_label(&heading)
            .or_else(|| chapter_number_from_label(href))
            .unwrap_or(0.0);
        let base = if chapter_number_from_label(&heading).is_some() {
            format!("Chapter {}", super::number_text(number))
        } else {
            heading
        };
        let name = if subtitle.is_empty() {
            base
        } else {
            format!("{base}: {subtitle}")
        };
        out.push(chapter_row(url, name, number, out.len(), 0, None));
    }
    out
}

pub async fn chapters(
    http: &NativeHttp,
    _src: &SourceDef,
    url: &str,
) -> Result<Vec<Chapter>, String> {
    if !url.starts_with("https://tcbonepiecechapters.com/mangas/") {
        return Err("TCB Scans: malformed series URL".to_string());
    }
    let html = http
        .get(url, Some(BASE))
        .await
        .map_err(|e| format!("TCB Scans: {e}"))?;
    let list = parse_chapters(&html);
    if list.is_empty() {
        return Err("TCB Scans: no chapters found for this title".to_string());
    }
    Ok(list)
}

fn parse_pages(html: &str) -> Vec<String> {
    let doc = Document::parse(html);
    let mut out: Vec<String> = Vec::new();
    for idx in doc.nodes_by_tag("img") {
        let in_reader = doc.ancestors(idx).iter().any(|&anc| {
            let n = &doc.nodes[anc];
            n.tag == "picture" || n.has_class("image-container")
        });
        if !in_reader {
            continue;
        }
        if let Some(raw) = doc.image_url(idx) {
            if raw.is_empty() || raw.contains("/files/") {
                continue;
            }
            let url = absolute_url(BASE, &raw);
            if !out.contains(&url) {
                out.push(url);
            }
        }
    }
    out
}

pub async fn pages(http: &NativeHttp, url: &str) -> Result<Vec<String>, String> {
    if !url.starts_with("https://tcbonepiecechapters.com/chapters/") {
        return Err("TCB Scans: malformed chapter URL".to_string());
    }
    let html = http
        .get(url, Some(BASE))
        .await
        .map_err(|e| format!("TCB Scans: {e}"))?;
    let pages = parse_pages(&html);
    if pages.is_empty() {
        return Err("TCB Scans: this chapter has no pages".to_string());
    }
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> &'static SourceDef {
        crate::native::registry()
            .iter()
            .find(|s| s.name == "TCB Scans")
            .unwrap()
    }

    #[test]
    fn project_cards_parse_links_titles_and_lazy_covers() {
        let html = r#"
            <div class="bg-card"><div><a href="/mangas/5/one-piece"><img src="https://cdn.onepiecechapters.com/op.png"></a></div>
            <div><a class="mb-3 text-white text-lg font-bold" href="/mangas/5/one-piece">One Piece</a></div></div>
            <div class="bg-card"><div><a href="/mangas/6/other"><img src="https://cdn.onepiecechapters.com/other.png"></a></div>
            <div><a class="mb-3 text-white text-lg font-bold" href="/mangas/6/other">Other  Series</a></div></div>
        "#;
        let list = parse_project_list(source(), html);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].title, "One Piece");
        assert_eq!(
            list[0].url,
            "https://tcbonepiecechapters.com/mangas/5/one-piece"
        );
        assert_eq!(
            list[0].thumbnail_url,
            "https://cdn.onepiecechapters.com/op.png"
        );
        assert_eq!(list[1].title, "Other Series");
    }

    #[test]
    fn details_and_chapters_follow_current_markup() {
        let detail = r#"<div class="order-1"><img src="https://cdn.onepiecechapters.com/cover.png">
            <div><h1>One Piece</h1><p>A pirate story.</p></div></div><img src="/files/h-logo.png">"#;
        let m = parse_details(
            source(),
            "https://tcbonepiecechapters.com/mangas/5/one-piece",
            detail,
        )
        .unwrap();
        assert_eq!(m.title, "One Piece");
        assert_eq!(m.description.as_deref(), Some("A pirate story."));
        assert_eq!(
            m.thumbnail_url,
            "https://cdn.onepiecechapters.com/cover.png"
        );

        let chapters = r#"
            <a href="/chapters/8018/one-piece-chapter-1203" class="block"><div class="text-lg font-bold">One Piece Chapter 1203</div><div class="text-gray-500">Heroic Steps</div></a>
            <a href="/chapters/8017/one-piece-chapter-1202" class="block"><div class="text-lg font-bold">One Piece Chapter 1202</div><div class="text-gray-500"></div></a>
        "#;
        let list = parse_chapters(chapters);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "Chapter 1203: Heroic Steps");
        assert_eq!(list[0].chapter_number, 1203.0);
        assert_eq!(list[1].name, "Chapter 1202");
        assert_eq!(list[1].chapter_number, 1202.0);
    }

    #[test]
    fn reader_images_come_from_picture_and_image_containers_only() {
        let html = r#"
            <img src="/files/h-logo.png">
            <picture><source srcset="x"><img src="https://cdn.onepiecechapters.com/001.jpg"></picture>
            <div class="image-container"><img data-src="https://cdn.onepiecechapters.com/002.jpg"></div>
            <img src="https://cdn.onepiecechapters.com/footer-ad.jpg">
        "#;
        assert_eq!(
            parse_pages(html),
            vec![
                "https://cdn.onepiecechapters.com/001.jpg",
                "https://cdn.onepiecechapters.com/002.jpg"
            ]
        );
    }
}
