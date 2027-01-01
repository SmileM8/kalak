//! On-disk layout, settings and the offline library (favourites + downloads).
//!
//! Everything lives inside the app folder:
//!
//! ```text
//! kalak/
//!   config.json                     settings
//!   state/library.json              favourites + downloaded chapters
//!   state/history.json              last chapter opened per manga
//!   state/progress.json             per-chapter reading positions (resume)
//!   cache/thumbs/…                  thumbnail disk cache (survives restarts)
//!   library/<Source>/<Manga>/…      downloaded pages .cbz / page images
//!   runtime/suwayomi/…              the managed Suwayomi server
//! ```

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// App root. `KALAK_HOME` wins, otherwise the working directory (so launching
/// `kalak.exe` from its folder keeps everything inside that folder).
pub fn root() -> PathBuf {
    if let Ok(p) = std::env::var("KALAK_HOME") {
        let p = PathBuf::from(p);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn config_path() -> PathBuf {
    root().join("config.json")
}
pub fn library_path() -> PathBuf {
    root().join("state").join("library.json")
}
pub fn thumbs_dir() -> PathBuf {
    root().join("cache").join("thumbs")
}
pub fn manga_dir_root() -> PathBuf {
    root().join("library")
}
pub fn themes_path() -> PathBuf {
    root().join("state").join("themes.json")
}
pub fn history_path() -> PathBuf {
    root().join("state").join("history.json")
}
/// Per-chapter reading positions (see [`ReadingProgress`]), separate from the
/// one-row-per-manga history.
pub fn progress_path() -> PathBuf {
    root().join("state").join("progress.json")
}
/// Manually grayed chapters, keyed exactly like [`progress_path`] entries but
/// independent from real reading positions. Clearing marks never erases where
/// the reader left off.
pub fn read_marks_path() -> PathBuf {
    root().join("state").join("read_marks.json")
}
pub fn screenshots_dir() -> PathBuf {
    root().join("screenshots")
}
pub fn store_state_path() -> PathBuf {
    root().join("state").join("store.json")
}
pub fn runtime_dir() -> PathBuf {
    root().join("runtime").join("suwayomi")
}
pub fn server_jar() -> PathBuf {
    runtime_dir().join(format!(
        "Suwayomi-Server-{}.jar",
        crate::server::PINNED_VERSION.trim_start_matches('v')
    ))
}

/// A user-defined folder/category of sources shown as a filter in Browse.
/// Membership is stored by source name so it survives registry reordering.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct SourceGroup {
    pub name: String,
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Suwayomi endpoint. Auto-managed server listens here.
    pub server_url: String,
    /// Explicit java.exe path; empty means auto-detect.
    pub java_path: String,
    /// Start/stop the managed server with the app.
    pub auto_start_server: bool,
    /// Parallel chapter downloads.
    pub max_downloads: usize,
    /// Store downloaded chapters as .cbz (true) or loose images (false).
    pub download_as_cbz: bool,
    /// Reveal NSFW-rated sources. Off by default; the old `show_nsfw` key is
    /// intentionally ignored so upgrading keeps adult sources hidden until the
    /// user turns them on from the Sources view.
    pub nsfw_sources: bool,
    /// Built-in source names explicitly turned off in the Sources tab. Empty
    /// means every source is on, so existing configs and newly added sources
    /// are visible in Browse by default.
    pub disabled_sources: Vec<String>,
    /// User-defined offline groups (categories), in display order.
    pub groups: Vec<String>,
    /// "native" (built-in Rust scrapers, default) or "suwayomi".
    pub engine: String,
    /// Reader zoom multiplier: 1.0 = the whole page fits the window.
    pub reader_zoom: f32,
    /// true = fit width (zoomed in), false = fit the whole page.
    pub reader_fit_width: bool,
    /// Flip chapter lists so the first chapter is at the top. Off keeps each
    /// list in its normal order; the detail toolbar can reset it any time.
    pub chapters_reversed: bool,
    /// Width of a browse grid card in pixels (persisted so the choice sticks).
    pub browse_card_size: f32,
    /// Width of an offline grid card in pixels.
    pub offline_card_size: f32,
    /// Offline tab: true = list rows, false = cover grid.
    pub offline_list_view: bool,
    /// Double-clicking the reader toggles zoom unless this is off.
    pub reader_double_click_zoom: bool,
    /// Browse tab: hide the sources side panel to give the grid more room.
    pub sidebar_collapsed: bool,
    /// User-defined groups for the built-in sources (add/remove/assign).
    pub source_groups: Vec<SourceGroup>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server_url: "http://127.0.0.1:4567".to_string(),
            java_path: String::new(),
            auto_start_server: true,
            max_downloads: 3,
            download_as_cbz: true,
            nsfw_sources: false,
            disabled_sources: Vec::new(),
            groups: Vec::new(),
            engine: "native".to_string(),
            reader_zoom: 1.0,
            reader_fit_width: false,
            chapters_reversed: false,
            browse_card_size: 144.0,
            offline_card_size: 176.0,
            offline_list_view: false,
            reader_double_click_zoom: true,
            sidebar_collapsed: false,
            source_groups: Vec::new(),
        }
    }
}

/// Remembers the last seen extension-store fingerprint so kalak can tell the
/// user when the catalogue changed.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct StoreState {
    pub fingerprint: String,
    pub checked_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LocalChapter {
    pub id: i64,
    pub name: String,
    pub number: f32,
    /// Relative path inside the app folder (folder or .cbz file).
    pub path: String,
    pub is_cbz: bool,
    pub pages: usize,
}

impl LocalChapter {
    pub fn abs_path(&self) -> PathBuf {
        root().join(&self.path)
    }
}

/// A chapter as seen on the site the last time the detail page was fetched.
/// Stored so the offline view works with no network at all.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteChapter {
    /// Source chapter id (kept so offline rows match downloaded files).
    pub id: i64,
    pub name: String,
    pub number: f32,
    pub page_count: i32,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LibraryEntry {
    pub key: String,
    pub manga_id: i64,
    pub source_id: i64,
    pub source_name: String,
    pub title: String,
    pub thumb_url: String,
    pub author: String,
    pub description: String,
    pub genres: Vec<String>,
    pub favorite: bool,
    pub added_at: i64,
    /// Offline groups this manga belongs to.
    pub groups: Vec<String>,
    /// Series URL on the source site (native engine).
    pub url: String,
    /// Last-known chapter list, refreshed on demand.
    pub remote: Vec<RemoteChapter>,
    /// Unix time of the last successful chapter refresh.
    pub remote_at: i64,
    pub chapters: Vec<LocalChapter>,
    /// True for a .cbz the user imported from disk (no online source).
    pub imported: bool,
    /// True when the entry points at image folders outside the app's library
    /// (scanned in place). Such entries never delete the user's files.
    #[serde(default)]
    pub folder_import: bool,
}

impl LibraryEntry {
    pub fn has_downloads(&self) -> bool {
        !self.chapters.is_empty()
    }
}

/// One "you opened this chapter" row for the History tab. It stores enough
/// metadata to reopen the chapter even when the manga is not a favourite.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HistoryEntry {
    pub key: String,
    pub manga_id: i64,
    pub source_id: i64,
    pub source_name: String,
    pub title: String,
    pub thumb_url: String,
    /// Native series URL (empty for legacy/Suwayomi entries).
    pub url: String,
    pub chapter_id: i64,
    pub chapter_name: String,
    pub chapter_number: f32,
    pub chapter_url: String,
    /// True when the chapter was read from disk (downloaded/imported).
    pub local: bool,
    pub read_at: i64,
}

/// Hard cap on how many per-chapter reading positions live in
/// `state/progress.json`. When a new one would exceed this, the entries with
/// the oldest `updated_at` are dropped first (the entry being saved is never
/// dropped, even if the system clock stepped backwards).
pub const MAX_PROGRESS_ENTRIES: usize = 500;

/// Saved reading position of one chapter, persisted in `state/progress.json`.
///
/// This is deliberately separate from [`HistoryEntry`]: history keeps one row
/// per manga (the last chapter opened), while progress keeps one independent
/// position for every chapter of every manga — online, downloaded, imported
/// CBZ or scanned folder alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadingProgress {
    /// 0-based index of the page the reader was on. Entries returned by the
    /// store always satisfy `page < pages`.
    pub page: usize,
    /// Number of pages the chapter had when the position was saved. Used to
    /// detect a changed page count and as the upper bound for `page`.
    pub pages: usize,
    /// Unix timestamp in seconds of the last save.
    pub updated_at: i64,
}

impl Default for ReadingProgress {
    fn default() -> Self {
        Self {
            page: 0,
            pages: 0,
            updated_at: 0,
        }
    }
}

#[allow(dead_code)]
impl ReadingProgress {
    /// How far through the chapter this position is, as a fraction in
    /// `0.0..=1.0`: the first page is `0.0`, the last page is `1.0`, and a
    /// zero- or one-page chapter is `0.0`.
    pub fn fraction(&self) -> f32 {
        if self.pages <= 1 {
            return 0.0;
        }
        let saved_last = (self.pages - 1) as f32;
        let page = self.page.min(self.pages - 1) as f32;
        page / saved_last
    }

    /// 0-based page to open in a chapter that currently has `page_count`
    /// pages (`0` when there is nothing to show yet).
    ///
    /// * Same page count (or a saved entry without a usable page count):
    ///   the saved index, clamped to `0..page_count`.
    /// * Different page count: proportional to [`Self::fraction`], rounded to
    ///   the nearest page, so a position halfway through a 11-page scan stays
    ///   halfway through a 21-page one. The result is always in bounds.
    pub fn resume_page(&self, page_count: usize) -> usize {
        if page_count == 0 {
            return 0;
        }
        let last = page_count - 1;
        if self.pages == 0 || self.pages == page_count || self.pages == 1 {
            return self.page.min(last);
        }
        let saved_last = self.pages - 1;
        let page = self.page.min(saved_last) as u128;
        // u128 keeps absurd/hand-edited counts from overflowing on multiply.
        let scaled = (page * last as u128 + saved_last as u128 / 2) / saved_last as u128;
        (scaled as usize).min(last)
    }
}

/// Stable key for the reading position of one chapter.
///
/// Format: `"{manga_key}|chapter:{chapter_identity}"`, e.g.
/// `"1/234|chapter:98765"`, where `manga_key` is [`crate::model::Manga::key`]
/// (`"{source_id}/{manga_id}"`) and `chapter_identity` identifies the chapter
/// within that manga. Prefer the numeric id via [`chapter_progress_key`]:
/// downloaded chapters keep the online `Chapter.id` as their
/// `LocalChapter.id`, native scrapers hash the chapter URL into the id, and
/// imported CBZ/folder chapters get a stable hash id too — so an online read
/// and a later offline read of the same chapter resolve to the same key.
///
/// The key is an opaque UTF-8 string: `|`, `/`, `:`, spaces and non-ASCII are
/// all fine. Surrounding whitespace on either part is trimmed. Positions
/// saved under manually built keys are looked up verbatim (after trimming the
/// whole key); only keys built here are removed by
/// [`Store::clear_manga_progress`].
pub fn progress_key(manga_key: &str, chapter_identity: &str) -> String {
    format!("{}|chapter:{}", manga_key.trim(), chapter_identity.trim())
}

/// [`progress_key`] for a chapter identified by its numeric id, passed as
/// text (`chapter.id.to_string()`): `Chapter.id`, `ChapterRef.id` (what the
/// viewer carries) or `LocalChapter.id`.
pub fn chapter_progress_key(manga_key: &str, chapter_identity: &str) -> String {
    progress_key(manga_key, chapter_identity)
}

pub struct Store {
    pub cfg: Config,
    pub library: HashMap<String, LibraryEntry>,
    pub store_state: StoreState,
    pub themes: crate::theme::ThemeFile,
    pub history: Vec<HistoryEntry>,
    /// Per-chapter reading positions keyed by [`progress_key`]. Persisted in
    /// `state/progress.json`; independent of `history`.
    pub progress: BTreeMap<String, ReadingProgress>,
    /// Chapters the user marked as read through the chapter context menu,
    /// keyed by [`progress_key`]. Kept separate from `progress` so a mark has
    /// no fake page count and resetting marks cannot destroy reading positions.
    pub read_marks: BTreeMap<String, i64>,
    /// Where `progress` is persisted. `None` means the default
    /// [`progress_path`], resolved lazily so `KALAK_HOME` is honoured. Unit
    /// tests point this at a temporary file instead of the real app state.
    progress_file: Option<PathBuf>,
    read_marks_file: Option<PathBuf>,
}

impl Store {
    pub fn load() -> Self {
        let cfg = read_json::<Config>(&config_path()).unwrap_or_default();
        let mut library =
            read_json::<HashMap<String, LibraryEntry>>(&library_path()).unwrap_or_default();
        // Older builds let a manga join a group without favoriting it, which
        // hid it from Offline. Repair those existing rows once on load.
        let repaired_grouped_favorites = favorite_grouped_entries(&mut library);
        let store_state = read_json::<StoreState>(&store_state_path()).unwrap_or_default();
        let themes = read_json::<crate::theme::ThemeFile>(&themes_path()).unwrap_or_default();
        let history = read_json::<Vec<HistoryEntry>>(&history_path()).unwrap_or_default();
        // Tolerant by construction: a missing, corrupt or half-valid file
        // yields an empty/partial map and never blocks startup.
        let progress = load_progress_from(&progress_path());
        let read_marks = load_read_marks_from(&read_marks_path());
        let store = Self {
            cfg,
            library,
            store_state,
            themes,
            history,
            progress,
            read_marks,
            progress_file: None,
            read_marks_file: None,
        };
        if repaired_grouped_favorites {
            store.save_library();
        }
        store
    }

    pub fn save_config(&self) {
        let _ = write_json(&config_path(), &self.cfg);
    }

    pub fn save_library(&self) {
        let _ = write_json(&library_path(), &self.library);
    }

    pub fn save_themes(&self) {
        let _ = write_json(&themes_path(), &self.themes);
    }

    pub fn save_store_state(&self) {
        let _ = write_json(&store_state_path(), &self.store_state);
    }

    pub fn save_history(&self) {
        let _ = write_json(&history_path(), &self.history);
    }

    /// Remember the last chapter opened for a manga. One row per manga, newest
    /// first, capped so the file cannot grow forever.
    pub fn record_history(&mut self, entry: HistoryEntry) {
        self.history.retain(|h| h.key != entry.key);
        self.history.insert(0, entry);
        self.history.truncate(200);
        self.save_history();
    }

    pub fn remove_history(&mut self, key: &str) {
        self.history.retain(|h| h.key != key);
        self.save_history();
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        self.save_history();
    }

    // ------------------------------------------------------ reading progress

    /// Persist the whole progress map to `state/progress.json` atomically
    /// (write `.tmp`, then rename). Called automatically by
    /// [`Self::save_reading_progress`], [`Self::clear_reading_progress`] and
    /// [`Self::clear_manga_progress`]; public so callers can force a flush
    /// (e.g. on app exit) or persist after editing `progress` directly.
    pub fn save_progress(&self) {
        let _ = write_json(&self.progress_file(), &self.progress);
    }

    fn progress_file(&self) -> PathBuf {
        self.progress_file.clone().unwrap_or_else(progress_path)
    }

    fn read_marks_file(&self) -> PathBuf {
        self.read_marks_file.clone().unwrap_or_else(read_marks_path)
    }

    pub fn save_read_marks(&self) {
        let _ = write_json(&self.read_marks_file(), &self.read_marks);
    }

    /// Whether this chapter was manually grayed with "Mark previous chapters
    /// as read". Actual reading progress is stored separately.
    pub fn is_chapter_marked_read(&self, key: &str) -> bool {
        self.read_marks.contains_key(key.trim())
    }

    /// Add manual read marks for `keys` and persist once when anything is new.
    /// Returns how many keys were newly added.
    pub fn mark_chapters_read(&mut self, keys: &[String]) -> usize {
        let now = now_secs();
        let mut added = 0usize;
        for key in keys {
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            if !self.read_marks.contains_key(key) {
                self.read_marks.insert(key.to_string(), now);
                added += 1;
            }
        }
        if added > 0 {
            self.save_read_marks();
        }
        added
    }

    /// Number of manual read marks belonging to one manga (`key|chapter:…`).
    pub fn manual_read_count(&self, manga_key: &str) -> usize {
        let manga_key = manga_key.trim();
        if manga_key.is_empty() {
            return 0;
        }
        let prefix = format!("{manga_key}|chapter:");
        self.read_marks
            .range(prefix.clone()..)
            .take_while(|(k, _)| k.starts_with(&prefix))
            .count()
    }

    /// Remove every manual read mark for one manga. Real reading positions and
    /// history are left untouched. Returns the number of marks removed.
    pub fn clear_manual_read_marks(&mut self, manga_key: &str) -> usize {
        let manga_key = manga_key.trim();
        if manga_key.is_empty() {
            return 0;
        }
        let prefix = format!("{manga_key}|chapter:");
        let before = self.read_marks.len();
        self.read_marks.retain(|k, _| !k.starts_with(&prefix));
        let removed = before - self.read_marks.len();
        if removed > 0 {
            self.save_read_marks();
        }
        removed
    }

    /// The saved reading position for `key`, if any and not cleared.
    ///
    /// `key` is whatever was passed to [`Self::save_reading_progress`] (or
    /// built with [`progress_key`] / [`chapter_progress_key`]); surrounding
    /// whitespace is ignored, everything else is exact and case-sensitive.
    /// Damaged rows are skipped at load time, so this only ever returns a
    /// position stored for exactly this chapter.
    pub fn reading_progress(&self, key: &str) -> Option<ReadingProgress> {
        self.progress.get(key.trim()).copied()
    }

    /// Remember where the reader left off in one chapter and persist it
    /// immediately (atomic write of `state/progress.json`).
    ///
    /// * `key` — chapter key, see [`progress_key`] / [`chapter_progress_key`].
    /// * `page` — 0-based page index; clamped to `pages - 1`.
    /// * `pages` — the chapter's page count. Saves with `pages == 0` (or a
    ///   blank key) are ignored, so an unloaded or empty reader can never
    ///   erase a previously saved position.
    ///
    /// `updated_at` is set to the current Unix time. The map is capped at
    /// [`MAX_PROGRESS_ENTRIES`]; the least recently updated chapters are
    /// evicted first. Call this when a chapter is closed, left for another
    /// chapter, or the app exits — not on every frame.
    pub fn save_reading_progress(&mut self, key: String, page: usize, pages: usize) {
        self.save_reading_progress_at(key, page, pages, now_secs());
    }

    /// Timestamp-injectable core of [`Self::save_reading_progress`] (used by
    /// unit tests to exercise retention deterministically).
    fn save_reading_progress_at(&mut self, key: String, page: usize, pages: usize, now: i64) {
        if apply_progress_save(&mut self.progress, &key, page, pages, now) {
            self.save_progress();
        }
    }

    /// Forget the saved position for one chapter. Returns true when an entry
    /// was removed; only then is the file rewritten. Other chapters and
    /// history are untouched.
    #[allow(dead_code)]
    pub fn clear_reading_progress(&mut self, key: &str) -> bool {
        if self.progress.remove(key.trim()).is_some() {
            self.save_progress();
            true
        } else {
            false
        }
    }

    /// Forget every saved position of one manga, i.e. all keys of the form
    /// `"{manga_key}|chapter:…"` built with [`progress_key`]. Returns how many
    /// entries were removed and persists only when something changed.
    ///
    /// Keys built by hand in another format are not matched. History is
    /// untouched.
    pub fn clear_manga_progress(&mut self, manga_key: &str) -> usize {
        let manga_key = manga_key.trim();
        if manga_key.is_empty() {
            return 0;
        }
        let prefix = format!("{manga_key}|chapter:");
        let before = self.progress.len();
        self.progress.retain(|k, _| !k.starts_with(&prefix));
        let removed = before - self.progress.len();
        if removed > 0 {
            self.save_progress();
        }
        removed
    }

    /// Insert or update the library row for a manga. Returns the entry key.
    pub fn upsert(&mut self, manga: &crate::model::Manga, source_name: &str) -> String {
        let key = manga.key();
        let e = self.library.entry(key.clone()).or_insert_with(|| LibraryEntry {
            key: key.clone(),
            manga_id: manga.id,
            source_id: manga.source_id,
            source_name: source_name.to_string(),
            added_at: now_secs(),
            ..Default::default()
        });
        if !manga.title.is_empty() {
            e.title = manga.title.clone();
        }
        if !manga.thumbnail_url.is_empty() {
            e.thumb_url = manga.thumbnail_url.clone();
        }
        if let Some(a) = &manga.author {
            if !a.is_empty() {
                e.author = a.clone();
            }
        }
        if let Some(d) = &manga.description {
            if !d.is_empty() {
                e.description = d.clone();
            }
        }
        if !manga.genre.is_empty() {
            e.genres = manga.genre.clone();
        }
        if !source_name.is_empty() {
            e.source_name = source_name.to_string();
        }
        if !manga.url.is_empty() {
            e.url = manga.url.clone();
        }
        key
    }

    pub fn register_chapter(&mut self, key: &str, ch: LocalChapter) {
        if let Some(e) = self.library.get_mut(key) {
            if let Some(existing) = e.chapters.iter_mut().find(|c| c.id == ch.id) {
                *existing = ch;
            } else {
                e.chapters.push(ch);
                e.chapters.sort_by(|a, b| {
                    b.number
                        .partial_cmp(&a.number)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            }
        }
    }

    /// Create a group if it does not exist yet. Returns true when newly added.
    pub fn ensure_group(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        if self.cfg.groups.iter().any(|g| g.eq_ignore_ascii_case(name)) {
            return false;
        }
        self.cfg.groups.push(name.to_string());
        self.save_config();
        true
    }

    pub fn remove_group(&mut self, name: &str) {
        self.cfg.groups.retain(|g| g != name);
        for entry in self.library.values_mut() {
            entry.groups.retain(|g| g != name);
        }
        self.save_config();
        self.save_library();
    }

    /// Create a user-defined source group. Names are trimmed, capped at 40
    /// characters and unique case-insensitively.
    pub fn ensure_source_group(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 40 {
            return false;
        }
        if self
            .cfg
            .source_groups
            .iter()
            .any(|g| g.name.eq_ignore_ascii_case(name))
        {
            return false;
        }
        self.cfg.source_groups.push(SourceGroup {
            name: name.to_string(),
            sources: Vec::new(),
        });
        self.save_config();
        true
    }

    /// Remove a source group definition. The sources themselves are untouched.
    pub fn remove_source_group(&mut self, name: &str) -> bool {
        let before = self.cfg.source_groups.len();
        self.cfg
            .source_groups
            .retain(|g| !g.name.eq_ignore_ascii_case(name));
        if self.cfg.source_groups.len() != before {
            self.save_config();
            true
        } else {
            false
        }
    }

    /// Add or remove one source from a user-defined source group.
    pub fn set_source_in_group(&mut self, group: &str, source: &str, member: bool) -> bool {
        let Some(g) = self
            .cfg
            .source_groups
            .iter_mut()
            .find(|g| g.name.eq_ignore_ascii_case(group))
        else {
            return false;
        };
        let had = g.sources.iter().any(|s| s == source);
        if member && !had {
            g.sources.push(source.to_string());
        } else if !member && had {
            g.sources.retain(|s| s != source);
        } else {
            return false;
        }
        self.save_config();
        true
    }

    /// Turn one built-in source on or off. Turning it off adds its name to
    /// `disabled_sources`; turning it on removes every case-insensitive match.
    /// Returns true only when the setting changed, and persists immediately.
    pub fn set_source_enabled(&mut self, source: &str, enabled: bool) -> bool {
        if update_source_enabled(&mut self.cfg.disabled_sources, source, enabled) {
            self.save_config();
            true
        } else {
            false
        }
    }

    /// Add or remove one manga from one group. Putting a manga into a group
    /// also makes it a favourite, so it stays visible in the Offline library
    /// even when it has no downloaded chapters yet. Returns whether membership
    /// actually changed.
    pub fn set_group_membership(&mut self, key: &str, group: &str, member: bool) -> bool {
        let Some(entry) = self.library.get_mut(key) else {
            return false;
        };
        let had = entry.groups.iter().any(|g| g == group);
        if member && !had {
            entry.groups.push(group.to_string());
            entry.favorite = true;
        } else if !member && had {
            entry.groups.retain(|g| g != group);
        } else {
            return false;
        }
        self.save_library();
        true
    }

    /// Flip one manga's membership in a group.
    pub fn toggle_group(&mut self, key: &str, group: &str) -> bool {
        let member = self
            .library
            .get(key)
            .map(|e| e.groups.iter().any(|g| g == group))
            .unwrap_or(false);
        self.set_group_membership(key, group, !member)
    }

    /// Replace the saved chapter snapshot for a manga already in the library.
    pub fn record_remote(&mut self, key: &str, chapters: &[crate::model::Chapter]) {
        if let Some(entry) = self.library.get_mut(key) {
            let mut remote: Vec<RemoteChapter> = Vec::with_capacity(chapters.len());
            for c in chapters {
                let duplicate = remote.iter().any(|r| {
                    r.id == c.id
                        || (!c.name.is_empty() && r.name.eq_ignore_ascii_case(&c.name))
                });
                if duplicate {
                    continue;
                }
                remote.push(RemoteChapter {
                    id: c.id,
                    name: c.name.clone(),
                    number: c.chapter_number,
                    page_count: c.page_count,
                    url: c.url.clone(),
                });
            }
            entry.remote = remote;
            entry.remote_at = now_secs();
            self.save_library();
        }
    }

    pub fn is_downloaded(&self, key: &str, chapter_id: i64) -> bool {
        self.library
            .get(key)
            .map(|e| e.chapters.iter().any(|c| c.id == chapter_id))
            .unwrap_or(false)
    }

    pub fn remove_chapter(&mut self, key: &str, chapter_id: i64) {
        if let Some(e) = self.library.get_mut(key) {
            e.chapters.retain(|c| c.id != chapter_id);
        }
    }
}

/// Insert or refresh one reading position in `entries`, enforcing the
/// retention cap. Returns false when the save is unusable (blank key or no
/// pages) and nothing changed.
fn apply_progress_save(
    entries: &mut BTreeMap<String, ReadingProgress>,
    key: &str,
    page: usize,
    pages: usize,
    updated_at: i64,
) -> bool {
    let key = key.trim();
    if key.is_empty() || pages == 0 {
        return false;
    }
    entries.insert(
        key.to_string(),
        ReadingProgress {
            page: page.min(pages - 1),
            pages,
            updated_at: updated_at.max(0),
        },
    );
    prune_progress(entries, Some(key), MAX_PROGRESS_ENTRIES);
    true
}

/// Drop the least recently updated entries until at most `max` remain.
/// `keep` (the entry just saved) is never dropped, even when its timestamp is
/// older than everything else because the system clock stepped backwards.
/// Ties on `updated_at` are broken by key so eviction is deterministic.
fn prune_progress(
    entries: &mut BTreeMap<String, ReadingProgress>,
    keep: Option<&str>,
    max: usize,
) {
    if entries.len() <= max {
        return;
    }
    let mut oldest: Vec<(i64, String)> = entries
        .iter()
        .filter(|(k, _)| Some(k.as_str()) != keep)
        .map(|(k, p)| (p.updated_at, k.clone()))
        .collect();
    oldest.sort_unstable();
    let remove = entries.len().saturating_sub(max).min(oldest.len());
    for (_, key) in oldest.into_iter().take(remove) {
        entries.remove(&key);
    }
}

/// Read `state/progress.json` (or an injected path). Missing/unreadable
/// files yield an empty map; malformed content is repaired entry by entry in
/// [`progress_from_json`]. Never panics and never returns an error.
fn load_progress_from(path: &Path) -> BTreeMap<String, ReadingProgress> {
    let Ok(bytes) = std::fs::read(path) else {
        return BTreeMap::new();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return BTreeMap::new();
    };
    progress_from_json(&value)
}

/// Read `state/read_marks.json` tolerantly. Blank keys and non-numeric rows
/// are skipped so one damaged entry cannot discard the rest of the marks.
fn load_read_marks_from(path: &Path) -> BTreeMap<String, i64> {
    let Some(serde_json::Value::Object(rows)) =
        read_json::<serde_json::Value>(path)
    else {
        return BTreeMap::new();
    };
    let mut marks = BTreeMap::new();
    for (raw_key, raw_time) in rows {
        let key = raw_key.trim();
        let Some(time) = raw_time.as_i64() else {
            continue;
        };
        if !key.is_empty() {
            marks.insert(key.to_string(), time.max(0));
        }
    }
    marks
}

/// Decode whatever was on disk into a clean, bounded progress map.
///
/// Accepted shapes:
/// * the format kalak writes: `{ "<key>": { "page", "pages", "updated_at" }, … }`
/// * a versioned envelope `{ "version": 1, "entries": { …same map… } }`
///
/// A wrong top-level shape yields an empty map. Inside the map each row is
/// decoded independently, so one damaged row cannot destroy the others:
/// blank keys, non-object rows, wrong field types, missing/zero `pages` rows
/// are skipped; an out-of-range `page` is clamped to `pages - 1`; a negative
/// `updated_at` becomes 0; unknown extra fields are ignored. Files with more
/// than [`MAX_PROGRESS_ENTRIES`] rows are trimmed to the newest ones.
fn progress_from_json(value: &serde_json::Value) -> BTreeMap<String, ReadingProgress> {
    let serde_json::Value::Object(map) = value else {
        return BTreeMap::new();
    };
    let entries = match map.get("entries") {
        Some(serde_json::Value::Object(inner))
            if map.get("version").is_some_and(|v| v.is_number()) =>
        {
            inner
        }
        _ => map,
    };
    let mut out = BTreeMap::new();
    for (raw_key, raw) in entries {
        let key = raw_key.trim();
        if key.is_empty() || !raw.is_object() {
            continue;
        }
        // ReadingProgress has #[serde(default)] so partially filled rows
        // (e.g. from a newer/older build) decode field by field.
        let Ok(mut p) = serde_json::from_value::<ReadingProgress>(raw.clone()) else {
            continue;
        };
        if p.pages == 0 {
            continue;
        }
        p.page = p.page.min(p.pages - 1);
        p.updated_at = p.updated_at.max(0);
        out.insert(key.to_string(), p);
    }
    prune_progress(&mut out, None, MAX_PROGRESS_ENTRIES);
    out
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let data = serde_json::to_vec_pretty(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Filesystem-safe path segment, capped so Windows never hits MAX_PATH.
pub fn sanitize(name: &str, max: usize) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        let bad = matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || ch.is_control();
        out.push(if bad { '_' } else { ch });
    }
    let trimmed = out.trim().trim_end_matches('.').to_string();
    let mut s: String = trimmed.chars().take(max).collect();
    if s.is_empty() {
        s = "untitled".to_string();
    }
    // Windows reserved device names.
    const RESERVED: [&str; 9] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "LPT1",
    ];
    if RESERVED.iter().any(|r| s.eq_ignore_ascii_case(r)) {
        s.push('_');
    }
    s
}

/// Directory holding one manga's downloaded chapters.
pub fn manga_dir(source_name: &str, title: &str, manga_id: i64) -> PathBuf {
    manga_dir_root()
        .join(sanitize(source_name, 40))
        .join(format!("{} [{}]", sanitize(title, 90), manga_id))
}

/// Absolute path (inside the app folder) where a chapter will be stored.
pub fn chapter_target(
    source_name: &str,
    title: &str,
    manga_id: i64,
    chapter_name: &str,
    as_cbz: bool,
) -> PathBuf {
    let dir = manga_dir(source_name, title, manga_id);
    let base = sanitize(chapter_name, 80);
    if as_cbz {
        dir.join(format!("{base}.cbz"))
    } else {
        dir.join(base)
    }
}

/// Relative form used in `library.json`, so the folder can be moved.
pub fn relative_to_root(path: &Path) -> String {
    let r = root();
    match path.strip_prefix(&r) {
        Ok(p) => p.to_string_lossy().replace('\\', "/"),
        Err(_) => path.to_string_lossy().replace('\\', "/"),
    }
}

/// One chapter discovered while scanning an image folder tree.
#[derive(Debug, Clone)]
pub struct ScannedChapter {
    pub name: String,
    pub dir: PathBuf,
    pub pages: usize,
    pub number: f32,
}

/// One manga folder discovered by [`scan_image_folders`].
#[derive(Debug, Clone)]
pub struct ScannedManga {
    pub title: String,
    pub dir: PathBuf,
    pub chapters: Vec<ScannedChapter>,
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Imported folder".to_string())
}

fn subdirs_sorted(dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default();
    dirs.sort_by(|a, b| {
        let an = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
        crate::cbz::natural_cmp(an, bn)
    });
    dirs
}

fn parse_chapter_number(name: &str) -> Option<f32> {
    let mut num = String::new();
    let mut seen = false;
    for ch in name.chars() {
        if ch.is_ascii_digit() || (ch == '.' && seen) {
            seen = true;
            num.push(ch);
        } else if seen {
            break;
        }
    }
    num.parse::<f32>().ok().filter(|n| *n > 0.0)
}

fn looks_like_chapter_folder(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    let numeric = l
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '_' | ' '));
    numeric
        || l.contains("chapter")
        || l.contains("chap")
        || l.starts_with("ch.")
        || l.starts_with("ch ")
        || l.starts_with("ch_")
        || l.contains("volume")
        || l.contains("vol.")
        || l.starts_with("vol ")
        || l.contains("episode")
        || l.contains("part ")
        || l.contains("part_")
}

fn scanned_single(title: &str, dir: &Path, pages: usize) -> ScannedManga {
    ScannedManga {
        title: title.to_string(),
        dir: dir.to_path_buf(),
        chapters: vec![ScannedChapter {
            name: "Chapter 1".to_string(),
            dir: dir.to_path_buf(),
            pages,
            number: 1.0,
        }],
    }
}

fn scan_candidate(dir: &Path, out: &mut Vec<ScannedManga>) {
    let direct = folder_pages(dir);
    if !direct.is_empty() {
        let title = folder_name(dir);
        out.push(scanned_single(&title, dir, direct.len()));
        return;
    }
    let kids = subdirs_sorted(dir);
    let image_kids: Vec<PathBuf> = kids
        .iter()
        .filter(|k| !folder_pages(k).is_empty())
        .cloned()
        .collect();
    // A folder whose children are chapter folders (Ch. 1, 2, Vol. 1, …)
    // becomes one manga with several chapters. Otherwise the children are
    // treated as separate manga and scanning continues downwards.
    let looks_grouped = !image_kids.is_empty()
        && (kids.len() == 1
            || image_kids
                .iter()
                .all(|k| looks_like_chapter_folder(&folder_name(k))));
    if looks_grouped {
        let title = folder_name(dir);
        let mut chapters: Vec<ScannedChapter> = Vec::new();
        for (i, k) in image_kids.iter().enumerate() {
            let pages = folder_pages(k).len();
            let name = folder_name(k);
            let number = parse_chapter_number(&name).unwrap_or((i + 1) as f32);
            chapters.push(ScannedChapter {
                name,
                dir: k.clone(),
                pages,
                number,
            });
        }
        chapters.sort_by(|a, b| {
            a.number
                .partial_cmp(&b.number)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out.push(ScannedManga {
            title,
            dir: dir.to_path_buf(),
            chapters,
        });
        return;
    }
    for k in kids {
        scan_candidate(&k, out);
    }
}

/// Scan a folder for manga to add to the offline library in place.
///
/// * A folder that directly contains images is one manga with one chapter.
/// * Otherwise each immediate subfolder is a manga. If a subfolder itself has
///   no images but its children are chapter folders, it becomes one manga with
///   those chapters.
/// * Deeper folder levels are followed when no images are found at that level.
pub fn scan_image_folders(root: &Path) -> Vec<ScannedManga> {
    let mut out = Vec::new();
    if !root.is_dir() {
        return out;
    }
    let direct = folder_pages(root);
    if !direct.is_empty() {
        let title = folder_name(root);
        out.push(scanned_single(&title, root, direct.len()));
        return out;
    }
    for child in subdirs_sorted(root) {
        scan_candidate(&child, &mut out);
    }
    out
}

/// Find CBZ and ZIP archives recursively under a folder.
pub fn scan_cbz_files(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut pending = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            let path = entry.path();
            if file_type.is_dir() {
                pending.push(path);
            } else if file_type.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("cbz") || ext.eq_ignore_ascii_case("zip"))
                    .unwrap_or(false)
            {
                files.push(path);
            }
        }
    }
    files.sort_by_cached_key(|path| path.to_string_lossy().to_lowercase());
    Ok(files)
}

/// Page image files of a downloaded folder, in natural order.
pub fn folder_pages(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .map(crate::cbz::is_image_name)
                            .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort_by(|a, b| {
        let an = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
        crate::cbz::natural_cmp(an, bn)
    });
    files
}

/// Apply an on/off choice to the persisted list of hidden built-in sources.
/// Names are compared case-insensitively and stored in their canonical casing.
fn update_source_enabled(disabled: &mut Vec<String>, source: &str, enabled: bool) -> bool {
    let name = source.trim();
    if name.is_empty() {
        return false;
    }
    let before = disabled.len();
    if enabled {
        disabled.retain(|s| !s.eq_ignore_ascii_case(name));
        disabled.len() != before
    } else if disabled.iter().any(|s| s.eq_ignore_ascii_case(name)) {
        false
    } else {
        disabled.push(name.to_string());
        true
    }
}

/// Old library files could contain grouped manga that were never favorited.
/// Make those visible in Offline and report whether anything changed.
fn favorite_grouped_entries(library: &mut HashMap<String, LibraryEntry>) -> bool {
    let mut changed = false;
    for entry in library.values_mut() {
        if !entry.groups.is_empty() && !entry.favorite {
            entry.favorite = true;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_tree(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kalak-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn scans_manga_folders_and_chapter_subfolders() {
        let root = temp_tree("scan");
        // One manga folder with loose images (naturally sorted).
        write(&root.join("Manga A").join("1.jpg"), b"x");
        write(&root.join("Manga A").join("2.jpg"), b"x");
        write(&root.join("Manga A").join("10.png"), b"x");
        write(&root.join("Manga A").join("meta.json"), b"{}");
        // One manga folder whose children are chapter folders.
        write(&root.join("Manga B").join("Chapter 1").join("1.webp"), b"x");
        write(&root.join("Manga B").join("Chapter 2").join("1.webp"), b"x");
        write(&root.join("Manga B").join("Chapter 2").join("2.webp"), b"x");

        let mut found = scan_image_folders(&root);
        found.sort_by(|a, b| a.title.cmp(&b.title));
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].title, "Manga A");
        assert_eq!(found[0].chapters.len(), 1);
        assert_eq!(found[0].chapters[0].pages, 3);
        assert_eq!(found[1].title, "Manga B");
        assert_eq!(found[1].chapters.len(), 2);
        assert_eq!(found[1].chapters[0].number, 1.0);
        assert_eq!(found[1].chapters[1].pages, 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scanning_a_manga_folder_directly_makes_one_entry() {
        let root = temp_tree("direct");
        write(&root.join("1.webp"), b"x");
        write(&root.join("2.jpg"), b"x");
        let found = scan_image_folders(&root);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].chapters.len(), 1);
        assert_eq!(found[0].chapters[0].pages, 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_cbz_archives_recursively_and_ignores_other_files() {
        let root = temp_tree("cbz-scan");
        write(&root.join("Series A.cbz"), b"archive");
        write(&root.join("Nested").join("Series B.ZIP"), b"archive");
        write(&root.join("Nested").join("cover.jpg"), b"image");

        let found = scan_cbz_files(&root).unwrap();
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|path| path.ends_with("Series A.cbz")));
        assert!(found.iter().any(|path| path.ends_with("Series B.ZIP")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn absolute_chapter_paths_are_kept() {
        let dir = temp_tree("abs");
        let rel = relative_to_root(&dir);
        let ch = LocalChapter {
            path: rel,
            ..Default::default()
        };
        assert_eq!(ch.abs_path(), dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -------------------------------------------------- reading progress

    fn temp_progress_path(dir: &Path) -> PathBuf {
        dir.join("state").join("progress.json")
    }

    /// A `Store` whose only durable file is the progress file under `dir`.
    /// It never consults the global `KALAK_HOME` root, so these tests are safe
    /// to run in parallel with each other and with the rest of the suite.
    fn progress_store(dir: &Path) -> Store {
        let path = temp_progress_path(dir);
        Store {
            cfg: Config::default(),
            library: HashMap::new(),
            store_state: StoreState::default(),
            themes: Default::default(),
            history: Vec::new(),
            progress: load_progress_from(&path),
            read_marks: load_read_marks_from(&dir.join("state").join("read_marks.json")),
            progress_file: Some(path),
            read_marks_file: Some(dir.join("state").join("read_marks.json")),
        }
    }

    #[test]
    fn progress_keys_are_stable_and_accept_arbitrary_identities() {
        assert_eq!(progress_key("1/234", "98765"), "1/234|chapter:98765");
        assert_eq!(
            chapter_progress_key("1/234", &98765i64.to_string()),
            "1/234|chapter:98765"
        );
        assert_eq!(
            chapter_progress_key("-1/-42", &(-42i64).to_string()),
            "-1/-42|chapter:-42"
        );
        // Surrounding whitespace on either part is trimmed; inner characters
        // (URLs, unicode, `|`, `/`, `:`) are kept verbatim.
        assert_eq!(
            progress_key("  1/234 ", " https://example.test/ch/1?a=1&b=2 "),
            "1/234|chapter:https://example.test/ch/1?a=1&b=2"
        );
        assert_eq!(
            progress_key("1/2", "卷 1|第 3 话"),
            "1/2|chapter:卷 1|第 3 话"
        );
        assert!(progress_path().ends_with(Path::new("state").join("progress.json")));
    }

    #[test]
    fn reading_progress_round_trips_through_disk() {
        let dir = temp_tree("progress-roundtrip");
        let file = temp_progress_path(&dir);
        let key = chapter_progress_key("1/234", &98765i64.to_string());
        let before = now_secs();
        {
            let mut store = progress_store(&dir);
            assert!(store.reading_progress(&key).is_none());
            assert!(!file.exists(), "loading must not create the file");
            store.save_reading_progress(key.clone(), 12, 40);

            let saved = store.reading_progress(&key).unwrap();
            assert_eq!((saved.page, saved.pages), (12, 40));
            assert!(saved.updated_at >= before && saved.updated_at <= now_secs());
            assert!(file.exists());
            // Atomic write (tmp + rename) leaves no temporary file behind.
            assert!(!file.with_extension("tmp").exists());
            // Progress is a separate structure: history is not touched.
            assert!(store.history.is_empty());
        }
        // The on-disk file is the documented plain map keyed by chapter key.
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(raw["1/234|chapter:98765"]["page"], 12);
        assert_eq!(raw["1/234|chapter:98765"]["pages"], 40);
        assert_eq!(raw.as_object().unwrap().len(), 1);

        // A fresh store pointed at the same folder behaves like a restarted
        // app: the saved page comes back.
        let reopened = progress_store(&dir);
        let saved = reopened.reading_progress(&key).unwrap();
        assert_eq!((saved.page, saved.pages), (12, 40));
        assert!(saved.updated_at >= before);
        // Opening for reading never rewrites the file.
        let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        assert!(reopened.reading_progress(&key).is_some());
        assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), mtime);
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manual_read_marks_persist_separately_and_reset_per_manga() {
        let dir = temp_tree("read-marks");
        let manga = "1/42";
        let first = chapter_progress_key(manga, &1i64.to_string());
        let second = chapter_progress_key(manga, &2i64.to_string());
        let other = chapter_progress_key("1/420", &2i64.to_string());
        {
            let mut store = progress_store(&dir);
            store.save_reading_progress(second.clone(), 3, 20);
            assert_eq!(store.mark_chapters_read(&[first.clone(), first.clone()]), 1);
            assert_eq!(store.mark_chapters_read(&[second.clone(), other.clone()]), 2);
            assert_eq!(store.manual_read_count(manga), 2);
            assert_eq!(store.manual_read_count("1/420"), 1);
            assert!(store.is_chapter_marked_read(&first));
            assert!(store.is_chapter_marked_read(&second));
            assert!(!store.is_chapter_marked_read("   "));
            let marks_file = dir.join("state").join("read_marks.json");
            assert!(marks_file.is_file());
            // A mark never invents a page position or overwrites real progress.
            assert!(store.reading_progress(&first).is_none());
            assert_eq!(store.reading_progress(&second).unwrap().page, 3);
        }
        let mut reopened = progress_store(&dir);
        assert_eq!(reopened.manual_read_count(manga), 2);
        assert!(reopened.is_chapter_marked_read(&other));
        // Reset affects only this manga's manual marks. Another manga's mark
        // and this manga's actual reading position both survive.
        assert_eq!(reopened.clear_manual_read_marks(manga), 2);
        assert_eq!(reopened.clear_manual_read_marks(manga), 0);
        assert!(!reopened.is_chapter_marked_read(&first));
        assert!(!reopened.is_chapter_marked_read(&second));
        assert!(reopened.is_chapter_marked_read(&other));
        assert_eq!(reopened.reading_progress(&second).unwrap().page, 3);
        let after_reset = progress_store(&dir);
        assert_eq!(after_reset.manual_read_count(manga), 0);
        assert!(after_reset.is_chapter_marked_read(&other));
        drop(after_reset);

        // A damaged marks file loads as empty and can be repaired by saving.
        write(&dir.join("state").join("read_marks.json"), b"{bad json");
        assert!(load_read_marks_from(&dir.join("state").join("read_marks.json")).is_empty());
        let mut repaired = progress_store(&dir);
        assert_eq!(repaired.mark_chapters_read(&[first]), 1);
        assert!(progress_store(&dir).is_chapter_marked_read(
            &chapter_progress_key(manga, &1i64.to_string())
        ));
        drop(repaired);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reading_progress_is_independent_per_chapter_and_manga() {
        let dir = temp_tree("progress-separate");
        let mut store = progress_store(&dir);
        let a1 = chapter_progress_key("1/2", &10i64.to_string());
        let a2 = chapter_progress_key("1/2", &11i64.to_string());
        // Prefix manga key + same chapter id must not collide with "1/2".
        let b1 = chapter_progress_key("1/23", &10i64.to_string());
        // Imported CBZ/folder style ids (negative, hash-derived).
        let imported = chapter_progress_key("-1/-7", &(-7i64).to_string());
        // Arbitrary hand-built keys are opaque strings and work too.
        let manual = "my own key/with|stuff:漫画".to_string();

        store.save_reading_progress(a1.clone(), 4, 20);
        store.save_reading_progress(a2.clone(), 19, 20);
        store.save_reading_progress(b1.clone(), 0, 1);
        store.save_reading_progress(imported.clone(), 7, 8);
        store.save_reading_progress(manual.clone(), 2, 6);

        assert_eq!(store.reading_progress(&a1).unwrap().page, 4);
        assert_eq!(store.reading_progress(&a2).unwrap().page, 19);
        assert_eq!(store.reading_progress(&b1).unwrap().page, 0);
        assert_eq!(store.reading_progress(&imported).unwrap().page, 7);
        assert_eq!(store.reading_progress(&manual).unwrap().page, 2);
        assert_eq!(
            store.reading_progress(&chapter_progress_key("1/2", &12i64.to_string())),
            None
        );

        // History is one row per manga and has no page column; adding a
        // history row, and updating one chapter's progress, leave the other
        // chapters' positions alone.
        store.history.push(HistoryEntry {
            key: "1/2".into(),
            chapter_id: 10,
            ..Default::default()
        });
        store.save_reading_progress(a1.clone(), 5, 20);
        assert_eq!(store.reading_progress(&a1).unwrap().page, 5);
        assert_eq!(store.reading_progress(&a2).unwrap().page, 19);
        assert_eq!(store.history.len(), 1);
        assert_eq!(store.history[0].chapter_id, 10);

        // Clearing one chapter removes only that chapter, in memory and on
        // disk, and leaves history untouched.
        assert!(store.clear_reading_progress(&a1));
        assert!(!store.clear_reading_progress(&a1));
        assert!(store.reading_progress(&a1).is_none());
        assert_eq!(store.reading_progress(&a2).unwrap().page, 19);
        assert_eq!(store.reading_progress(&b1).unwrap().page, 0);
        assert_eq!(store.history.len(), 1);

        let mut reopened = progress_store(&dir);
        assert!(reopened.reading_progress(&a1).is_none());
        assert_eq!(reopened.reading_progress(&a2).unwrap().page, 19);
        assert_eq!(reopened.reading_progress(&b1).unwrap().page, 0);
        assert_eq!(reopened.reading_progress(&imported).unwrap().page, 7);
        assert_eq!(reopened.reading_progress(&manual).unwrap().page, 2);

        // Bulk clear by manga matches only "{manga_key}|chapter:" keys.
        assert_eq!(reopened.clear_manga_progress("1/2"), 1);
        assert_eq!(reopened.clear_manga_progress("1/2"), 0);
        assert_eq!(reopened.clear_manga_progress("  "), 0);
        assert!(reopened.reading_progress(&a2).is_none());
        assert!(
            reopened.reading_progress(&b1).is_some(),
            "a manga key that is a prefix of another must not be cleared"
        );
        assert!(reopened.reading_progress(&imported).is_some());
        assert!(reopened.reading_progress(&manual).is_some());
        let after = progress_store(&dir);
        assert!(after.reading_progress(&a2).is_none());
        assert!(after.reading_progress(&b1).is_some());
        assert!(after.reading_progress(&manual).is_some());
        drop(after);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_clamps_pages_and_ignores_unusable_positions() {
        let dir = temp_tree("progress-sanitize");
        let file = temp_progress_path(&dir);
        let mut store = progress_store(&dir);

        // Invalid saves do nothing and never create the file.
        store.save_reading_progress(String::new(), 3, 10);
        store.save_reading_progress("   ".to_string(), 3, 10);
        store.save_reading_progress(chapter_progress_key("1/2", &3i64.to_string()), 3, 0);
        assert!(store.progress.is_empty());
        assert!(!file.exists());

        // `page` is a 0-based index and is clamped inside the chapter. Keys
        // are trimmed on save and lookup.
        store.save_reading_progress(" 1/2|chapter:3 ".to_string(), 99, 10);
        let p = store.reading_progress("1/2|chapter:3").unwrap();
        assert_eq!((p.page, p.pages), (9, 10));
        assert_eq!(store.reading_progress("  1/2|chapter:3  ").unwrap().page, 9);
        assert_eq!(store.progress.len(), 1);

        // An unloaded/empty reader (pages == 0) must not wipe a good spot.
        let saved = store.reading_progress("1/2|chapter:3").unwrap();
        store.save_reading_progress("1/2|chapter:3".to_string(), 0, 0);
        assert_eq!(store.reading_progress("1/2|chapter:3"), Some(saved));

        // The only page of a single-page chapter is index 0.
        let single = chapter_progress_key("1/2", &4i64.to_string());
        store.save_reading_progress(single.clone(), 5, 1);
        let p = store.reading_progress(&single).unwrap();
        assert_eq!((p.page, p.pages), (0, 1));

        // Updating a key overwrites it rather than adding a second row.
        store.save_reading_progress("1/2|chapter:3".to_string(), 2, 10);
        assert_eq!(store.progress.len(), 2);
        assert_eq!(store.reading_progress("1/2|chapter:3").unwrap().page, 2);
        let reopened = progress_store(&dir);
        assert_eq!(reopened.reading_progress("1/2|chapter:3").unwrap().page, 2);
        assert_eq!(
            reopened.reading_progress(&single).unwrap().page,
            0
        );
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_or_odd_progress_files_load_tolerantly() {
        let dir = temp_tree("progress-tolerance");
        let file = temp_progress_path(&dir);

        // Missing file.
        assert!(load_progress_from(&file).is_empty());

        // Unusable contents: all yield an empty map, never panic.
        let garbage_cases: [&[u8]; 7] = [
            b"",
            b"{not json",
            b"null",
            b"[]",
            b"\"text\"",
            b"42",
            b"\xff\xfe\xfd",
        ];
        for garbage in garbage_cases {
            write(&file, garbage);
            assert!(
                load_progress_from(&file).is_empty(),
                "garbage should load as empty: {garbage:?}"
            );
        }

        // A mixture of valid and damaged rows: valid rows survive, damaged
        // rows are skipped and repairable values are clamped.
        write(
            &file,
            br#"{
        "1/1|chapter:1": {"page": 3, "pages": 10, "updated_at": 100},
        "1/1|chapter:2": {"page": 99, "pages": 10, "updated_at": 200, "future_field": [1, 2]},
        "1/1|chapter:3": {"page": 4, "pages": 10, "updated_at": -5},
        "bad type": {"page": "three", "pages": 10, "updated_at": 1},
        "negative": {"page": -1, "pages": 10, "updated_at": 1},
        "zero pages": {"page": 0, "pages": 0, "updated_at": 1},
        "only page": {"page": 2},
        "null row": null,
        "list row": [1, 2, 3],
        "": {"page": 1, "pages": 2, "updated_at": 1},
        "   ": {"page": 1, "pages": 2, "updated_at": 1}
    }"#,
        );
        let loaded = load_progress_from(&file);
        assert_eq!(loaded.len(), 3, "{loaded:?}");
        let a = loaded.get("1/1|chapter:1").unwrap();
        assert_eq!((a.page, a.pages, a.updated_at), (3, 10, 100));
        let b = loaded.get("1/1|chapter:2").unwrap();
        assert_eq!((b.page, b.pages, b.updated_at), (9, 10, 200));
        let c = loaded.get("1/1|chapter:3").unwrap();
        assert_eq!((c.page, c.pages, c.updated_at), (4, 10, 0));

        // A versioned envelope is accepted too (forward/backwards tolerance).
        write(
            &file,
            br#"{"version": 1, "entries": {"1/1|chapter:1": {"page": 1, "pages": 5, "updated_at": 50}}}"#,
        );
        let loaded = load_progress_from(&file);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.get("1/1|chapter:1").unwrap().page, 1);

        // A corrupt file never blocks a later save: valid JSON replaces it
        // and survives the next load.
        write(&file, b"{ definitely broken");
        let mut store = progress_store(&dir);
        assert!(store.reading_progress("1/1|chapter:1").is_none());
        store.save_reading_progress("1/1|chapter:1".to_string(), 6, 8);
        let reopened = progress_store(&dir);
        assert_eq!(reopened.reading_progress("1/1|chapter:1").unwrap().page, 6);
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn progress_retention_keeps_the_newest_entries_bounded() {
        let dir = temp_tree("progress-retention");
        let file = temp_progress_path(&dir);
        let mut store = progress_store(&dir);

        let total = MAX_PROGRESS_ENTRIES + 10;
        for i in 0..total {
            let key = chapter_progress_key("1/1", &(i as i64).to_string());
            store.save_reading_progress_at(key, i % 7, 20, 1_000 + i as i64);
        }
        assert_eq!(store.progress.len(), MAX_PROGRESS_ENTRIES);
        // The ten oldest saves were evicted; the newest 500 remain.
        for i in 0..total {
            let key = chapter_progress_key("1/1", &(i as i64).to_string());
            let found = store.reading_progress(&key);
            assert_eq!(found.is_some(), i >= 10, "entry {i}");
            if let Some(p) = found {
                assert_eq!(p.updated_at, 1_000 + i as i64);
            }
        }
        // The cap is on disk too, not just in memory.
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(raw.as_object().unwrap().len(), MAX_PROGRESS_ENTRIES);
        drop(raw);

        // Re-saving a still-kept old chapter refreshes its recency; the next
        // new save then evicts the next-oldest entry instead of it.
        let mut store = progress_store(&dir);
        assert_eq!(store.progress.len(), MAX_PROGRESS_ENTRIES);
        let refreshed = chapter_progress_key("1/1", &10i64.to_string());
        store.save_reading_progress_at(refreshed.clone(), 3, 20, 50_000);
        let newest = chapter_progress_key("1/1", &99_999i64.to_string());
        store.save_reading_progress_at(newest.clone(), 1, 20, 50_001);
        assert_eq!(store.progress.len(), MAX_PROGRESS_ENTRIES);
        assert_eq!(store.reading_progress(&refreshed).unwrap().updated_at, 50_000);
        assert!(store
            .reading_progress(&chapter_progress_key("1/1", &11i64.to_string()))
            .is_none());
        assert!(store.reading_progress(&newest).is_some());

        // Even if the clock jumps backwards, the entry being saved is never
        // the one that gets dropped.
        let backwards = chapter_progress_key("1/1", &99_998i64.to_string());
        store.save_reading_progress_at(backwards.clone(), 2, 20, 1);
        assert_eq!(store.progress.len(), MAX_PROGRESS_ENTRIES);
        let p = store
            .reading_progress(&backwards)
            .expect("the just-saved entry must survive");
        assert_eq!((p.page, p.updated_at), (2, 1));
        assert!(store
            .reading_progress(&chapter_progress_key("1/1", &12i64.to_string()))
            .is_none());
        assert!(store.reading_progress(&newest).is_some());
        assert!(store.reading_progress(&refreshed).is_some());
        let reopened = progress_store(&dir);
        assert_eq!(reopened.progress.len(), MAX_PROGRESS_ENTRIES);
        assert!(reopened.reading_progress(&backwards).is_some());
        assert!(reopened
            .reading_progress(&chapter_progress_key("1/1", &12i64.to_string()))
            .is_none());
        drop(reopened);

        // An oversized hand-edited/old file is trimmed to the newest entries
        // when loaded.
        let mut big = BTreeMap::new();
        for i in 0..(MAX_PROGRESS_ENTRIES + 25) {
            big.insert(
                format!("old/{i}"),
                ReadingProgress {
                    page: 0,
                    pages: 1,
                    updated_at: i as i64,
                },
            );
        }
        write_json(&file, &big).unwrap();
        let trimmed = load_progress_from(&file);
        assert_eq!(trimmed.len(), MAX_PROGRESS_ENTRIES);
        for i in 0..(MAX_PROGRESS_ENTRIES + 25) {
            assert_eq!(
                trimmed.contains_key(&format!("old/{i}")),
                i >= 25,
                "entry {i}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fraction_and_resume_page_handle_changed_page_counts() {
        let p = |page, pages| ReadingProgress {
            page,
            pages,
            updated_at: 0,
        };
        // fraction: 0.0 on the first page, 1.0 on the last, 0.0 when unknown.
        assert_eq!(p(0, 10).fraction(), 0.0);
        assert!((p(5, 11).fraction() - 0.5).abs() < 1e-6);
        assert_eq!(p(9, 10).fraction(), 1.0);
        assert_eq!(p(0, 0).fraction(), 0.0);
        assert_eq!(p(0, 1).fraction(), 0.0);

        // Same page count: the saved page index is used as-is.
        assert_eq!(p(6, 10).resume_page(10), 6);
        assert_eq!(p(9, 10).resume_page(10), 9);
        // Fewer pages: never lands past the end.
        assert_eq!(p(9, 10).resume_page(4), 3);
        assert_eq!(p(99, 10).resume_page(10), 9);
        // More/fewer pages: keeps the relative place in the chapter.
        assert_eq!(p(0, 10).resume_page(21), 0);
        assert_eq!(p(9, 10).resume_page(21), 20);
        assert_eq!(p(5, 11).resume_page(21), 10);
        assert_eq!(p(5, 11).resume_page(5), 2);
        assert_eq!(p(4, 9).resume_page(17), 8);
        // Unknown saved page count: clamp only. Empty new chapter: page 0.
        assert_eq!(p(3, 0).resume_page(10), 3);
        assert_eq!(p(30, 0).resume_page(10), 9);
        assert_eq!(p(5, 10).resume_page(0), 0);
        // One-page saved/new chapters collapse to the first page.
        assert_eq!(p(0, 1).resume_page(8), 0);
        assert_eq!(p(3, 10).resume_page(1), 0);
        // Absurd values must not overflow or panic.
        let huge = ReadingProgress {
            page: usize::MAX,
            pages: usize::MAX,
            updated_at: 0,
        };
        assert_eq!(huge.resume_page(usize::MAX), usize::MAX - 1);
        assert_eq!(huge.resume_page(10), 9);
        assert!(p(4, 9).resume_page(usize::MAX) <= usize::MAX - 1);
        assert_eq!(p(10, 10).resume_page(usize::MAX), usize::MAX - 1);
    }

    #[test]
    fn grouping_a_manga_favorites_it_automatically() {
        let dir = temp_tree("group-favorite");
        let mut store = progress_store(&dir);
        let entry = LibraryEntry {
            key: "1/42".to_string(),
            title: "Grouped but not downloaded".to_string(),
            ..Default::default()
        };
        store.library.insert(entry.key.clone(), entry);
        assert!(!store.library["1/42"].favorite);

        assert!(store.toggle_group("1/42", "Weekend"));
        assert!(store.library["1/42"].favorite, "grouping must favorite the manga");
        assert_eq!(store.library["1/42"].groups, vec!["Weekend".to_string()]);

        // Repeating a membership change is a no-op and removing a manga from
        // a group does not undo the favourite flag.
        assert!(!store.set_group_membership("1/42", "Weekend", true));
        assert!(store.set_group_membership("1/42", "Weekend", false));
        assert!(store.library["1/42"].groups.is_empty());
        assert!(store.library["1/42"].favorite);
        assert!(!store.set_group_membership("missing", "Weekend", true));
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn older_grouped_manga_are_repaired_into_favorites() {
        let mut library = HashMap::new();
        for (key, favorite, groups) in [
            ("plain", false, vec![]),
            ("grouped", false, vec!["Weekend".to_string()]),
            ("favorite", true, vec!["Weekend".to_string()]),
        ] {
            library.insert(
                key.to_string(),
                LibraryEntry {
                    key: key.to_string(),
                    favorite,
                    groups,
                    ..Default::default()
                },
            );
        }
        assert!(favorite_grouped_entries(&mut library));
        assert!(library["grouped"].favorite);
        assert!(!library["plain"].favorite);
        assert!(library["favorite"].favorite);
        assert!(!favorite_grouped_entries(&mut library), "repair is idempotent");
    }

    #[test]
    fn retired_proxy_key_is_ignored_and_no_longer_written() {
        let old: Config = serde_json::from_str(
            r#"{"proxy":"socks5h://127.0.0.1:9050","reader_zoom":1.2,"show_nsfw":true}"#,
        )
        .unwrap();
        assert!((old.reader_zoom - 1.2).abs() < 1e-6);
        assert!(!old.nsfw_sources);
        let saved = serde_json::to_value(&old).unwrap();
        assert!(saved.get("proxy").is_none(), "retired setting must not persist");
        assert!(saved.get("show_nsfw").is_none(), "old NSFW key must not persist");
        assert_eq!(saved["nsfw_sources"], false);
    }

    #[test]
    fn chapter_order_preference_defaults_to_normal_and_round_trips() {
        let old: Config = serde_json::from_str(r#"{"reader_zoom":1.25}"#).unwrap();
        assert!(!old.chapters_reversed);
        let cfg = Config {
            chapters_reversed: true,
            ..Config::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let again: Config = serde_json::from_str(&json).unwrap();
        assert!(again.chapters_reversed);
    }

    #[test]
    fn source_groups_default_for_old_configs_and_round_trip() {
        // Old config.json files have no source_groups field at all.
        let old: Config = serde_json::from_str(r#"{"reader_zoom":1.25}"#).unwrap();
        assert!(old.source_groups.is_empty());
        assert!((old.reader_zoom - 1.25).abs() < 1e-6);

        let cfg: Config = serde_json::from_str(
            r#"{
                "groups": ["Library only"],
                "source_groups": [
                    {"name": "Daily", "sources": ["Comick", "MangaDex"]},
                    {"name": "Empty"}
                ]
            }"#,
        )
        .unwrap();
        // Source groups are independent of the existing library groups.
        assert_eq!(cfg.groups, vec!["Library only".to_string()]);
        assert_eq!(cfg.source_groups.len(), 2);
        assert_eq!(cfg.source_groups[0].name, "Daily");
        assert_eq!(
            cfg.source_groups[0].sources,
            vec!["Comick".to_string(), "MangaDex".to_string()]
        );
        assert!(cfg.source_groups[1].sources.is_empty());
        let json = serde_json::to_string(&cfg).unwrap();
        let again: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(again.source_groups, cfg.source_groups);
    }

    #[test]
    fn source_toggles_default_on_and_round_trip() {
        // Existing config.json files have no disabled_sources field: every
        // source stays on after upgrading, and newly added sources default on.
        let old: Config = serde_json::from_str(r#"{"show_nsfw":true}"#).unwrap();
        assert!(old.disabled_sources.is_empty());
        assert!(!old.nsfw_sources, "adult sources stay hidden after upgrading");
        assert!(!Config::default().nsfw_sources);

        let cfg = Config {
            disabled_sources: vec!["MangaDex".to_string(), "Webtoons".to_string()],
            nsfw_sources: true,
            ..Config::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let again: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(again.disabled_sources, cfg.disabled_sources);
        assert!(again.nsfw_sources);
    }

    #[test]
    fn source_toggle_updates_are_idempotent_and_case_insensitive() {
        let mut off: Vec<String> = Vec::new();
        assert!(update_source_enabled(&mut off, "Webtoons", false));
        assert_eq!(off, vec!["Webtoons".to_string()]);
        // Disabling twice is a no-op, regardless of casing or padding.
        assert!(!update_source_enabled(&mut off, " webtoons ", false));
        assert_eq!(off.len(), 1);
        // Enabling removes the canonical record and is also idempotent.
        assert!(update_source_enabled(&mut off, "WEBTOONS", true));
        assert!(off.is_empty());
        assert!(!update_source_enabled(&mut off, "Webtoons", true));
        // Empty names are ignored.
        assert!(!update_source_enabled(&mut off, "   ", false));
        assert!(off.is_empty());
    }
}
