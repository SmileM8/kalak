//! Tag presentation and search.
//!
//! Scrapers return tags in wildly different casings (`slice of life`,
//! `SLICE OF LIFE`, `Slice Of Life`). The UI keeps the original string for
//! source filtering, but displays a consistent, polished Title Case and
//! searches through a punctuation-insensitive normal form.

/// Joining words that stay lowercase inside a Title-Cased tag.
const SMALL_WORDS: &[&str] = &[
    "a", "an", "and", "as", "at", "but", "by", "for", "from", "in", "into", "nor", "of",
    "on", "onto", "or", "over", "per", "the", "to", "via", "vs", "with",
];

/// Short all-caps tags that must never become "Gl" or "Bdsm".
const ACRONYMS: &[&str] = &[
    "GL", "BL", "BDSM", "LGBT", "LGBTQ", "LGBTQ+", "RPG", "NSFW", "SFW", "OVA", "ONA", "TV",
    "3D", "4K", "GIF", "CGI", "ID", "DJ", "MC",
];

fn title_word(word: &str) -> String {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out: String = first.to_uppercase().collect();
    out.push_str(&chars.as_str().to_lowercase());
    out
}

/// `"s l i c e"`-safe title casing for one whitespace/hyphen-delimited word.
fn title_token(token: &str) -> String {
    let upper = token.to_uppercase();
    if ACRONYMS.contains(&upper.as_str()) {
        return upper;
    }
    // Preserve mixed-case acronyms such as "SciFi"? No — normalize ordinary
    // words, but keep digit-led genre forms like "4-koma" -> "4-Koma" and
    // "2.5D" intact via per-part casing below.
    if token.contains('-') {
        let parts: Vec<&str> = token.split('-').collect();
        let mut out = Vec::with_capacity(parts.len());
        for (i, part) in parts.iter().enumerate() {
            if part.is_empty() {
                continue;
            }
            let lower = part.to_lowercase();
            let cased = if i > 0 && SMALL_WORDS.contains(&lower.as_str()) {
                lower
            } else {
                title_token(part)
            };
            out.push(cased);
        }
        return out.join("-");
    }
    if token.contains('/') {
        return token
            .split('/')
            .map(|part| {
                if part.is_empty() {
                    String::new()
                } else {
                    title_token(part)
                }
            })
            .collect::<Vec<_>>()
            .join("/");
    }
    title_word(token)
}

/// Polished display casing for a tag. Idempotent; original whitespace is
/// collapsed and underscores become spaces (`slice_of_life` -> `Slice of Life`).
pub fn display_tag(raw: &str) -> String {
    let cleaned = raw.replace('_', " ");
    let tokens: Vec<&str> = cleaned.split_whitespace().collect();
    let last = tokens.len().saturating_sub(1);
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    for (i, token) in tokens.iter().enumerate() {
        let lower = token.to_lowercase();
        // Keep joining words lowercase except at the two ends of the tag.
        if i > 0 && i < last && SMALL_WORDS.contains(&lower.as_str()) {
            out.push(lower);
        } else {
            out.push(title_token(token));
        }
    }
    out.join(" ")
}

/// Search/filter key: lowercase, alphanumeric only. Makes `Sci-Fi`, `sci fi`
/// and `SCIFI` equivalent, and makes `Slice of Life` searchable as
/// `slice`, `of life` or `sliceoflife`.
pub fn normalize_key(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// True when two raw tag strings mean the same tag regardless of casing,
/// spaces, hyphens or punctuation.
pub fn same_tag(a: &str, b: &str) -> bool {
    let ka = normalize_key(a);
    !ka.is_empty() && ka == normalize_key(b)
}

/// Case-/punctuation-insensitive multi-token tag search. Every whitespace
/// token must appear in the normalized tag, so `"slice life"` matches
/// `Slice of Life` while `"slice horror"` does not.
pub fn matches_query(raw_tag: &str, query: &str) -> bool {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(normalize_key)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return true;
    }
    let key = normalize_key(raw_tag);
    if key.is_empty() {
        return false;
    }
    tokens.iter().all(|t| key.contains(t.as_str()))
}

/// Indices into `tags` that match `query`, in their original order. An empty
/// or whitespace-only query returns every tag.
pub fn filter_tags(tags: &[String], query: &str) -> Vec<usize> {
    tags.iter()
        .enumerate()
        .filter(|(_, t)| matches_query(t, query))
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_common_tags() {
        assert_eq!(display_tag("slice of life"), "Slice of Life");
        assert_eq!(display_tag("science fiction"), "Science Fiction");
        assert_eq!(display_tag("sci-fi"), "Sci-Fi");
        assert_eq!(display_tag("school life"), "School Life");
        assert_eq!(display_tag("martial arts"), "Martial Arts");
        assert_eq!(display_tag("shounen ai"), "Shounen Ai");
        assert_eq!(display_tag("4-koma"), "4-Koma");
        assert_eq!(display_tag("slice_of_life"), "Slice of Life");
        assert_eq!(display_tag("  SLICE   OF   LIFE  "), "Slice of Life");
    }

    #[test]
    fn acronyms_are_preserved_or_normalized() {
        assert_eq!(display_tag("GL"), "GL");
        assert_eq!(display_tag("gl"), "GL");
        assert_eq!(display_tag("bdsm"), "BDSM");
        assert_eq!(display_tag("LGBTQ+"), "LGBTQ+");
        assert_eq!(display_tag("RPG"), "RPG");
    }

    #[test]
    fn punctuation_and_unicode_are_safe() {
        assert_eq!(display_tag("boys' love"), "Boys' Love");
        assert_eq!(display_tag("action/adventure"), "Action/Adventure");
        assert_eq!(display_tag("pokémon"), "Pokémon");
        assert_eq!(display_tag(""), "");
        assert_eq!(display_tag("   "), "");
        assert_eq!(display_tag("—"), "—");
    }

    #[test]
    fn idempotent_for_samples() {
        for raw in [
            "slice of life",
            "SLICE OF LIFE",
            "Sci-Fi",
            "magic academy",
            "4-koma",
            "pokémon",
            "a tale of two cities",
        ] {
            let once = display_tag(raw);
            assert_eq!(display_tag(&once), once, "not idempotent: {raw:?}");
        }
    }

    #[test]
    fn joining_words_lowercase_inside_but_capitalized_at_ends() {
        assert_eq!(display_tag("the beginning of the end"), "The Beginning of the End");
        assert_eq!(display_tag("of mice and men"), "Of Mice and Men");
        assert_eq!(display_tag("stand up for"), "Stand Up For");
    }

    #[test]
    fn search_is_case_and_punctuation_insensitive() {
        assert!(matches_query("Slice of Life", "slice"));
        assert!(matches_query("Slice of Life", "SLICE OF"));
        assert!(matches_query("Sci-Fi", "sci fi"));
        assert!(matches_query("sci fi", "Sci-Fi"));
        assert!(matches_query("Sci-Fi", "scifi"));
        assert!(!matches_query("Slice of Life", "horror"));
    }

    #[test]
    fn search_tokens_are_and_combined() {
        assert!(matches_query("Romantic Comedy", "rom com"));
        assert!(matches_query("Slice of Life", "slice life"));
        assert!(!matches_query("Romantic Drama", "rom com"));
    }

    #[test]
    fn empty_query_returns_all_in_order() {
        let tags: Vec<String> = ["action", "romance", "slice of life", "sci-fi"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(filter_tags(&tags, ""), vec![0, 1, 2, 3]);
        assert_eq!(filter_tags(&tags, "   "), vec![0, 1, 2, 3]);
        assert_eq!(filter_tags(&tags, "SCI"), vec![3]);
        assert_eq!(filter_tags(&tags, "life"), vec![2]);
        assert!(filter_tags(&tags, "mecha").is_empty());
    }

    #[test]
    fn same_tag_ignores_casing_and_separators() {
        assert!(same_tag("Slice of Life", "slice-of-life"));
        assert!(same_tag("Sci-Fi", "SCIFI"));
        assert!(!same_tag("Action", "Adventure"));
        assert!(!same_tag("", ""));
        assert_eq!(normalize_key("Sci-Fi & Fantasy!"), "scififantasy");
    }
}
