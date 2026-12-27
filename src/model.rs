//! Data types mirrored from Suwayomi's GraphQL schema.
//!
//! Every field is `#[serde(default)]`-tolerant: extensions/sources are written by
//! hundreds of third-party authors, so a missing or renamed field must never
//! take the app down.

use serde::{Deserialize, Deserializer};

/// Suwayomi 2.3 serialises `Long` scalars as JSON strings while 2.4 uses
/// numbers, so every id is accepted in either form.
pub mod flex {
    use super::*;

    pub fn i64<'de, D>(deserializer: D) -> Result<i64, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            N(i64),
            F(f64),
            S(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::N(n) => Ok(n),
            Raw::F(f) => Ok(f as i64),
            Raw::S(s) => s.trim().parse::<i64>().map_err(serde::de::Error::custom),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Extension {
    pub pkg_name: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub version_name: String,
    #[serde(default)]
    pub is_installed: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    #[serde(default, deserialize_with = "flex::i64")]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub icon_url: String,
    #[serde(default)]
    pub supports_latest: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manga {
    #[serde(default, deserialize_with = "flex::i64")]
    pub id: i64,
    #[serde(default, deserialize_with = "flex::i64")]
    pub source_id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub thumbnail_url: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub genre: Vec<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub in_library: bool,
    /// Native engine key (series URL). Empty for backend-provided entries.
    #[serde(default)]
    pub url: String,
}

impl Manga {
    /// Stable key across sessions and sources.
    pub fn key(&self) -> String {
        format!("{}/{}", self.source_id, self.id)
    }
    pub fn author_line(&self) -> String {
        match (self.author.as_deref(), self.artist.as_deref()) {
            (Some(a), Some(r)) if !a.is_empty() && r != a => format!("{a}  ·  art: {r}"),
            (Some(a), _) if !a.is_empty() => a.to_string(),
            (_, Some(r)) if !r.is_empty() => r.to_string(),
            _ => String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chapter {
    #[serde(default, deserialize_with = "flex::i64")]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub chapter_number: f32,
    #[serde(default)]
    pub page_count: i32,
    #[serde(default)]
    pub scanlator: Option<String>,
    #[serde(default)]
    pub source_order: i32,
    #[serde(default)]
    pub is_read: bool,
    /// Native engine key (chapter URL).
    #[serde(default)]
    pub url: String,
}

impl Chapter {
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            "Chapter"
        } else {
            &self.name
        }
    }
}
