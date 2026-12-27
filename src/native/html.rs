//! Tiny tolerant HTML parser and helpers.
//!
//! The native sources are all generated HTML with very different markup, so
//! instead of pulling in html5ever we build a light DOM-like tree ourselves.
//! It is deliberately forgiving: unknown tags, unclosed optional tags, raw
//! `<script>`/`<style>` blocks and malformed attributes are tolerated.
//!
//! The tree gives the theme engines what regex helpers cannot: parent/child
//! context (a cover `<img>` often lives in the card *around* the `<a>`, not
//! inside it), lazy attributes, and text scoped to one element.

use std::collections::HashSet;

/// One element of the parsed document.
#[derive(Debug, Clone, Default)]
pub struct Element {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// All descendant text, decoded and whitespace-collapsed lazily by `text()`.
    pub text: String,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// First attribute matching any of `names`.
    #[allow(dead_code)]
    pub fn any_attr(&self, names: &[&str]) -> Option<&str> {
        names.iter().find_map(|n| self.attr(n))
    }

    pub fn class(&self) -> &str {
        self.attr("class").unwrap_or("")
    }

    pub fn id(&self) -> &str {
        self.attr("id").unwrap_or("")
    }

    /// Exact class-token match. (Substring matching made `.reading-content-wrap`
    /// look like `.reading-content` and pulled related-series junk into readers.)
    pub fn has_class(&self, needle: &str) -> bool {
        !needle.is_empty() && self.class().split_whitespace().any(|c| c == needle)
    }

    pub fn text(&self) -> String {
        self.text.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// Parsed HTML document. Nodes are stored in document order.
#[derive(Debug, Clone, Default)]
pub struct Document {
    pub nodes: Vec<Element>,
}

impl Document {
    pub fn parse(html: &str) -> Document {
        parse_document(html)
    }

    #[allow(dead_code)]
    pub fn tag(&self, idx: usize) -> &str {
        self.nodes.get(idx).map(|n| n.tag.as_str()).unwrap_or("")
    }

    pub fn nodes_by_tag(&self, tag: &str) -> Vec<usize> {
        self.nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.tag.eq_ignore_ascii_case(tag))
            .map(|(i, _)| i)
            .collect()
    }

    /// All descendants of `idx` in document order (excluding `idx` itself).
    pub fn descendants(&self, idx: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let Some(node) = self.nodes.get(idx) else {
            return out;
        };
        let mut stack: Vec<usize> = node.children.iter().rev().copied().collect();
        while let Some(id) = stack.pop() {
            out.push(id);
            if let Some(n) = self.nodes.get(id) {
                for &c in n.children.iter().rev() {
                    stack.push(c);
                }
            }
        }
        out
    }

    /// Parent chain, nearest first.
    #[allow(dead_code)]
    pub fn ancestors(&self, idx: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut cur = self.nodes.get(idx).and_then(|n| n.parent);
        while let Some(p) = cur {
            out.push(p);
            cur = self.nodes.get(p).and_then(|n| n.parent);
        }
        out
    }

    /// Visible text of the whole page (script/style are not in the tree).
    pub fn text(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for n in &self.nodes {
            if n.parent.is_none() {
                let t = n.text();
                if !t.is_empty() {
                    parts.push(t);
                }
            }
        }
        parts.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Best image URL carried by element `idx`, preferring lazy-load attributes.
    /// Returns the raw (trimmed) URL; callers resolve it against the page URL.
    pub fn image_url(&self, idx: usize) -> Option<String> {
        let Some(el) = self.nodes.get(idx) else {
            return None;
        };
        // Real image first: lazy attributes in the usual order of precedence.
        const LAZY: &[&str] = &[
            "data-src",
            "data-lazy-src",
            "data-original",
            "data-lazy",
            "data-echo",
            "data-url",
            "data-image",
            "data-image-src",
            "data-full-src",
            "data-large-image",
            "data-zoom-image",
            "data-ll-src",
            "data-lazy-original",
            "data-thumb",
            "data-thumbnail",
            "data-actualsrc",
            "data-original-src",
            "data-lazyload",
            "data-pagespeed-lazy-src",
            "data-cfsrc",
            "data-src-large",
            "data-hi-res-src",
            "data-orig-file",
            "data-img",
            "data-src-original",
        ];
        for name in LAZY {
            if let Some(v) = el.attr(name) {
                let u = clean_url(v);
                if is_usable_image_attr(&u) {
                    return Some(u);
                }
            }
        }
        // srcset variants: pick the largest candidate.
        for name in ["data-srcset", "data-lazy-srcset", "srcset", "data-src-set"] {
            if let Some(v) = el.attr(name) {
                if let Some(u) = best_from_srcset(v) {
                    return Some(u);
                }
            }
        }
        // Finally the normal src.
        if let Some(v) = el.attr("src") {
            let u = clean_url(v);
            if is_usable_image_attr(&u) {
                return Some(u);
            }
        }
        // Unknown lazy attribute names: scan data-* attributes that look image-like.
        for (k, v) in &el.attrs {
            if !k.starts_with("data-") {
                continue;
            }
            if k.contains("src")
                || k.contains("original")
                || k.contains("image")
                || k.contains("thumb")
                || k.contains("lazy")
                || k.ends_with("-url")
            {
                if k == "data-srcset" || k == "data-lazy-srcset" {
                    continue;
                }
                let u = clean_url(v);
                if is_usable_image_attr(&u) && (u.contains('/') || u.contains('.')) && !u.contains(',') {
                    return Some(u);
                }
            }
        }
        None
    }

    /// `(element index, raw url)` for every `<img>` below `idx`, in document order.
    pub fn descendant_images(&self, idx: usize) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        for id in self.descendants(idx) {
            if self.nodes[id].tag == "img" {
                if let Some(u) = self.image_url(id) {
                    out.push((id, u));
                }
            }
        }
        out
    }
}

fn clean_url(v: &str) -> String {
    v.trim()
        .trim_matches(|c: char| c == '\u{200b}' || c == '\u{feff}' || c == '\u{200c}' || c == '\u{200d}')
        .trim()
        .to_string()
}

fn is_usable_image_attr(u: &str) -> bool {
    if u.is_empty() {
        return false;
    }
    let l = u.to_ascii_lowercase();
    !(l.starts_with("data:")
        || l.starts_with("blob:")
        || l.starts_with("javascript:")
        || l == "#"
        || l == "about:blank")
}

fn best_from_srcset(v: &str) -> Option<String> {
    let mut best: Option<(f64, String)> = None;
    for part in v.split(',') {
        let mut it = part.split_whitespace();
        let Some(url) = it.next() else { continue };
        let url = clean_url(url);
        if !is_usable_image_attr(&url) {
            continue;
        }
        let desc = it.next().unwrap_or("");
        let score = if let Some(w) = desc.strip_suffix('w').or_else(|| desc.strip_suffix('W')) {
            w.parse::<f64>().unwrap_or(0.0)
        } else if let Some(x) = desc.strip_suffix('x').or_else(|| desc.strip_suffix('X')) {
            x.parse::<f64>().unwrap_or(1.0) * 1000.0
        } else {
            0.0
        };
        let replace = match &best {
            None => true,
            Some((bs, _)) => score >= *bs,
        };
        if replace {
            best = Some((score, url));
        }
    }
    best.map(|(_, u)| u)
}

fn is_tag_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b':' | b'_' | b'.')
}

fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta"
            | "param" | "source" | "track" | "wbr" | "keygen" | "command"
    )
}

fn is_block_closing_p(tag: &str) -> bool {
    matches!(
        tag,
        "address" | "article" | "aside" | "blockquote" | "details" | "div" | "dl" | "fieldset"
            | "figcaption" | "figure" | "footer" | "form" | "h1" | "h2" | "h3" | "h4" | "h5"
            | "h6" | "header" | "hgroup" | "hr" | "main" | "menu" | "nav" | "ol" | "p" | "pre"
            | "section" | "table" | "ul"
    )
}

fn should_auto_close(open: &str, new_tag: &str) -> bool {
    match new_tag {
        "li" => open == "li",
        "dt" | "dd" => open == "dt" || open == "dd",
        "option" => open == "option",
        "optgroup" => open == "optgroup" || open == "option",
        "tr" => matches!(open, "tr" | "td" | "th"),
        "td" | "th" => matches!(open, "td" | "th"),
        "thead" | "tbody" | "tfoot" => {
            matches!(open, "thead" | "tbody" | "tfoot" | "tr" | "td" | "th")
        }
        "p" => open == "p",
        _ if is_block_closing_p(new_tag) => open == "p",
        _ => false,
    }
}

fn append_text(doc: &mut Document, stack: &[usize], raw: &str) {
    if raw.is_empty() || stack.is_empty() {
        return;
    }
    let decoded = decode_entities(raw);
    if decoded.trim().is_empty() {
        // Keep a single space so adjacent inline text does not glue together.
        if decoded.contains(char::is_whitespace) {
            for &id in stack {
                doc.nodes[id].text.push(' ');
            }
        }
        return;
    }
    for &id in stack {
        doc.nodes[id].text.push_str(&decoded);
    }
}

fn parse_document(html: &str) -> Document {
    let bytes = html.as_bytes();
    let n = bytes.len();
    let mut doc = Document {
        nodes: Vec::with_capacity(256),
    };
    let mut stack: Vec<usize> = Vec::new();
    let mut pos = 0usize;

    while pos < n {
        let Some(rel) = bytes[pos..].iter().position(|&b| b == b'<') else {
            append_text(&mut doc, &stack, &html[pos..]);
            break;
        };
        let lt = pos + rel;
        if lt > pos {
            append_text(&mut doc, &stack, &html[pos..lt]);
        }
        // Comments, doctype, CDATA, processing instructions.
        if html[lt..].starts_with("<!--") {
            if let Some(e) = html[lt + 4..].find("-->") {
                pos = lt + 4 + e + 3;
            } else {
                break;
            }
            continue;
        }
        if lt + 1 >= n {
            break;
        }
        let c = bytes[lt + 1];
        if c == b'!' || c == b'?' {
            if let Some(e) = html[lt..].find('>') {
                pos = lt + e + 1;
            } else {
                break;
            }
            continue;
        }
        if c == b'/' {
            let mut i = lt + 2;
            while i < n && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let start = i;
            while i < n && is_tag_name_byte(bytes[i]) {
                i += 1;
            }
            let name = html[start..i].to_ascii_lowercase();
            if let Some(e) = html[i..].find('>') {
                pos = i + e + 1;
            } else {
                break;
            }
            if let Some(p) = stack.iter().rposition(|&id| doc.nodes[id].tag == name) {
                stack.truncate(p);
            }
            continue;
        }
        if !c.is_ascii_alphabetic() {
            append_text(&mut doc, &stack, "<");
            pos = lt + 1;
            continue;
        }
        // Opening tag.
        let name_start = lt + 1;
        let mut i = name_start;
        while i < n && is_tag_name_byte(bytes[i]) {
            i += 1;
        }
        let tag = html[name_start..i].to_ascii_lowercase();
        let (attrs, self_closing, after) = parse_attrs(html, i);
        pos = after;

        // Raw-text elements: never parse their contents as markup or text.
        if matches!(tag.as_str(), "script" | "style" | "noscript" | "template") {
            let close = format!("</{tag}");
            if let Some(rel_close) = find_ci(&html[pos..], &close) {
                pos += rel_close;
            } else {
                pos = n;
            }
            continue;
        }

        while let Some(&top) = stack.last() {
            if should_auto_close(&doc.nodes[top].tag, &tag) {
                stack.pop();
            } else {
                break;
            }
        }
        let parent = stack.last().copied();
        let id = doc.nodes.len();
        doc.nodes.push(Element {
            tag: tag.clone(),
            attrs,
            parent,
            children: Vec::new(),
            text: String::new(),
        });
        if let Some(p) = parent {
            doc.nodes[p].children.push(id);
        }
        if is_void_tag(&tag) || self_closing {
            continue;
        }
        // Elements such as `<title>` are normal text elements here.
        stack.push(id);
    }
    doc
}

/// Parse attributes starting at byte `i` (just after the tag name) up to the
/// closing `>`. Returns `(attributes, self_closing, index_after_gt)`.
fn parse_attrs(html: &str, mut i: usize) -> (Vec<(String, String)>, bool, usize) {
    let b = html.as_bytes();
    let n = b.len();
    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut self_closing = false;
    loop {
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n {
            break;
        }
        if b[i] == b'>' {
            i += 1;
            break;
        }
        if b[i] == b'/' {
            if i + 1 < n && b[i + 1] == b'>' {
                self_closing = true;
                i += 2;
                break;
            }
            i += 1;
            continue;
        }
        let name_start = i;
        while i < n
            && !b[i].is_ascii_whitespace()
            && b[i] != b'='
            && b[i] != b'>'
            && b[i] != b'/'
        {
            i += 1;
        }
        if name_start == i {
            i += 1;
            continue;
        }
        let name = html[name_start..i].to_ascii_lowercase();
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < n && b[i] == b'=' {
            i += 1;
            while i < n && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < n && (b[i] == b'"' || b[i] == b'\'') {
                let quote = b[i];
                i += 1;
                let vs = i;
                while i < n && b[i] != quote {
                    i += 1;
                }
                value = decode_entities(&html[vs..i]);
                if i < n {
                    i += 1;
                }
            } else {
                let vs = i;
                while i < n && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                    i += 1;
                }
                value = decode_entities(&html[vs..i]);
            }
        }
        attrs.push((name, value));
    }
    (attrs, self_closing, i)
}

/// Strip tags and decode the common entities (used by JSON API helpers too).
pub fn text_of(html: &str) -> String {
    let doc = parse_document(html);
    let mut out = doc.text();
    if out.is_empty() {
        // Fragments of plain text without any tags.
        let mut s = String::with_capacity(html.len());
        let mut in_tag = false;
        for ch in html.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                c if !in_tag => s.push(c),
                _ => {}
            }
        }
        out = s.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    out
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = s
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&ndash;", "–")
        .replace("&mdash;", "—")
        .replace("&hellip;", "…")
        .replace("&rsquo;", "’")
        .replace("&lsquo;", "‘")
        .replace("&ldquo;", "“")
        .replace("&rdquo;", "”");
    // numeric entities
    let mut guard = 0usize;
    while let Some(idx) = out.find("&#") {
        guard += 1;
        if guard > 10_000 {
            break;
        }
        let rest = &out[idx + 2..];
        let Some(end) = rest.find(';') else { break };
        if end > 10 {
            break;
        }
        let digits = &rest[..end];
        let code = digits
            .strip_prefix('x')
            .or_else(|| digits.strip_prefix('X'))
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .or_else(|| digits.parse::<u32>().ok());
        match code.and_then(char::from_u32) {
            Some(c) => {
                let replaced = format!("{}{}{}", &out[..idx], c, &out[idx + 2 + end + 1..]);
                out = replaced;
            }
            None => break,
        }
    }
    out
}

fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    let hay = haystack.as_bytes();
    let pat = needle.as_bytes();
    if pat.is_empty() || hay.len() < pat.len() {
        return None;
    }
    let first = pat[0].to_ascii_lowercase();
    for i in 0..=hay.len() - pat.len() {
        if hay[i].to_ascii_lowercase() != first {
            continue;
        }
        if hay[i..i + pat.len()]
            .iter()
            .zip(pat)
            .all(|(a, b)| a.to_ascii_lowercase() == b.to_ascii_lowercase())
        {
            return Some(i);
        }
    }
    None
}

/// Legacy convenience: every `<img>` URL in the document (raw, unresolved).
#[allow(dead_code)]
pub fn images(html: &str) -> Vec<String> {
    let doc = Document::parse(html);
    let mut out = Vec::new();
    for id in doc.nodes_by_tag("img") {
        if let Some(u) = doc.image_url(id) {
            if !out.contains(&u) {
                out.push(u);
            }
        }
    }
    out
}

/// Helper for callers that want a quick set of unique strings.
#[allow(dead_code)]
pub fn unique(values: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|v| seen.insert(v.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_links_and_nested_text() {
        let html = r#"<div class="bs"><a href="/manga/one" title="One Piece"><h3>One <span>Piece</span></h3><img data-src="/c/1.jpg"></a></div>"#;
        let doc = Document::parse(html);
        let a = doc.nodes_by_tag("a")[0];
        assert_eq!(doc.nodes[a].attr("href"), Some("/manga/one"));
        assert_eq!(doc.nodes[a].attr("title"), Some("One Piece"));
        assert_eq!(doc.nodes[a].text(), "One Piece");
        let imgs = doc.descendant_images(a);
        assert_eq!(imgs[0].1, "/c/1.jpg");
    }

    #[test]
    fn nested_same_tag_is_balanced() {
        let doc = Document::parse("<div><div>inner</div>tail</div>");
        let divs = doc.nodes_by_tag("div");
        assert_eq!(divs.len(), 2);
        assert!(doc.nodes[divs[0]].text().contains("tail"));
        assert_eq!(doc.nodes[divs[0]].children.len(), 1);
    }

    #[test]
    fn script_and_style_are_not_markup_or_text() {
        let html = r#"<div class="reading-content"><script>var x="<img src='/fake.jpg'>";</script><style>.a:before{content:"<a href='/manga/fake'>"}</style><img src="/real/1.jpg"><img data-src="/real/2.jpg" src="data:image/gif;base64,AAA"></div>"#;
        let doc = Document::parse(html);
        assert_eq!(doc.nodes_by_tag("img").len(), 2);
        assert_eq!(doc.nodes_by_tag("a").len(), 0);
        assert_eq!(doc.text(), "");
        let c = doc.nodes_by_tag("div")[0];
        let imgs: Vec<String> = doc.descendant_images(c).into_iter().map(|(_, u)| u).collect();
        assert_eq!(imgs, vec!["/real/1.jpg".to_string(), "/real/2.jpg".to_string()]);
    }

    #[test]
    fn lazy_attributes_srcset_and_protocol_relative() {
        let html = r#"
          <img class="a" src="data:image/svg+xml,xxx" data-lazy-src=" //cdn.example/1.jpg ">
          <img class="b" srcset="//cdn.example/s.jpg 300w, //cdn.example/l.jpg 800w">
          <img class="c" data-srcset="/m.jpg 200w, /xl.jpg 1200w" src="/placeholder.gif">
          <img class="d" data-original="/o.png" src="/tiny.gif">
          <img class="e" data-echo="/echo.webp">
          <img class="f" data-cfsrc="/cf.jpg" src="/cf.jpg">
        "#;
        let doc = Document::parse(html);
        let got: Vec<String> = doc
            .nodes_by_tag("img")
            .into_iter()
            .filter_map(|i| doc.image_url(i))
            .collect();
        assert_eq!(
            got,
            vec![
                "//cdn.example/1.jpg",
                "//cdn.example/l.jpg",
                "/xl.jpg",
                "/o.png",
                "/echo.webp",
                "/cf.jpg"
            ]
        );
    }

    #[test]
    fn decodes_entities_and_numeric_refs() {
        assert_eq!(decode_entities("A &amp; B &#8217; &#x27;"), "A & B ’ '");
        assert_eq!(text_of("<p>Hello &amp; <b>bye</b></p>"), "Hello & bye");
    }

    #[test]
    fn unbalanced_and_optional_tags_are_tolerated() {
        let html = "<ul><li>one<li>two</ul><p>para<div id=x>block</div><img src=/x.jpg>";
        let doc = Document::parse(html);
        assert_eq!(doc.nodes_by_tag("li").len(), 2);
        assert_eq!(doc.nodes_by_tag("div").len(), 1);
        assert_eq!(doc.nodes_by_tag("img").len(), 1);
        assert_eq!(doc.nodes[doc.nodes_by_tag("div")[0]].text(), "block");
    }

    #[test]
    fn comments_and_doctype_are_skipped() {
        let html = "<!DOCTYPE html><!-- <a href='/manga/fake'>Fake</a> --><a href='/manga/real'>Real Title</a>";
        let doc = Document::parse(html);
        assert_eq!(doc.nodes_by_tag("a").len(), 1);
        assert_eq!(doc.nodes[doc.nodes_by_tag("a")[0]].attr("href"), Some("/manga/real"));
    }
}
