//! Application state, message pump and every action the UI can trigger.
//!
//! Threading model: the UI thread never blocks. Every network/disk operation is
//! spawned onto a shared tokio runtime and reports back through an mpsc channel
//! drained once per frame.

use crate::api::{Api, BrowseKind};
use crate::catalogue::{self, StoreExtension};
use crate::images::ImageCache;
use crate::native::{self, Mode as NativeMode, NativeHttp};
use crate::native::SourceDef as NativeSource;
use crate::theme::{self, Theme, ThemeDef, ThemeFile};
use crate::model::{Chapter, Extension, Manga, Source};
use crate::server::{self, Server, ServerStatus};
use crate::store::{self, LibraryEntry, LocalChapter, Store};
use std::path::PathBuf;
use std::sync::{mpsc, OnceLock};

static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

pub fn init_runtime() {
    let _ = RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .thread_name("kalak-io")
            .build()
            .expect("tokio runtime")
    });
}

fn rt() -> tokio::runtime::Handle {
    RT.get().expect("runtime initialised").handle().clone()
}

/// 128-bit-ish FNV hash, used for thumbnail disk-cache names.
fn fnv_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn thumb_disk_path(url: &str) -> PathBuf {
    store::thumbs_dir().join(format!("{}.img", fnv_hex(url)))
}

/// Which source engine the UI browses with.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    Native,
    /// Legacy 1.x backend; kept only so old state files still deserialize.
    #[allow(dead_code)]
    Suwayomi,
}

impl EngineKind {
    pub fn label(&self) -> &'static str {
        match self {
            EngineKind::Native => "native",
            EngineKind::Suwayomi => "suwayomi",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Browse,
    Extensions,
    Library,
    Downloads,
    History,
    Settings,
}

/// First-run self-provisioning steps (no manual installs needed).
#[derive(Clone, Copy, PartialEq)]
pub enum Provision {
    Jre,
    Jar,
}

/// State of the local Keiyoushi index copy.
pub enum CatalogueState {
    Idle,
    Syncing,
    Ready,
    Failed(String),
}

pub struct DlJob {
    pub id: u64,
    pub key: String,
    pub title: String,
    pub chapter: String,
    pub done: usize,
    pub total: usize,
    pub state: DlState,
    pub control: crate::download::DownloadControl,
    pub request: crate::download::DownloadRequest,
    pub source_id: i64,
    pub chapter_url: String,
    pub native_pages: bool,
    /// Incremented for every attempt. Late messages from an older attempt are
    /// ignored, so Retry can never mix progress with a cancelled run.
    pub generation: u64,
}

#[derive(Debug, PartialEq, Clone)]
pub enum DlState {
    Queued,
    Running,
    Pausing,
    Paused,
    Done,
    Failed(String),
    Cancelled,
}

pub struct Toast {
    pub text: String,
    pub born: f64,
    pub error: bool,
}

/// A destructive action waiting for an explicit confirmation.
#[derive(Clone)]
pub enum ConfirmAction {
    RemoveLibrary {
        key: String,
        keep_files: bool,
    },
    DeleteDownload {
        key: String,
        chapter_id: i64,
    },
}

#[derive(Clone)]
pub struct Confirm {
    pub title: String,
    pub body: String,
    pub action: ConfirmAction,
}

#[derive(Clone)]
pub enum PageSrc {
    Url { url: String, referer: Option<String> },
    File(PathBuf),
    Cbz { path: PathBuf, index: usize },
}

impl PageSrc {
    pub fn key(&self) -> String {
        match self {
            PageSrc::Url { url, .. } => format!("u:{url}"),
            PageSrc::File(p) => format!("f:{}", p.display()),
            PageSrc::Cbz { path, index } => format!("c:{}:{index}", path.display()),
        }
    }
}

enum ImgSource {
    Url {
        url: String,
        referer: Option<String>,
    },
    Thumb {
        id: i64,
        url: String,
        referer: Option<String>,
        native: bool,
    },
    File(PathBuf),
    Cbz { path: PathBuf, index: usize },
}

/// One chapter in a viewer's navigation list. The URL is needed so advancing
/// chapters works for native scrapers too (the old code only had ids and fell
/// back to the legacy Suwayomi API).
#[derive(Clone)]
pub struct ChapterRef {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub number: f32,
}

pub struct Viewer {
    pub title: String,
    pub manga_key: String,
    /// Full manga metadata, so History can be recorded while advancing.
    pub manga: Manga,
    pub chapters: Vec<ChapterRef>,
    pub pos: usize,
    pub pages: Vec<PageSrc>,
    pub index: usize,
    pub zoom: f32,
    pub offset: egui::Vec2,
    pub fit_width: bool,
    pub local: bool,
    pub loading: bool,
    /// Reason the chapter's page list could not be fetched/opened. While this
    /// is set the reader shows an error card with a Retry action.
    pub error: Option<String>,
    /// Pixels of screen per image pixel, fixed for the whole chapter so pages
    /// that differ in resolution no longer jump in size.
    pub base_scale: f32,
    pub base_view: egui::Vec2,
    pub base_fit: bool,
}

impl Viewer {
    fn new(manga: Manga, chapters: Vec<ChapterRef>, pos: usize) -> Self {
        let title = manga.title.clone();
        let manga_key = manga.key();
        Self {
            title,
            manga_key,
            manga,
            chapters,
            pos,
            pages: Vec::new(),
            index: 0,
            zoom: 1.0,
            offset: egui::Vec2::ZERO,
            fit_width: false,
            local: false,
            loading: true,
            error: None,
            base_scale: 0.0,
            base_view: egui::Vec2::ZERO,
            base_fit: false,
        }
    }
}

struct PendingOpen {
    manga: Manga,
    chapters: Vec<ChapterRef>,
    pos: usize,
    /// Unique token so a late response for an older chapter click can never
    /// replace the chapter the reader has since moved to.
    request_id: u64,
    /// Page to use when there is no saved reading progress (e.g. stepping back
    /// into the previous chapter lands on its last page).
    fallback_page: Option<usize>,
}

pub enum Msg {
    Sources(Result<Vec<Source>, String>),
    Extensions(Result<Vec<Extension>, String>),
    ExtAction(String, Result<(), String>),
    Browse {
        seq: u64,
        res: Result<(Vec<Manga>, bool), String>,
    },
    Details(Manga),
    Chapters {
        key: String,
        /// true = this response is for the Offline tab's background refresh.
        offline: bool,
        res: Result<Vec<Chapter>, String>,
    },
    Pages {
        request_id: u64,
        chapter_id: i64,
        res: Result<Vec<String>, String>,
    },
    ImageProgress {
        key: String,
        loaded: u64,
        total: Option<u64>,
        decoding: bool,
    },
    Image {
        key: String,
        res: Result<egui::ColorImage, String>,
    },
    Screenshot(Result<String, String>),
    DlProgress {
        id: u64,
        generation: u64,
        done: usize,
        total: usize,
    },
    DlDone {
        id: u64,
        generation: u64,
        chapter: LocalChapter,
    },
    DlFailed {
        id: u64,
        generation: u64,
        err: String,
    },
    DlPaused {
        id: u64,
        generation: u64,
    },
    DlCancelled {
        id: u64,
        generation: u64,
    },
    CbzImported(Option<Result<LibraryEntry, String>>),
    /// Background search and preparation finished: root and per-file results.
    CbzFolderScanned(Option<(PathBuf, Result<Vec<Result<LibraryEntry, String>>, String>)>),
    /// Background folder scan finished: (root, prepared entries, total pages).
    FolderScanned(Option<(PathBuf, Vec<LibraryEntry>, usize)>),
    ServerProbe(bool),
    ServerPollFailed,
    JreProgress(u8),
    JreReady(Result<(), String>),
    Catalogue(Result<Option<(Vec<StoreExtension>, String)>, String>),
    CatalogueProgress(u8),
    ExtInstalled {
        pkg: String,
        res: Result<(), String>,
        installed: bool,
        source_count: usize,
        source_names: Vec<String>,
    },
    ServerProgress(u8),
    ServerDownloaded(Result<(), String>),
}

pub struct Kalak {
    ctx: egui::Context,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,

    pub api: Api,
    pub server: Server,
    pub store: Store,
    pub images: ImageCache,
    pub logo: Option<egui::TextureHandle>,

    pub engine: EngineKind,
    pub native_http: NativeHttp,
    pub native_sel: Option<usize>,
    pub native_busy: bool,
    pending_referer: Option<String>,

    pub tab: Tab,
    pub toasts: Vec<Toast>,
    pub confirm: Option<Confirm>,

    // browse
    pub sources: Vec<Source>,
    pub sources_loading: bool,
    pub selected_source: Option<i64>,
    pub browse_kind: BrowseKind,
    pub browse_query: String,
    pub results: Vec<Manga>,
    pub results_page: i64,
    pub results_has_next: bool,
    pub results_loading: bool,
    pub browse_seq: u64,
    pub genre_filter: Option<String>,
    /// Tag picker: search box + whether the full tag list is expanded.
    pub tag_query: String,
    pub tags_open: bool,
    /// Cached tag names and filtered row indices, rebuilt only when the result
    /// set or the filter changes (not every frame).
    tags_cache: Vec<String>,
    indices_cache: Vec<usize>,
    cache_key: (u64, usize, Option<String>),
    results_epoch: u64,

    // detail
    pub detail: Option<Manga>,
    pub chapters: Vec<Chapter>,
    pub chapters_loading: bool,

    // extensions
    pub extensions: Vec<Extension>,
    pub ext_loading: bool,
    pub ext_query: String,
    pub ext_only_installed: bool,

    // viewer
    pub viewer: Option<Viewer>,
    pending_open: Option<PendingOpen>,
    next_viewer_request: u64,
    /// Persistent per-chapter reading positions are only written when the
    /// visible page actually changes, never on every repaint.
    last_progress_sig: Option<(String, usize, usize)>,
    progress_dirty: bool,
    /// Hover page scrubber shown from the chapter indicator in the bottom bar.
    pub page_scrubber: crate::reader::PageScrubberState,
    /// Pull-down fast chapter navigation rail.
    pub chapter_rail: crate::reader::ChapterRailState,

    // downloads
    pub downloads: Vec<DlJob>,
    next_dl_id: u64,

    // settings widgets
    pub catalogue: Vec<StoreExtension>,
    pub catalogue_state: CatalogueState,
    pub catalogue_pct: Option<u8>,
    pub ext_busy: Option<String>,
    pending_source_names: Option<Vec<String>>,

    pub theme: Theme,
    pub theme_edit: Theme,
    pub theme_edit_name: String,
    applied_theme: Option<Theme>,

    pub offline_open: Option<String>,
    pub offline_loading: bool,
    pub range_from: String,
    pub range_to: String,
    pub library_group_filter: Option<String>,
    pub new_group_name: String,
    pub show_new_group: bool,
    /// Browse source grouping: active user group filter, plus the inline
    /// "new group" editor state.
    pub source_group_filter: Option<String>,
    pub new_source_group_name: String,
    pub show_new_source_group: bool,

    config_dirty: bool,
    screen_fix_frames: u8,
    pub import_busy: bool,
    /// Page number typed into the reader's jump box.
    pub goto_page: String,
    auto_reset_done: bool,
    boot_retries: u8,
    pub server_pct: Option<u8>,
    pub provisioning: Option<Provision>,
}

impl Kalak {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut store = Store::load();
        // 2.x is Rust-only: force the native engine even if an old config still
        // says "suwayomi", so nothing tries to start a JVM.
        store.cfg.engine = "native".to_string();
        let api = Api::new(&store.cfg.server_url);
        let mut server = Server::default();
        if let Ok(url) = url_port(&store.cfg.server_url) {
            server.port = url;
        }

        crate::ui::install_theme(&cc.egui_ctx);
        crate::fonts::install(&cc.egui_ctx);
        let engine = EngineKind::Native;
        let proxy = proxy_for();

        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            tx,
            rx,
            api,
            server,
            catalogue: catalogue::load_cached().unwrap_or_default(),
            catalogue_state: CatalogueState::Idle,
            catalogue_pct: None,
            ext_busy: None,
            pending_source_names: None,
            theme: ThemeFile::default().active_theme(),
            theme_edit: ThemeFile::default().active_theme(),
            theme_edit_name: theme::DEFAULT_THEME_NAME.to_string(),
            applied_theme: None,
            offline_open: None,
            offline_loading: false,
            range_from: String::new(),
            range_to: String::new(),
            library_group_filter: None,
            new_group_name: String::new(),
            show_new_group: false,
            source_group_filter: None,
            new_source_group_name: String::new(),
            show_new_source_group: false,
            config_dirty: false,
            screen_fix_frames: 45,
            import_busy: false,
            goto_page: String::new(),
            auto_reset_done: false,
            boot_retries: 0,
            server_pct: None,
            provisioning: None,
            store,
            images: ImageCache::default(),
            logo: None,
            engine,
            native_http: NativeHttp::with_proxy(Some(&proxy)),
            native_sel: None,
            native_busy: false,
            pending_referer: None,
            tab: Tab::Browse,
            toasts: Vec::new(),
            confirm: None,
            sources: Vec::new(),
            sources_loading: false,
            selected_source: None,
            browse_kind: BrowseKind::Popular,
            browse_query: String::new(),
            results: Vec::new(),
            results_page: 1,
            results_has_next: false,
            results_loading: false,
            browse_seq: 0,
            genre_filter: None,
            tag_query: String::new(),
            tags_open: false,
            tags_cache: Vec::new(),
            indices_cache: Vec::new(),
            cache_key: (0, 0, None),
            results_epoch: 0,
            detail: None,
            chapters: Vec::new(),
            chapters_loading: false,
            extensions: Vec::new(),
            ext_loading: false,
            ext_query: String::new(),
            ext_only_installed: false,
            viewer: None,
            pending_open: None,
            next_viewer_request: 1,
            last_progress_sig: None,
            progress_dirty: false,
            page_scrubber: Default::default(),
            chapter_rail: Default::default(),
            downloads: Vec::new(),
            next_dl_id: 1,
        };

        app.theme = app.store.themes.active_theme();
        app.theme_edit = app.theme;
        app.theme_edit_name = app.store.themes.active.clone();
        if app.theme_edit_name.is_empty() {
            app.theme_edit_name = theme::DEFAULT_THEME_NAME.to_string();
        }

        if app.engine == EngineKind::Native {
            let list = app.native_sources();
            let pick = list
                .iter()
                .find(|s| s.status == "verified" && !s.nsfw)
                .or_else(|| list.iter().find(|s| s.status == "verified"))
                .or_else(|| list.first())
                .map(|s| s.id);
            if let Some(id) = pick {
                app.native_sel = Some(id);
                app.browse(1);
            }
            // The native engine needs no backend and no catalogue.
        } else {
            app.probe_server();
            app.sync_catalogue(false);
        }
        app
    }

    /// Make the backend usable with zero manual steps: Java -> server jar ->
    /// start. Each stage reports progress and chains into the next.
    pub fn ensure_server(&mut self) {
        if self.provisioning.is_some() || self.server.is_running() {
            return;
        }
        if matches!(self.server.status, ServerStatus::Starting) {
            return;
        }

        let (java, _report) = Server::detect_java_detailed(&self.store.cfg.java_path);
        if java.is_none() {
            self.provisioning = Some(Provision::Jre);
            self.server_pct = Some(0);
            let http = self.api.http.clone();
            let tx = self.tx.clone();
            self.go(async move {
                let tx_p = tx.clone();
                let res = server::download_jre(&http, move |pct| {
                    let _ = tx_p.send(Msg::JreProgress(pct));
                })
                .await;
                let _ = tx.send(Msg::JreReady(res));
            });
            return;
        }
        self.server.java = java;

        if !Server::jar_present() {
            self.provisioning = Some(Provision::Jar);
            self.download_server();
            return;
        }
        self.start_server();
    }

    /// Fetch the Keiyoushi `index.json` when it changed, then nudge the backend
    /// so newly published extensions appear in the catalogue.
    pub fn sync_catalogue(&mut self, force: bool) {
        if matches!(self.catalogue_state, CatalogueState::Syncing) {
            return;
        }
        let recently = store::now_secs() - self.store.store_state.checked_at < 60 * 30;
        if !force && recently && !self.catalogue.is_empty() {
            self.catalogue_state = CatalogueState::Ready;
            return;
        }

        self.catalogue_state = CatalogueState::Syncing;
        self.catalogue_pct = None;
        let http = self.api.http.clone();
        let tx = self.tx.clone();
        let known = self.store.store_state.fingerprint.clone();
        let had_cache = !self.catalogue.is_empty();

        self.go(async move {
            let fp = catalogue::fingerprint(&http).await.unwrap_or_default();
            if !fp.is_empty() && fp == known {
                let _ = tx.send(Msg::Catalogue(Ok(None)));
                return;
            }
            let tx_p = std::sync::Mutex::new(tx.clone());
            let res = catalogue::download(&http, move |pct| {
                if catalogue::progress_allowed(pct) {
                    if let Ok(guard) = tx_p.lock() {
                        let _ = guard.send(Msg::CatalogueProgress(pct));
                    }
                }
            })
            .await;
            match res {
                Ok((list, fp)) => {
                    let payload = if had_cache && !known.is_empty() && fp == known {
                        None
                    } else {
                        Some((list, fp))
                    };
                    let _ = tx.send(Msg::Catalogue(Ok(payload)));
                }
                Err(e) => {
                    let _ = tx.send(Msg::Catalogue(Err(e)));
                }
            }
        });
    }

    // ---------------------------------------------------------------- themes

    pub fn apply_theme(&mut self, name: &str) {
        if let Some(t) = self.store.themes.theme_named(name) {
            self.theme = t;
            self.theme_edit = t;
            self.theme_edit_name = name.to_string();
            self.store.themes.active = name.to_string();
            self.store.save_themes();
            self.toast(format!("theme “{name}” applied"));
        }
    }

    /// Live preview while editing colours.
    pub fn preview_theme(&mut self, edited: Theme) {
        self.theme_edit = edited;
        self.theme = edited;
    }

    pub fn save_current_theme(&mut self) {
        let name = self.theme_edit_name.trim().to_string();
        if name.is_empty() {
            self.error("give the theme a name first");
            return;
        }
        if name.eq_ignore_ascii_case(theme::DEFAULT_THEME_NAME) {
            self.error("that name is reserved for the built-in theme");
            return;
        }
        self.store
            .themes
            .upsert(ThemeDef::from_theme(&name, &self.theme_edit));
        self.store.themes.active = name.clone();
        self.store.save_themes();
        self.theme = self.theme_edit;
        self.toast(format!("theme “{name}” saved"));
    }

    pub fn delete_theme(&mut self, name: &str) {
        if name == theme::DEFAULT_THEME_NAME {
            self.error("the built-in theme cannot be deleted");
            return;
        }
        self.store.themes.delete(name);
        self.store.save_themes();
        if self.store.themes.active == theme::DEFAULT_THEME_NAME {
            self.theme = Theme::builtin();
            self.theme_edit = self.theme;
            self.theme_edit_name = theme::DEFAULT_THEME_NAME.to_string();
        }
        self.toast(format!("theme “{name}” deleted"));
    }

    pub fn reset_theme_edit(&mut self) {
        self.theme_edit = self.store.themes.active_theme();
        self.theme = self.theme_edit;
    }

    /// Install one extension straight from the index (APK upload), falling back
    /// to the backend's own store when the upload is refused.
    pub fn install_catalogue_extension(&mut self, pkg: String) {
        if self.ext_busy.is_some() {
            return;
        }
        let Some(ext) = self
            .catalogue
            .iter()
            .find(|e| e.package_name == pkg)
            .cloned()
        else {
            self.error("extension is not in the catalogue");
            return;
        };
        self.ext_busy = Some(pkg.clone());
        self.toast(format!("installing {}…", ext.name));

        let api = self.api.clone();
        let tx = self.tx.clone();
        self.go(async move {
            let mut res = Err("no APK URL in the index".to_string());
            if !ext.resources.apk_url.is_empty() {
                match api.fetch_bytes(&ext.resources.apk_url).await {
                    Ok(apk) if !apk.is_empty() => {
                        let file = format!("{}.apk", ext.short_pkg());
                        res = api.install_external_extension(&file, apk).await;
                    }
                    Ok(_) => res = Err("downloaded APK was empty".to_string()),
                    Err(e) => res = Err(e),
                }
            }
            if res.is_err() {
                let _ = api.add_store(catalogue::STORE_URL).await;
                let _ = api.fetch_extensions().await;
                res = api.install_extension(&ext.package_name).await;
            }
            let installed = api
                .extensions()
                .await
                .map(|list| {
                    list.iter()
                        .any(|e| e.pkg_name == ext.package_name && e.is_installed)
                })
                .unwrap_or(false);
            let source_count = api.sources().await.map(|s| s.len()).unwrap_or(0);
            let source_names = ext.sources.iter().map(|s| s.name.clone()).collect();
            let _ = tx.send(Msg::ExtInstalled {
                pkg: ext.package_name,
                res,
                installed,
                source_count,
                source_names,
            });
        });
    }

    fn go<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let ctx = self.ctx.clone();
        rt().spawn(async move {
            fut.await;
            ctx.request_repaint();
        });
    }

    /// Append one line to `kalak.log` so failures can be diagnosed after the
    /// toast has faded.
    fn log_line(&self, kind: &str, text: &str) {
        use std::io::Write;
        let path = store::root().join("kalak.log");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "[{}] {kind}: {text}", store::now_secs());
        }
    }

    pub fn toast(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.log_line("info", &text);
        self.toasts.push(Toast {
            text,
            born: self.ctx.input(|i| i.time),
            error: false,
        });
    }

    pub fn error(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.log_line("error", &text);
        self.toasts.push(Toast {
            text,
            born: self.ctx.input(|i| i.time),
            error: true,
        });
    }

    // ---------------------------------------------------------------- server

    /// One-shot check of the configured URL (manual "Probe" button).
    pub fn probe_server(&mut self) {
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.go(async move {
            let alive = api.health().await;
            let _ = tx.send(Msg::ServerProbe(alive));
        });
    }

    /// Wait for a freshly spawned server to answer. A cold Suwayomi start takes
    /// 10-40 s (JVM + database + extension index), so this retries for ~2 min
    /// instead of probing once and assuming failure.
    pub fn poll_server(&mut self) {
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.go(async move {
            for attempt in 0..45u32 {
                if api.health().await {
                    let _ = tx.send(Msg::ServerProbe(true));
                    return;
                }
                // Fail fast instead of waiting out the whole budget: a crash at
                // startup shows up in the log within a couple of seconds.
                if attempt % 2 == 1
                    && Server::log_mentions(&[
                        "ExceptionInInitializerError",
                        "MigrationsRunFailure",
                        "Failed to setup Database",
                        "LocalSourceSetupFailure",
                    ])
                {
                    let _ = tx.send(Msg::ServerPollFailed);
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            }
            let _ = tx.send(Msg::ServerPollFailed);
        });
    }

    pub fn start_server(&mut self) {
        if self.server.is_running() {
            return;
        }
        self.provisioning = None;
        match self.server.spawn() {
            Ok(()) => {
                self.server.status = ServerStatus::Starting;
                self.poll_server();
                self.toast("starting Suwayomi server…");
            }
            Err(e) => {
                self.server.status = ServerStatus::Error(e.clone());
                self.error(e);
            }
        }
    }

    pub fn download_server(&mut self) {
        let http = self.api.http.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.server_pct = Some(0);
        self.server.status = ServerStatus::Downloading(0);
        self.go(async move {
            let tx_p = std::sync::Mutex::new(tx.clone());
            let ctx_p = ctx.clone();
            let res = server::download_jar(&http, move |pct| {
                if let Ok(guard) = tx_p.lock() {
                    let _ = guard.send(Msg::ServerProgress(pct));
                }
                ctx_p.request_repaint();
            })
            .await;
            let _ = tx.send(Msg::ServerDownloaded(res));
        });
    }

    // ------------------------------------------------------------ extensions

    pub fn load_extensions(&mut self) {
        if self.ext_loading {
            return;
        }
        self.ext_loading = true;
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.go(async move {
            let res = api.extensions().await;
            let _ = tx.send(Msg::Extensions(res));
        });
    }

    pub fn uninstall_extension(&mut self, pkg: String) {
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.go(async move {
            let res = api.uninstall_extension(&pkg).await;
            let _ = tx.send(Msg::ExtAction("extension removed".to_string(), res));
            if let Ok(list) = api.extensions().await {
                let _ = tx.send(Msg::Extensions(Ok(list)));
            }
        });
    }

    // ---------------------------------------------------------------- browse

    /// Built-in sources available to Browse: active, allowed by the NSFW
    /// setting, and turned on in the Sources tab.
    pub fn native_sources(&self) -> Vec<&'static NativeSource> {
        native::sources_for(self.store.cfg.nsfw_sources)
            .into_iter()
            .filter(|s| self.source_enabled(s.name))
            .collect()
    }

    /// Whether one built-in source is turned on.
    pub fn source_enabled(&self, name: &str) -> bool {
        native::source_enabled_by_config(name, &self.store.cfg.disabled_sources)
    }

    /// Every active source matching the NSFW and group filters, including
    /// sources turned off. The Sources tab uses this so an off source can
    /// always be turned back on.
    pub fn managed_native_sources(&self) -> Vec<&'static NativeSource> {
        let mut list = native::sources_for(self.store.cfg.nsfw_sources);
        if let Some(group) = self.active_source_group() {
            list.retain(|s| group.sources.iter().any(|n| n == s.name));
        }
        list
    }

    pub fn native_current(&self) -> Option<&'static NativeSource> {
        let src = self.native_sel.and_then(native::source)?;
        self.source_enabled(src.name).then_some(src)
    }

    pub fn select_native(&mut self, id: usize) {
        let selectable = native::source(id)
            .map(|s| self.source_enabled(s.name))
            .unwrap_or(false);
        if !selectable || self.native_sel == Some(id) {
            return;
        }
        if self.browse_kind == BrowseKind::Latest
            && !native::source(id)
                .map(|s| s.supports_latest())
                .unwrap_or(false)
        {
            self.browse_kind = BrowseKind::Popular;
        }
        self.native_sel = Some(id);
        self.genre_filter = None;
        self.results.clear();
        self.results_epoch += 1;
        self.browse(1);
    }

    /// Turn a built-in source on or off and persist the choice. When hiding
    /// the active source, switch to the first visible source (or clear the
    /// selection and invalidate any in-flight Browse request if none remain).
    pub fn set_source_enabled(&mut self, name: &str, enabled: bool) {
        if !self.store.set_source_enabled(name, enabled) {
            return;
        }
        self.toast(if enabled {
            format!("{name} turned on — shown in Browse")
        } else {
            format!("{name} turned off — hidden from Browse")
        });
        self.sync_native_selection();
    }

    /// Reveal or hide adult sources. Hidden is the default for new and
    /// upgrading installations; the choice is saved as soon as it changes.
    pub fn set_nsfw_sources(&mut self, show: bool) {
        if self.store.cfg.nsfw_sources == show {
            return;
        }
        self.store.cfg.nsfw_sources = show;
        self.store.save_config();
        self.toast(if show {
            "NSFW (18+) sources shown"
        } else {
            "NSFW (18+) sources hidden"
        });
        self.sync_native_selection();
    }

    /// Keep the native selection valid after source visibility changes.
    pub fn sync_native_selection(&mut self) {
        let visible = self.visible_native_sources();
        let valid = self
            .native_sel
            .map(|id| visible.iter().any(|s| s.id == id))
            .unwrap_or(false);
        if valid {
            return;
        }
        self.genre_filter = None;
        self.results.clear();
        self.results_has_next = false;
        self.results_loading = false;
        self.native_busy = false;
        self.results_epoch += 1;
        self.browse_seq += 1;
        match visible.first().map(|s| s.id) {
            Some(id) => {
                if self.browse_kind == BrowseKind::Latest
                    && !native::source(id)
                        .map(|s| s.supports_latest())
                        .unwrap_or(false)
                {
                    self.browse_kind = BrowseKind::Popular;
                }
                self.native_sel = Some(id);
                self.browse(1);
            }
            None => self.native_sel = None,
        }
    }

    /// Browse a built-in source.
    pub fn browse_native(&mut self, page: i64) {
        let Some(src) = self.native_current() else {
            return;
        };
        if self.browse_kind == BrowseKind::Search && self.browse_query.trim().is_empty() {
            self.results.clear();
            self.results_has_next = false;
            return;
        }
        self.browse_seq += 1;
        let seq = self.browse_seq;
        self.results_loading = true;
        self.native_busy = true;
        self.results_page = page;
        if page <= 1 {
            self.results.clear();
            self.results_epoch += 1;
        }
        let http = self.native_http.clone();
        let tx = self.tx.clone();
        let mode = match self.browse_kind {
            BrowseKind::Popular => NativeMode::Popular,
            BrowseKind::Latest => NativeMode::Latest,
            BrowseKind::Search => NativeMode::Search,
        };
        let query = self.browse_query.clone();
        self.go(async move {
            let res = native::listing_page(&http, src, mode, page.max(1) as u32, &query).await;
            let _ = tx.send(Msg::Browse { seq, res });
        });
    }

    pub fn load_sources(&mut self) {
        if self.sources_loading {
            return;
        }
        self.sources_loading = true;
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.go(async move {
            let res = api.sources().await;
            let _ = tx.send(Msg::Sources(res));
        });
    }

    pub fn select_source(&mut self, id: i64) {
        if self.selected_source == Some(id) {
            return;
        }
        self.selected_source = Some(id);
        self.genre_filter = None;
        self.browse(1);
    }

    /// Switch to a source whose name matches one of `names`.
    pub fn open_source_named(&mut self, names: &[String]) -> bool {
        let hit = self
            .sources
            .iter()
            .find(|s| names.iter().any(|n| n.eq_ignore_ascii_case(&s.name)))
            .map(|s| s.id);
        match hit {
            Some(id) => {
                self.tab = Tab::Browse;
                self.detail = None;
                self.select_source(id);
                true
            }
            None => false,
        }
    }

    /// Reset paging and load the first page for the current source/mode.
    pub fn browse(&mut self, page: i64) {
        if self.engine == EngineKind::Native {
            self.browse_native(page);
            return;
        }
        let Some(source) = self.selected_source else {
            return;
        };
        if self.browse_kind == BrowseKind::Search && self.browse_query.trim().is_empty() {
            self.results.clear();
            self.results_has_next = false;
            return;
        }
        self.browse_seq += 1;
        let seq = self.browse_seq;
        self.results_loading = true;
        self.results_page = page;
        if page <= 1 {
            self.results.clear();
            self.results_epoch += 1;
        }
        let api = self.api.clone();
        let tx = self.tx.clone();
        let kind = self.browse_kind;
        let query = self.browse_query.clone();
        self.go(async move {
            let res = api.browse(source, &kind, page, &query).await;
            let _ = tx.send(Msg::Browse { seq, res });
        });
    }

    pub fn browse_tags(&mut self) -> (Vec<String>, Vec<usize>) {
        let key = (
            self.results_epoch,
            self.results.len(),
            self.genre_filter.clone(),
        );
        if key != self.cache_key {
            let mut tags: Vec<String> = Vec::new();
            let mut seen_tags: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut indices = Vec::with_capacity(self.results.len());
            for (i, m) in self.results.iter().enumerate() {
                for g in &m.genre {
                    let normalized = crate::tags::normalize_key(g);
                    if !normalized.is_empty()
                        && g.chars().count() <= 40
                        && seen_tags.insert(normalized)
                    {
                        tags.push(g.clone());
                    }
                }
                if self
                    .genre_filter
                    .as_ref()
                    .map(|g| {
                        m.genre
                            .iter()
                            .any(|x| crate::tags::same_tag(x, g))
                    })
                    .unwrap_or(true)
                {
                    indices.push(i);
                }
            }
            tags.sort_by_key(|t| crate::tags::display_tag(t).to_lowercase());
            self.tags_cache = tags;
            self.indices_cache = indices;
            self.cache_key = key;
        }
        (self.tags_cache.clone(), self.indices_cache.clone())
    }

    /// Middle-click on the manga page toggles the page scrubber: first click
    /// opens it, a second click while it is visible/fading closes it at once.
    /// Opening dismisses the chapter rail so both never compete for the pointer.
    pub fn toggle_page_scrubber(&mut self, now: f64) {
        if self
            .viewer
            .as_ref()
            .map(|v| !v.loading && v.error.is_none() && !v.pages.is_empty())
            .unwrap_or(false)
        {
            if self.page_scrubber.is_open() {
                self.page_scrubber.close();
            } else {
                self.page_scrubber.show(now);
                self.chapter_rail.hide();
            }
        }
    }

    /// Re-open a saved manga from anywhere (Downloads, Offline card…).
    pub fn open_entry_detail(&mut self, key: &str) {
        let Some(entry) = self.store.library.get(key).cloned() else {
            return;
        };
        if entry.imported {
            self.tab = Tab::Library;
            self.detail = None;
            self.open_offline(entry.key.clone());
            return;
        }
        let manga = Manga {
            id: entry.manga_id,
            source_id: entry.source_id,
            title: entry.title.clone(),
            thumbnail_url: entry.thumb_url.clone(),
            author: (!entry.author.is_empty()).then_some(entry.author.clone()),
            artist: None,
            description: (!entry.description.is_empty()).then_some(entry.description.clone()),
            genre: entry.genres.clone(),
            status: String::new(),
            in_library: entry.favorite,
            url: entry.url.clone(),
        };
        self.tab = Tab::Browse;
        self.offline_open = None;
        self.open_detail(manga);
    }

    pub fn load_more(&mut self) {
        if self.results_loading || !self.results_has_next {
            return;
        }
        self.browse(self.results_page + 1);
    }

    pub fn open_detail(&mut self, manga: Manga) {
        self.detail = Some(manga);
        self.refresh_detail();
    }

    /// Re-fetch metadata + chapters for the open browse detail. Used by the
    /// Back-to-Browse path and by the detail's Refresh button, so a detail never
    /// stays on an empty chapter list.
    pub fn refresh_detail(&mut self) {
        let Some(manga) = self.detail.clone() else {
            return;
        };
        self.chapters.clear();
        self.chapters_loading = true;
        let key = manga.key();
        let native_url = manga.url.clone();
        let source_id = manga.source_id;
        if self.engine == EngineKind::Native {
            let http = self.native_http.clone();
            let tx = self.tx.clone();
            self.go(async move {
                let Some(src) = native::source(source_id as usize) else {
                    let _ = tx.send(Msg::Chapters {
                        key,
                        offline: false,
                        res: Err("unknown source".to_string()),
                    });
                    return;
                };
                if let Ok(full) = native::details(&http, src, &native_url).await {
                    let _ = tx.send(Msg::Details(full));
                }
                let res = native::chapters(&http, src, &native_url).await;
                let _ = tx.send(Msg::Chapters {
                    key,
                    offline: false,
                    res,
                });
            });
            return;
        }
        self.load_chapters(manga.id, key);
    }

    fn load_chapters(&mut self, manga_id: i64, key: String) {
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.go(async move {
            let res = api.chapters(manga_id).await;
            let _ = tx.send(Msg::Chapters {
                key,
                offline: false,
                res,
            });
        });
    }

    pub fn current_source_name(&self) -> String {
        if self.engine == EngineKind::Native {
            return self
                .native_current()
                .map(|s| s.name.to_string())
                .unwrap_or_default();
        }
        self.selected_source
            .and_then(|id| self.sources.iter().find(|s| s.id == id))
            .map(|s| s.name.clone())
            .unwrap_or_default()
    }

    // -------------------------------------------------------------- favourite

    pub fn favorite_key(&self, key: &str) -> bool {
        self.store
            .library
            .get(key)
            .map(|e| e.favorite)
            .unwrap_or(false)
    }

    fn source_name_of(&self, manga: &Manga) -> String {
        if let Some(entry) = self.store.library.get(&manga.key()) {
            if !entry.source_name.is_empty() {
                return entry.source_name.clone();
            }
        }
        if let Some(src) = native::source(manga.source_id as usize) {
            return src.name.to_string();
        }
        self.sources
            .iter()
            .find(|s| s.id == manga.source_id)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| self.current_source_name())
    }

    pub fn toggle_favorite(&mut self, manga: &Manga) {
        let source_name = self.source_name_of(manga);
        let key = self.store.upsert(manga, &source_name);
        let now = {
            let Some(entry) = self.store.library.get_mut(&key) else {
                return;
            };
            entry.favorite = !entry.favorite;
            entry.favorite
        };
        let chapters_match = self.detail.as_ref().map(|d| d.key() == key).unwrap_or(false);
        if now && chapters_match {
            // Keep the chapter list so the offline tab is complete even if the
            // detail page is closed straight away.
            let chapters = self.chapters.clone();
            if !chapters.is_empty() {
                self.store.record_remote(&key, &chapters);
            }
        }
        self.store.save_library();
        if now {
            self.ensure_cover_cached(&manga.thumbnail_url);
        }
        self.toast(if now {
            "added to library"
        } else {
            "removed from library"
        });
    }

    /// Fetch a library cover to the on-disk thumbnail cache when it is missing,
    /// so Offline can always draw it later with no network connection.
    fn ensure_cover_cached(&self, url: &str) {
        if url.is_empty() || !(url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        let disk = thumb_disk_path(url);
        if disk.metadata().map(|m| m.len() > 0).unwrap_or(false) {
            return;
        }
        let native = self.engine == EngineKind::Native;
        let http = self.native_http.clone();
        let api = self.api.clone();
        let url = url.to_string();
        let referer = referer_for(&url)
            .map(str::to_string)
            .or_else(|| url_origin(&url));
        self.go(async move {
            let bytes = if native {
                http.get_bytes(&url, referer.as_deref()).await
            } else {
                api.fetch_thumbnail(0, &url).await
            };
            if let Ok(b) = bytes {
                if !b.is_empty() && image::guess_format(&b).is_ok() {
                    let _ = std::fs::create_dir_all(store::thumbs_dir());
                    let _ = std::fs::write(disk, &b);
                }
            }
        });
    }

    /// Make a manga a favourite before its first download, so it is immediately
    /// visible in Offline with its chapter snapshot and cover.
    fn ensure_favorite(&mut self, manga: &Manga) {
        let key = manga.key();
        let already = self
            .store
            .library
            .get(&key)
            .map(|e| e.favorite && !e.remote.is_empty())
            .unwrap_or(false);
        if already {
            return;
        }
        let source_name = self.source_name_of(manga);
        let key = self.store.upsert(manga, &source_name);
        if let Some(entry) = self.store.library.get_mut(&key) {
            entry.favorite = true;
        }
        self.ensure_cover_cached(&manga.thumbnail_url);
        let chapters_match = self.detail.as_ref().map(|d| d.key() == key).unwrap_or(false);
        let chapters = self.chapters.clone();
        if chapters_match && !chapters.is_empty() {
            self.store.record_remote(&key, &chapters);
        } else {
            self.store.save_library();
        }
    }

    /// Context-menu action: gray out every chapter that comes before the
    /// selected one in reading order. The selected chapter stays unread.
    /// `entries` pairs each chapter id with its chapter number.
    pub fn mark_previous_read(
        &mut self,
        manga_key: &str,
        target_id: i64,
        entries: &[(i64, f32)],
    ) -> usize {
        let Some(previous) = previous_chapter_ids(entries, target_id) else {
            return 0;
        };
        if previous.is_empty() {
            self.toast("no earlier chapters to mark");
            return 0;
        }
        let keys: Vec<String> = previous
            .iter()
            .map(|id| store::chapter_progress_key(manga_key, &id.to_string()))
            .collect();
        let count = keys.len();
        self.store.mark_chapters_read(&keys);
        self.toast(format!("marked {count} previous chapters as read"));
        count
    }

    /// Clear only the manual gray-out marks for one manga. Saved reading
    /// positions (and chapters actually opened) stay untouched.
    pub fn reset_read_marks(&mut self, manga_key: &str) -> usize {
        let removed = self.store.clear_manual_read_marks(manga_key);
        if removed > 0 {
            self.toast(format!("reset {removed} grayed chapters"));
        }
        removed
    }

    // --------------------------------------------------------------- reading

    /// Online read: fetch page URLs, then build the viewer.
    pub fn read_chapter(&mut self, manga: &Manga, chapter: &Chapter) {
        let mut chapters: Vec<ChapterRef> = self
            .chapters
            .iter()
            .map(chapter_ref_from_chapter)
            .collect();
        if !chapters.iter().any(|c| c.id == chapter.id) {
            chapters.push(chapter_ref_from_chapter(chapter));
        }
        // Sources return chapters newest-first or oldest-first (and downloads
        // are stored newest-first). Navigation must always move to the next
        // chapter number regardless of the source's list order.
        sort_chapter_refs(&mut chapters);
        let pos = chapters
            .iter()
            .position(|c| c.id == chapter.id)
            .unwrap_or(0);
        self.start_reading(manga.clone(), chapter.clone(), chapters, pos);
    }

    /// The shared entry point for every online read (browse, Offline's "Read",
    /// and History's Continue).
    fn start_reading(
        &mut self,
        manga: Manga,
        chapter: Chapter,
        chapters: Vec<ChapterRef>,
        pos: usize,
    ) {
        // Persist the outgoing chapter before its viewer disappears.
        self.save_reading_progress_now();
        self.last_progress_sig = None;
        self.progress_dirty = false;
        self.begin_online_chapter(manga, chapter, chapters, pos, None);
    }

    /// Copy the pixel scale/zoom state from the still-visible previous viewer
    /// so pages and chapters never jump in size while turning.
    fn inherit_view_scale(viewer: &mut Viewer, prev: Option<&Viewer>) {
        viewer.zoom = prev
            .map(|v| v.zoom)
            .unwrap_or(viewer.zoom)
            .clamp(0.05, 10.0);
        if let Some(prev) = prev {
            if prev.fit_width == viewer.fit_width {
                viewer.base_scale = prev.base_scale;
                viewer.base_view = prev.base_view;
                viewer.base_fit = prev.base_fit;
            }
        }
    }

    /// Open an online chapter immediately in the viewer's loading state, then
    /// resolve its page list in the background. The old chapter stays saved and
    /// a unique request token makes stale responses harmless.
    fn begin_online_chapter(
        &mut self,
        manga: Manga,
        chapter: Chapter,
        chapters: Vec<ChapterRef>,
        pos: usize,
        fallback_page: Option<usize>,
    ) {
        let request_id = self.next_viewer_request;
        self.next_viewer_request = self.next_viewer_request.wrapping_add(1).max(1);

        let mut viewer = Viewer::new(manga.clone(), chapters.clone(), pos);
        viewer.loading = true;
        viewer.error = None;
        viewer.zoom = self.store.cfg.reader_zoom.clamp(0.05, 10.0);
        viewer.fit_width = self.store.cfg.reader_fit_width;
        Self::inherit_view_scale(&mut viewer, self.viewer.as_ref());

        self.goto_page.clear();
        self.page_scrubber = Default::default();
        self.chapter_rail = Default::default();
        self.last_progress_sig = None;
        self.progress_dirty = false;

        if self.engine != EngineKind::Native {
            self.pending_open = Some(PendingOpen {
                manga,
                chapters,
                pos,
                request_id,
                fallback_page,
            });
            self.viewer = Some(viewer);
            self.pending_referer = None;
            self.fetch_pages(chapter.id, request_id);
            return;
        }

        let Some(src) = native::source(manga.source_id as usize) else {
            viewer.loading = false;
            viewer.error = Some("Unknown source for this manga.".to_string());
            self.viewer = Some(viewer);
            self.pending_open = None;
            self.pending_referer = None;
            return;
        };
        if chapter.url.trim().is_empty() {
            viewer.loading = false;
            viewer.error = Some("This chapter has no page URL. Refresh the chapter list and try again.".to_string());
            self.viewer = Some(viewer);
            self.pending_open = None;
            self.pending_referer = None;
            return;
        }

        let http = self.native_http.clone();
        let tx = self.tx.clone();
        let referer = site_referer(src);
        let url = chapter.url.clone();
        let source_id = manga.source_id;
        let chapter_id = chapter.id;
        self.pending_referer = Some(referer);
        self.pending_open = Some(PendingOpen {
            manga,
            chapters,
            pos,
            request_id,
            fallback_page,
        });
        self.viewer = Some(viewer);
        self.go(async move {
            let res = match native::source(source_id as usize) {
                Some(src) => native::pages(&http, src, &url).await,
                None => Err("unknown source".to_string()),
            };
            let _ = tx.send(Msg::Pages {
                request_id,
                chapter_id,
                res,
            });
        });
    }

    /// Read a remote chapter from the Offline tab without downloading it first.
    pub fn read_remote_from_entry(&mut self, entry: &LibraryEntry, remote: &store::RemoteChapter) {
        if entry.imported || entry.source_id < 0 {
            self.error("this entry has no online source");
            return;
        }
        if remote.url.is_empty() {
            self.error("this chapter has no saved URL — refresh chapters first");
            return;
        }
        if self.engine == EngineKind::Native && native::source(entry.source_id as usize).is_none() {
            self.error("unknown source for this manga");
            return;
        }
        let manga = manga_from_entry(entry);
        let mut chapter = chapter_from_remote(remote);
        let mut chapters = chapter_refs_from_remote(&entry.remote);
        if !chapters.iter().any(|c| {
            c.id == chapter.id
                || (!c.name.is_empty() && c.name.eq_ignore_ascii_case(&chapter.name))
        }) {
            chapters.push(chapter_ref_from_remote(remote));
        }
        sort_chapter_refs(&mut chapters);
        let pos = chapters
            .iter()
            .position(|c| {
                c.id == chapter.id
                    || (!c.name.is_empty() && c.name.eq_ignore_ascii_case(&chapter.name))
            })
            .unwrap_or(0);
        if let Some(r) = chapters.get(pos) {
            chapter.id = r.id;
            chapter.name = r.name.clone();
            chapter.chapter_number = r.number;
            if !r.url.is_empty() {
                chapter.url = r.url.clone();
            }
        }
        self.start_reading(manga, chapter, chapters, pos);
    }

    /// Continue from the History tab.
    pub fn open_history(&mut self, h: &store::HistoryEntry) {
        if h.local {
            if let Some(entry) = self.store.library.get(&h.key).cloned() {
                if let Some(ch) = entry
                    .chapters
                    .iter()
                    .find(|c| {
                        c.id == h.chapter_id
                            || (!c.name.is_empty()
                                && c.name.eq_ignore_ascii_case(&h.chapter_name))
                    })
                    .cloned()
                {
                    self.read_local_chapter(&entry, &ch);
                    return;
                }
            }
        }
        if h.chapter_url.is_empty() || h.source_id < 0 {
            self.open_history_manga(h);
            return;
        }
        let manga = manga_from_history(h);
        let mut chapter = Chapter {
            id: h.chapter_id,
            name: h.chapter_name.clone(),
            chapter_number: h.chapter_number,
            page_count: 0,
            scanlator: None,
            source_order: 0,
            is_read: false,
            url: h.chapter_url.clone(),
        };
        let remote = self
            .store
            .library
            .get(&h.key)
            .map(|e| e.remote.clone())
            .unwrap_or_default();
        let mut chapters = chapter_refs_from_remote(&remote);
        if !chapters.iter().any(|c| {
            c.id == chapter.id
                || (!c.name.is_empty() && c.name.eq_ignore_ascii_case(&chapter.name))
        }) {
            chapters.push(chapter_ref_from_chapter(&chapter));
        }
        sort_chapter_refs(&mut chapters);
        let pos = chapters
            .iter()
            .position(|c| {
                c.id == chapter.id
                    || (!c.name.is_empty() && c.name.eq_ignore_ascii_case(&chapter.name))
            })
            .unwrap_or(0);
        // The saved chapter snapshot may be newer than History (the site can
        // re-key a chapter while keeping its name). Canonicalise the id/url so
        // the async response matches and progress resumes under the same key.
        if let Some(r) = chapters.get(pos) {
            chapter.id = r.id;
            chapter.name = r.name.clone();
            chapter.chapter_number = r.number;
            if !r.url.is_empty() {
                chapter.url = r.url.clone();
            }
        }
        self.start_reading(manga, chapter, chapters, pos);
    }

    pub fn open_history_manga(&mut self, h: &store::HistoryEntry) {
        if self.store.library.contains_key(&h.key) {
            self.open_entry_detail(&h.key);
        } else if !h.url.is_empty() {
            self.tab = Tab::Browse;
            self.open_detail(manga_from_history(h));
        } else {
            self.toast("this history entry has no online source");
        }
    }

    pub fn history_items(&self) -> Vec<store::HistoryEntry> {
        self.store.history.clone()
    }

    pub fn clear_history(&mut self) {
        self.store.clear_history();
        self.toast("history cleared");
    }

    pub fn remove_history(&mut self, key: &str) {
        self.store.remove_history(key);
        self.toast("removed from history");
    }

    fn record_history_online(&mut self, manga: &Manga, chapter: &Chapter) {
        let source_name = self.source_name_of(manga);
        self.store.record_history(store::HistoryEntry {
            key: manga.key(),
            manga_id: manga.id,
            source_id: manga.source_id,
            source_name,
            title: manga.title.clone(),
            thumb_url: manga.thumbnail_url.clone(),
            url: manga.url.clone(),
            chapter_id: chapter.id,
            chapter_name: chapter.label().to_string(),
            chapter_number: chapter.chapter_number,
            chapter_url: chapter.url.clone(),
            local: false,
            read_at: store::now_secs(),
        });
    }

    fn record_history_local(&mut self, entry: &LibraryEntry, chapter: &LocalChapter) {
        self.store.record_history(store::HistoryEntry {
            key: entry.key.clone(),
            manga_id: entry.manga_id,
            source_id: entry.source_id,
            source_name: entry.source_name.clone(),
            title: entry.title.clone(),
            thumb_url: entry.thumb_url.clone(),
            url: entry.url.clone(),
            chapter_id: chapter.id,
            chapter_name: chapter.name.clone(),
            chapter_number: chapter.number,
            chapter_url: String::new(),
            local: true,
            read_at: store::now_secs(),
        });
    }

    fn fetch_pages(&mut self, chapter_id: i64, request_id: u64) {
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.go(async move {
            let res = api.chapter_pages(chapter_id).await;
            let _ = tx.send(Msg::Pages {
                request_id,
                chapter_id,
                res,
            });
        });
    }

    /// Offline read straight from disk (folder of images or a .cbz).
    pub fn read_local_chapter(&mut self, entry: &LibraryEntry, chapter: &LocalChapter) {
        self.read_local_chapter_inner(entry, chapter, None);
    }

    fn read_local_chapter_inner(
        &mut self,
        entry: &LibraryEntry,
        chapter: &LocalChapter,
        fallback_page: Option<usize>,
    ) {
        // Save where the reader was before replacing the viewer.
        self.save_reading_progress_now();
        let abs = chapter.abs_path();
        let pages = if chapter.is_cbz {
            match crate::cbz::CbzArchive::open(&abs) {
                Ok(arch) => (0..arch.page_count())
                    .map(|i| PageSrc::Cbz {
                        path: abs.clone(),
                        index: i,
                    })
                    .collect::<Vec<_>>(),
                Err(e) => {
                    self.error(format!("cannot open {}: {e}", abs.display()));
                    return;
                }
            }
        } else {
            let files = store::folder_pages(&abs);
            if files.is_empty() {
                self.error("downloaded folder is empty");
                return;
            }
            files.into_iter().map(PageSrc::File).collect()
        };

        let mut chapters: Vec<ChapterRef> = entry
            .chapters
            .iter()
            .map(|c| ChapterRef {
                id: c.id,
                name: c.name.clone(),
                url: String::new(),
                number: c.number,
            })
            .collect();
        sort_chapter_refs(&mut chapters);
        let pos = chapters
            .iter()
            .position(|c| {
                c.id == chapter.id
                    || (!c.name.is_empty() && c.name.eq_ignore_ascii_case(&chapter.name))
            })
            .unwrap_or(0);

        self.record_history_local(entry, chapter);

        let mut viewer = Viewer::new(manga_from_entry(entry), chapters, pos);
        viewer.pages = pages;
        viewer.local = true;
        viewer.loading = false;
        viewer.error = None;
        viewer.zoom = self.store.cfg.reader_zoom.clamp(0.05, 10.0);
        viewer.fit_width = self.store.cfg.reader_fit_width;
        // Keep the same pixels-per-pixel when advancing local chapters.
        Self::inherit_view_scale(&mut viewer, self.viewer.as_ref());

        // Resume exactly where this chapter was closed. If it has never been
        // opened, honour the caller's fallback (last page when stepping back).
        let total = viewer.pages.len();
        if let Some(ch) = viewer.chapters.get(viewer.pos) {
            let pkey = store::chapter_progress_key(&viewer.manga_key, &ch.id.to_string());
            if let Some(saved) = self.store.reading_progress(&pkey) {
                viewer.index = saved.resume_page(total);
            } else if let Some(p) = fallback_page {
                viewer.index = p.min(total.saturating_sub(1));
            }
        }
        viewer.index = viewer.index.min(total.saturating_sub(1));

        // Invalidate any in-flight online chapter request.
        self.pending_open = None;
        self.pending_referer = None;
        self.goto_page.clear();
        self.page_scrubber = Default::default();
        self.chapter_rail = Default::default();
        self.last_progress_sig = None;
        self.progress_dirty = false;
        self.viewer = Some(viewer);
    }

    fn advance_chapter(&mut self, forward: bool) {
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        let next = if forward {
            viewer.pos + 1
        } else {
            viewer.pos.wrapping_sub(1)
        };
        if next >= viewer.chapters.len() {
            self.toast("no more chapters");
            return;
        }
        // Going back from page 1 without saved progress lands on the previous
        // chapter's last page; going forward starts at its first unread page.
        let fallback = if forward {
            None
        } else {
            viewer.pages.len().checked_sub(1)
        };
        self.switch_chapter(next, fallback);
    }

    /// Jump straight to any chapter in the viewer's list (fast chapter rail).
    /// The outgoing chapter's page is saved first; the target resumes from its
    /// own saved position when it has one.
    pub fn jump_to_chapter(&mut self, index: usize) {
        let Some(v) = self.viewer.as_ref() else {
            return;
        };
        if index >= v.chapters.len() || index == v.pos {
            return;
        }
        self.switch_chapter(index, None);
    }

    fn switch_chapter(&mut self, index: usize, fallback_page: Option<usize>) {
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        if index >= viewer.chapters.len() || index == viewer.pos {
            return;
        }
        let local = viewer.local;
        let manga = viewer.manga.clone();
        let chapters = viewer.chapters.clone();
        let key = viewer.manga_key.clone();
        self.save_reading_progress_now();

        if local {
            let entry = self.store.library.get(&key).cloned();
            let next_ref = &chapters[index];
            let chapter = entry.as_ref().and_then(|e| {
                e.chapters
                    .iter()
                    .find(|c| {
                        c.id == next_ref.id
                            || (!c.name.is_empty()
                                && c.name.eq_ignore_ascii_case(&next_ref.name))
                    })
                    .cloned()
            });
            if let (Some(entry), Some(ch)) = (entry, chapter) {
                self.read_local_chapter_inner(&entry, &ch, fallback_page);
            } else {
                self.error("that downloaded chapter is missing");
            }
            return;
        }

        let next_ref = chapters[index].clone();
        let chapter = Chapter {
            id: next_ref.id,
            name: next_ref.name.clone(),
            chapter_number: next_ref.number,
            page_count: 0,
            scanlator: None,
            source_order: 0,
            is_read: false,
            url: next_ref.url.clone(),
        };
        self.begin_online_chapter(manga, chapter, chapters, index, fallback_page);
    }

    /// Retry a chapter whose page list failed to resolve (or whose local file
    /// could not be opened).
    pub fn retry_viewer_chapter(&mut self) {
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        if viewer.loading {
            return;
        }
        let local = viewer.local;
        let manga = viewer.manga.clone();
        let chapters = viewer.chapters.clone();
        let key = viewer.manga_key.clone();
        let pos = viewer.pos;
        self.save_reading_progress_now();
        if local {
            let entry = self.store.library.get(&key).cloned();
            let next_ref = &chapters[pos];
            let chapter = entry.as_ref().and_then(|e| {
                e.chapters
                    .iter()
                    .find(|c| {
                        c.id == next_ref.id
                            || (!c.name.is_empty()
                                && c.name.eq_ignore_ascii_case(&next_ref.name))
                    })
                    .cloned()
            });
            if let (Some(entry), Some(ch)) = (entry, chapter) {
                self.read_local_chapter_inner(&entry, &ch, None);
            } else {
                self.error("that downloaded chapter is missing");
            }
            return;
        }
        let next_ref = chapters[pos].clone();
        let chapter = Chapter {
            id: next_ref.id,
            name: next_ref.name.clone(),
            chapter_number: next_ref.number,
            page_count: 0,
            scanlator: None,
            source_order: 0,
            is_read: false,
            url: next_ref.url.clone(),
        };
        self.begin_online_chapter(manga, chapter, chapters, pos, None);
    }

    pub fn viewer_next_page(&mut self) {
        let (at_end, pos_end) = match self.viewer.as_ref() {
            Some(v) if !v.loading && v.error.is_none() && !v.pages.is_empty() => {
                (v.index + 1 >= v.pages.len(), v.pos + 1 >= v.chapters.len())
            }
            None => return,
            _ => return,
        };
        if at_end {
            if !pos_end {
                self.advance_chapter(true);
            } else {
                self.toast("end of the last chapter");
            }
        } else if let Some(v) = self.viewer.as_mut() {
            v.index += 1;
            v.offset = egui::Vec2::ZERO;
        }
    }

    pub fn viewer_prev_page(&mut self) {
        let at_start = match self.viewer.as_ref() {
            Some(v) if !v.loading && v.error.is_none() && !v.pages.is_empty() => v.index == 0,
            None => return,
            _ => return,
        };
        if at_start {
            self.advance_chapter(false);
        } else if let Some(v) = self.viewer.as_mut() {
            v.index -= 1;
            v.offset = egui::Vec2::ZERO;
        }
    }

    /// Change the visible page (used by the page scrubber, live while dragging).
    pub fn viewer_set_page(&mut self, page: usize) {
        if let Some(v) = self.viewer.as_mut() {
            if !v.pages.is_empty() && page < v.pages.len() {
                v.index = page;
                v.offset = egui::Vec2::ZERO;
            }
        }
    }

    /// Close the reader after saving the current page for this chapter.
    pub fn close_viewer(&mut self) {
        self.save_reading_progress_now();
        self.viewer = None;
        self.pending_open = None;
        self.pending_referer = None;
        self.goto_page.clear();
        self.page_scrubber = Default::default();
        self.chapter_rail = Default::default();
        self.last_progress_sig = None;
        self.progress_dirty = false;
    }

    fn viewer_progress_key(v: &Viewer) -> Option<String> {
        let ch = v.chapters.get(v.pos)?;
        Some(store::chapter_progress_key(
            &v.manga_key,
            &ch.id.to_string(),
        ))
    }

    fn viewer_has_valid_position(v: &Viewer) -> bool {
        !v.loading && v.error.is_none() && !v.pages.is_empty() && v.index < v.pages.len()
    }

    /// Write the visible chapter's current page immediately. Called on every
    /// chapter close/switch, app close and Drop, and when a page turn settles.
    pub fn save_reading_progress_now(&mut self) {
        let Some(v) = self.viewer.as_ref() else {
            return;
        };
        if !Self::viewer_has_valid_position(v) {
            return;
        }
        let Some(key) = Self::viewer_progress_key(v) else {
            return;
        };
        let page = v.index;
        let total = v.pages.len();
        self.store
            .save_reading_progress(key.clone(), page, total);
        self.last_progress_sig = Some((key, page, total));
        self.progress_dirty = false;
    }

    /// Detect page turns after drawing. While the pointer is held (for example
    /// scrubbing through pages) only mark dirty; flush on release so dragging
    /// never writes the state file at 60 fps.
    fn sync_reading_progress(&mut self, pointer_down: bool) {
        let Some(v) = self.viewer.as_ref() else {
            return;
        };
        if !Self::viewer_has_valid_position(v) {
            return;
        }
        let Some(key) = Self::viewer_progress_key(v) else {
            return;
        };
        let sig = (key, v.index, v.pages.len());
        if self.last_progress_sig.as_ref() != Some(&sig) {
            self.last_progress_sig = Some(sig);
            self.progress_dirty = true;
        }
        if self.progress_dirty && !pointer_down {
            self.save_reading_progress_now();
        }
    }

    // ------------------------------------------------------------- downloads

    pub fn download_chapter(&mut self, manga: &Manga, chapter: &Chapter) {
        // Downloading implies "keep this": it shows up in Offline immediately,
        // even if the chapter itself turns out to be present already.
        self.ensure_favorite(manga);
        let key = manga.key();
        let done = self.store.is_downloaded(&key, chapter.id)
            || self
                .store
                .library
                .get(&key)
                .map(|e| {
                    !chapter.name.is_empty()
                        && e.chapters.iter().any(|c| c.name == chapter.name)
                })
                .unwrap_or(false);
        if done {
            self.toast("chapter already downloaded");
            return;
        }
        // A chapter has at most one row in Downloads. Match by library key and
        // chapter id, never by title alone: two sources can have the same
        // title and identical chapter labels. Pressing Download again for a
        // paused or stopped row resumes that row instead of spawning a
        // duplicate worker.
        let same_chapter = |j: &DlJob| j.key == key && j.request.chapter_id == chapter.id;
        if let Some(pos) = self.downloads.iter().position(same_chapter) {
            let id = self.downloads[pos].id;
            let state = self.downloads[pos].state.clone();
            match state {
                DlState::Queued | DlState::Running | DlState::Pausing => {
                    self.toast("download already in progress");
                    return;
                }
                DlState::Paused => {
                    self.resume_download(id);
                    self.toast("download resumed");
                    return;
                }
                DlState::Failed(_) | DlState::Cancelled => {
                    self.resume_download(id);
                    self.toast("retrying download");
                    return;
                }
                DlState::Done => {
                    // The downloaded copy is gone (deleted from Offline or its
                    // files removed), so this old completed row must not block
                    // downloading the chapter again.
                    self.downloads.remove(pos);
                }
            }
        }
        let source_name = self.source_name_of(manga);

        let id = self.next_dl_id;
        self.next_dl_id += 1;
        let native_pages = self.engine == EngineKind::Native;
        let req = crate::download::DownloadRequest {
            manga_id: manga.id,
            pages: Vec::new(),
            referer: None,
            title: manga.title.clone(),
            source_name,
            chapter_id: chapter.id,
            chapter_name: chapter.label().to_string(),
            chapter_number: chapter.chapter_number,
            as_cbz: self.store.cfg.download_as_cbz,
        };
        self.downloads.push(DlJob {
            id,
            key: manga.key(),
            title: manga.title.clone(),
            chapter: chapter.label().to_string(),
            done: 0,
            total: 0,
            state: DlState::Queued,
            control: crate::download::DownloadControl::new(),
            request: req,
            source_id: manga.source_id,
            chapter_url: chapter.url.clone(),
            native_pages,
            generation: 0,
        });
        self.pump_downloads();
    }

    /// Start queued rows until the configured download concurrency is reached.
    /// Queueing used to spawn a task per chapter that sat waiting on a
    /// semaphore; keeping the queue in app state means paused/stopped queued
    /// rows never hold a worker, and slots open immediately when one ends.
    fn pump_downloads(&mut self) {
        let limit = self.store.cfg.max_downloads.max(1);
        let busy = self
            .downloads
            .iter()
            .filter(|j| matches!(j.state, DlState::Running | DlState::Pausing))
            .count();
        let free = limit.saturating_sub(busy);
        if free == 0 {
            return;
        }
        let start: Vec<u64> = self
            .downloads
            .iter()
            .filter(|j| j.state == DlState::Queued)
            .take(free)
            .map(|j| j.id)
            .collect();
        for id in start {
            self.start_download_attempt(id);
        }
    }

    fn start_download_attempt(&mut self, id: u64) {
        let Some(job) = self.downloads.iter_mut().find(|j| j.id == id) else {
            return;
        };
        if job.state != DlState::Queued {
            return;
        }
        job.generation = job.generation.wrapping_add(1).max(1);
        let generation = job.generation;
        job.control.reset();
        let control = job.control.clone();
        let mut req = job.request.clone();
        let native_pages = job.native_pages;
        let source_id = job.source_id;
        let chapter_url = job.chapter_url.clone();
        job.state = DlState::Running;

        let api = self.api.clone();
        let native = self.native_http.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        rt().spawn(async move {
            let on = {
                let tx = tx.clone();
                let ctx = ctx.clone();
                move |ev: crate::download::DlEvent| {
                    let msg = match ev {
                        crate::download::DlEvent::Progress { done, total } => {
                            Msg::DlProgress {
                                id,
                                generation,
                                done,
                                total,
                            }
                        }
                        crate::download::DlEvent::Done(ch) => Msg::DlDone {
                            id,
                            generation,
                            chapter: ch,
                        },
                        crate::download::DlEvent::Failed(err) => Msg::DlFailed {
                            id,
                            generation,
                            err,
                        },
                        crate::download::DlEvent::Paused => Msg::DlPaused { id, generation },
                        crate::download::DlEvent::Cancelled => {
                            Msg::DlCancelled { id, generation }
                        }
                    };
                    let _ = tx.send(msg);
                    ctx.request_repaint();
                }
            };
            // Native chapters resolve their page URLs through the scraper first.
            if native_pages {
                let resolved = tokio::select! {
                    result = async {
                        let Some(src) = native::source(source_id as usize) else {
                            return Err("unknown source".to_string());
                        };
                        native::pages(&native, src, &chapter_url)
                            .await
                            .map(|pages| (pages, site_referer(src)))
                    } => result,
                    reason = control.stopped() => {
                        on(match reason {
                            crate::download::StopReason::Paused => crate::download::DlEvent::Paused,
                            crate::download::StopReason::Cancelled => crate::download::DlEvent::Cancelled,
                        });
                        return;
                    }
                };
                match resolved {
                    Ok((pages, referer)) => {
                        req.pages = pages;
                        req.referer = Some(referer);
                    }
                    Err(e) => {
                        on(crate::download::DlEvent::Failed(format!("pages: {e}")));
                        return;
                    }
                }
            }
            crate::download::run(api, native, req, control, on).await;
        });
    }

    pub fn download_all(&mut self, manga: &Manga) {
        let chapters: Vec<Chapter> = self.chapters.clone();
        let mut queued = 0usize;
        for ch in chapters {
            if !self.store.is_downloaded(&manga.key(), ch.id) {
                self.download_chapter(manga, &ch);
                queued += 1;
            }
        }
        if queued == 0 {
            self.toast("everything is already downloaded");
        } else {
            self.toast(format!("queued {queued} chapters"));
        }
    }

    pub fn cancel_download(&mut self, id: u64) {
        let Some(job) = self.downloads.iter_mut().find(|j| j.id == id) else {
            return;
        };
        match job.state {
            DlState::Queued | DlState::Paused => job.state = DlState::Cancelled,
            DlState::Running | DlState::Pausing => job.control.cancel(),
            DlState::Done | DlState::Failed(_) | DlState::Cancelled => {}
        }
    }

    /// Stop one job for now. Queued jobs pause immediately; a running request
    /// acknowledges within a few frames and releases its concurrency slot.
    pub fn pause_download(&mut self, id: u64) {
        let Some(job) = self.downloads.iter_mut().find(|j| j.id == id) else {
            return;
        };
        match job.state {
            DlState::Queued => job.state = DlState::Paused,
            DlState::Running => {
                job.state = DlState::Pausing;
                job.control.pause();
            }
            _ => {}
        }
    }

    /// Resume a paused row, or retry a failed/stopped one, from its staged
    /// pages so completed pages are not fetched again.
    pub fn resume_download(&mut self, id: u64) {
        let Some(job) = self.downloads.iter_mut().find(|j| j.id == id) else {
            return;
        };
        if matches!(job.state, DlState::Paused | DlState::Failed(_) | DlState::Cancelled) {
            job.control.reset();
            job.state = DlState::Queued;
        }
        self.pump_downloads();
    }

    pub fn pause_all_downloads(&mut self) {
        for job in &mut self.downloads {
            match job.state {
                DlState::Queued => job.state = DlState::Paused,
                DlState::Running => {
                    job.state = DlState::Pausing;
                    job.control.pause();
                }
                _ => {}
            }
        }
    }

    pub fn resume_all_downloads(&mut self) {
        for job in &mut self.downloads {
            if job.state == DlState::Paused {
                job.control.reset();
                job.state = DlState::Queued;
            }
        }
        self.pump_downloads();
    }

    pub fn cancel_all_downloads(&mut self) {
        for job in &mut self.downloads {
            match job.state {
                DlState::Queued | DlState::Paused => job.state = DlState::Cancelled,
                DlState::Running | DlState::Pausing => job.control.cancel(),
                _ => {}
            }
        }
    }

    pub fn clear_finished_downloads(&mut self) {
        self.downloads.retain(|j| {
            !matches!(
                j.state,
                DlState::Done | DlState::Failed(_) | DlState::Cancelled
            )
        });
    }

    pub fn delete_download(&mut self, key: &str, chapter_id: i64) {
        let path = self
            .store
            .library
            .get(key)
            .and_then(|e| e.chapters.iter().find(|c| c.id == chapter_id))
            .map(|c| c.abs_path());
        if let Some(path) = path {
            // Never delete files that live outside kalak's own library folder:
            // folder imports point at the user's originals in place.
            let root = store::manga_dir_root();
            if path.starts_with(&root) && path != root {
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        self.store.remove_chapter(key, chapter_id);
        self.store.save_library();
        self.toast("deleted downloaded chapter");
    }

    // ------------------------------------------------------------- importing

    /// Open the native file picker on a helper thread (the dialog blocks).
    pub fn pick_cbz(&mut self) {
        if self.import_busy {
            return;
        }
        self.import_busy = true;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let imported = crate::filedlg::pick_cbz().map(|path| prepare_cbz_import(&path));
            let _ = tx.send(Msg::CbzImported(imported));
            ctx.request_repaint();
        });
    }

    /// Search a selected folder for CBZ archives and prepare them off-thread.
    pub fn pick_cbz_folder(&mut self) {
        if self.import_busy {
            return;
        }
        self.import_busy = true;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let result = crate::filedlg::pick_cbz_folder().map(|root| {
                let imported = store::scan_cbz_files(&root)
                    .map_err(|e| e.to_string())
                    .map(|paths| {
                        paths
                            .iter()
                            .map(|path| prepare_cbz_import(path))
                            .collect()
                    });
                (root, imported)
            });
            let _ = tx.send(Msg::CbzFolderScanned(result));
            ctx.request_repaint();
        });
    }

    /// Open the native folder picker, then scan once it is chosen. Both the
    /// dialog and the filesystem walk run on a helper thread so the UI never
    /// freezes while a large library is scanned.
    pub fn pick_folder(&mut self) {
        if self.import_busy {
            return;
        }
        self.import_busy = true;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let msg = match crate::filedlg::pick_folder() {
                None => Msg::FolderScanned(None),
                Some(root) => {
                    let (entries, total_pages) = prepare_folder_entries(&root);
                    Msg::FolderScanned(Some((root, entries, total_pages)))
                }
            };
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
    }

    /// Merge scanned folder entries into the library, preserving user state
    /// (groups, favorite flag, added time) for entries that already exist.
    fn apply_folder_entries(
        &mut self,
        root: PathBuf,
        entries: Vec<LibraryEntry>,
        total_pages: usize,
    ) {
        self.import_busy = false;
        if entries.is_empty() {
            self.error(format!(
                "no image folders found inside {} (looked for jpg/png/webp/gif)",
                root.display()
            ));
            return;
        }
        let mut added = 0usize;
        let mut updated = 0usize;
        for entry in entries {
            if let Some(existing) = self.store.library.get_mut(&entry.key) {
                existing.title = entry.title;
                existing.source_name = entry.source_name;
                existing.thumb_url = entry.thumb_url;
                existing.favorite = true;
                existing.imported = true;
                existing.folder_import = true;
                existing.chapters = entry.chapters;
                existing.remote.clear();
                existing.remote_at = store::now_secs();
                updated += 1;
            } else {
                self.store.library.insert(entry.key.clone(), entry);
                added += 1;
            }
        }
        if added + updated == 0 {
            self.error("the scanned folders contained no readable pages");
            return;
        }
        self.store.save_library();
        self.tab = Tab::Library;
        self.offline_open = None;
        let msg = if updated > 0 {
            format!("added {added}, updated {updated} folder(s) · {total_pages} pages")
        } else {
            format!("added {added} folder(s) to offline · {total_pages} pages")
        };
        self.toast(msg);
    }

    /// Add successfully prepared CBZ files to the offline library.
    fn apply_cbz_imports(&mut self, results: Vec<Result<LibraryEntry, String>>) {
        self.import_busy = false;
        let mut imported = Vec::new();
        let mut failures = Vec::new();
        for result in results {
            match result {
                Ok(entry) => imported.push(entry),
                Err(error) => failures.push(error),
            }
        }
        if imported.is_empty() {
            if failures.is_empty() {
                self.error("no CBZ or ZIP files found in the selected folder");
            } else {
                self.error(failures.join("; "));
            }
            return;
        }

        let count = imported.len();
        let total_pages: usize = imported
            .iter()
            .flat_map(|entry| &entry.chapters)
            .map(|chapter| chapter.pages)
            .sum();
        let single_title = if count == 1 {
            Some(imported[0].title.clone())
        } else {
            None
        };
        for entry in imported {
            self.store.library.insert(entry.key.clone(), entry);
        }
        self.store.save_library();
        self.tab = Tab::Library;
        self.offline_open = None;
        if let Some(title) = single_title {
            self.toast(format!("added “{title}” ({total_pages} pages) to offline"));
        } else {
            self.toast(format!("added {count} CBZ file(s) · {total_pages} pages to offline"));
        }
        if !failures.is_empty() {
            self.error(format!(
                "some CBZ files could not be imported: {}",
                failures.join("; ")
            ));
        }
    }

    // ------------------------------------------------------- offline deletion

    /// Ask before deleting one downloaded chapter from disk.
    pub fn ask_delete_download(&mut self, key: String, chapter_id: i64, name: String) {
        let Some(entry) = self.store.library.get(&key) else {
            return;
        };
        let title = entry.title.clone();
        let display = if name.trim().is_empty() {
            "this chapter".to_string()
        } else {
            format!("“{name}”")
        };
        self.confirm = Some(Confirm {
            title: "Delete downloaded chapter?".to_string(),
            body: format!(
                "{display} of “{title}” will be removed from offline storage. Downloaded pages for this chapter are deleted from disk. This cannot be undone."
            ),
            action: ConfirmAction::DeleteDownload { key, chapter_id },
        });
    }

    /// Ask before deleting a manga and every file that belongs to it.
    pub fn ask_remove_manga(&mut self, key: String) {
        let Some(entry) = self.store.library.get(&key) else {
            return;
        };
        let title = entry.title.clone();
        let downloads = entry.chapters.len();
        let (title_text, body) = if entry.folder_import {
            (
                "Remove this folder from the library?".to_string(),
                format!(
                    "“{title}” will be removed from the offline library. Its folder and image files stay untouched on disk."
                ),
            )
        } else {
            (
                "Delete this manga?".to_string(),
                format!(
                    "“{title}” will be removed from the offline library and all of its files ({downloads} downloaded chapter(s)) will be deleted. This cannot be undone."
                ),
            )
        };
        self.confirm = Some(Confirm {
            title: title_text,
            body,
            action: ConfirmAction::RemoveLibrary {
                key,
                keep_files: entry.folder_import,
            },
        });
    }

    pub fn confirm_yes(&mut self) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        match confirm.action {
            ConfirmAction::RemoveLibrary { key, .. } => self.remove_library_entry(&key),
            ConfirmAction::DeleteDownload { key, chapter_id } => {
                self.delete_download(&key, chapter_id)
            }
        }
    }

    pub fn confirm_no(&mut self) {
        self.confirm = None;
    }

    /// Delete the library row, every downloaded chapter and the manga folder.
    fn remove_library_entry(&mut self, key: &str) {
        let Some(entry) = self.store.library.remove(key) else {
            return;
        };
        let root = store::manga_dir_root();
        let mut dirs: Vec<PathBuf> = Vec::new();

        for ch in &entry.chapters {
            let path = ch.abs_path();
            // Only remove files kalak owns (under `library/`); folder imports
            // reference the user's folders in place and must never be wiped.
            if path.starts_with(&root) && path != root {
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
            if !entry.imported {
                if let Some(parent) = path.parent() {
                    if parent.starts_with(&root) && parent != root && !dirs.iter().any(|d| d == parent) {
                        dirs.push(parent.to_path_buf());
                    }
                }
            }
        }

        // The folder is derived from the current title, which can differ from
        // the title used when the chapter was downloaded, so also try the
        // canonical path and every parent seen above.
        if !entry.imported {
            let canonical = store::manga_dir(&entry.source_name, &entry.title, entry.manga_id);
            if !dirs.iter().any(|d| d == &canonical) {
                dirs.push(canonical);
            }
            for dir in &dirs {
                if dir.starts_with(&root) && dir != &root {
                    let _ = std::fs::remove_dir_all(dir);
                }
            }
            // Remove the now empty per-source folder, but never the downloads root.
            for dir in &dirs {
                if let Some(parent) = dir.parent() {
                    if parent.starts_with(&root) && parent != &root {
                        let empty = std::fs::read_dir(parent)
                            .map(|mut rd| rd.next().is_none())
                            .unwrap_or(false);
                        if empty {
                            let _ = std::fs::remove_dir(parent);
                        }
                    }
                }
            }
        }

        if !entry.thumb_url.is_empty() {
            let _ = std::fs::remove_file(thumb_disk_path(&entry.thumb_url));
        }
        if self.offline_open.as_deref() == Some(key) {
            self.offline_open = None;
        }
        self.store.clear_manga_progress(key);
        self.store.clear_manual_read_marks(key);
        self.store.save_library();
        self.toast(format!("deleted '{}' from offline", entry.title));
    }

    pub fn set_browse_card_size(&mut self, size: f32) {
        self.store.cfg.browse_card_size = size.clamp(88.0, 320.0);
        self.mark_config_dirty();
    }

    pub fn set_offline_card_size(&mut self, size: f32) {
        self.store.cfg.offline_card_size = size.clamp(110.0, 380.0);
        self.mark_config_dirty();
    }

    pub fn set_offline_list_view(&mut self, list: bool) {
        self.store.cfg.offline_list_view = list;
        self.mark_config_dirty();
    }

    pub fn toggle_sidebar(&mut self) {
        self.store.cfg.sidebar_collapsed = !self.store.cfg.sidebar_collapsed;
        self.mark_config_dirty();
    }

    pub fn set_reader_double_click_zoom(&mut self, enabled: bool) {
        self.store.cfg.reader_double_click_zoom = enabled;
        self.mark_config_dirty();
    }

    /// Jump to the page typed in the reader's page box.
    pub fn goto_page(&mut self) {
        let Ok(n) = self.goto_page.trim().parse::<usize>() else {
            return;
        };
        let count = self.viewer.as_ref().map(|v| v.pages.len()).unwrap_or(0);
        if n >= 1 && n <= count {
            if let Some(v) = self.viewer.as_mut() {
                v.index = n - 1;
                v.offset = egui::Vec2::ZERO;
            }
            self.goto_page.clear();
        } else {
            self.toast(format!("this chapter has pages 1–{count}"));
        }
    }

    /// Save the current page at its original quality into `screenshots/`.
    pub fn save_current_page(&mut self) {
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        let Some(src) = viewer.pages.get(viewer.index).cloned() else {
            return;
        };
        let title = viewer.title.clone();
        let chapter = viewer
            .chapters
            .get(viewer.pos)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let page = viewer.index + 1;
        let base = format!(
            "{} - {} - p{:03}",
            store::sanitize(&title, 70),
            store::sanitize(&chapter, 60),
            page
        );
        let http = self.native_http.clone();
        let tx = self.tx.clone();
        self.go(async move {
            let res = save_page_file(&http, &src, &base).await;
            let _ = tx.send(Msg::Screenshot(res));
        });
    }

    // ------------------------------------------------------- offline library

    pub fn open_offline(&mut self, key: String) {
        let entry = self.store.library.get(&key).cloned();
        self.offline_open = Some(key);
        self.offline_loading = false;
        let Some(entry) = entry else { return };
        if entry.imported {
            return;
        }
        // Show the saved snapshot immediately, then refresh it in the
        // background when it is missing or old. Clicking "Chapters" therefore
        // never lands on an empty page that needs a manual Refresh.
        let stale = entry.remote.is_empty() || store::now_secs() - entry.remote_at > 600;
        if stale {
            self.refresh_offline();
        }
    }

    /// Re-fetch the chapter list for the manga open in the offline view.
    pub fn refresh_offline(&mut self) {
        let Some(key) = self.offline_open.clone() else {
            return;
        };
        let Some(entry) = self.store.library.get(&key).cloned() else {
            return;
        };
        if entry.imported {
            self.toast("imported CBZ files are already complete");
            return;
        }
        if entry.url.is_empty() {
            self.error("this entry has no saved URL to refresh");
            return;
        }
        self.offline_loading = true;
        let tx = self.tx.clone();
        if self.engine == EngineKind::Native {
            let http = self.native_http.clone();
            let url = entry.url.clone();
            let source_id = entry.source_id;
            self.go(async move {
                let res = match native::source(source_id as usize) {
                    Some(src) if !url.is_empty() => native::chapters(&http, src, &url).await,
                    Some(_) => Err("this entry has no saved URL".to_string()),
                    None => Err("unknown source".to_string()),
                };
                let _ = tx.send(Msg::Chapters {
                    key,
                    offline: true,
                    res,
                });
            });
        } else {
            let api = self.api.clone();
            let manga_id = entry.manga_id;
            self.go(async move {
                let res = api.chapters(manga_id).await;
                let _ = tx.send(Msg::Chapters {
                    key,
                    offline: true,
                    res,
                });
            });
        }
    }

    /// Queue one chapter from the offline snapshot.
    pub fn download_remote_chapter(&mut self, entry: &LibraryEntry, remote: &store::RemoteChapter) {
        let chapter = Chapter {
            id: if remote.id != 0 {
                remote.id
            } else {
                hash_id_or(&remote.url, &remote.name)
            },
            name: remote.name.clone(),
            chapter_number: remote.number,
            page_count: remote.page_count,
            scanlator: None,
            source_order: 0,
            is_read: false,
            url: remote.url.clone(),
        };
        let manga = Manga {
            id: entry.manga_id,
            source_id: entry.source_id,
            title: entry.title.clone(),
            thumbnail_url: entry.thumb_url.clone(),
            author: None,
            artist: None,
            description: None,
            genre: Vec::new(),
            status: String::new(),
            in_library: true,
            url: entry.url.clone(),
        };
        self.download_chapter(&manga, &chapter);
    }

    /// Download chapters from the series currently open in Browse. The range
    /// controls are shown before the manga is favorited; queueing the first
    /// chapter keeps the series (with its chapter snapshot) as usual.
    pub fn download_range_browsing(&mut self, manga: &Manga) {
        let (lo, hi) = match parse_chapter_range(&self.range_from, &self.range_to) {
            Ok(range) => range,
            Err(message) => {
                self.error(format!("range: {message}"));
                return;
            }
        };
        if self.chapters.is_empty() {
            self.error("no chapters loaded yet — press Refresh chapters first");
            return;
        }
        let picked: Vec<Chapter> = self
            .chapters
            .iter()
            .filter(|c| chapter_in_range(c.chapter_number, lo, hi))
            .cloned()
            .collect();
        if picked.is_empty() {
            self.error(format!("no chapters between {lo} and {hi}"));
            return;
        }
        for chapter in &picked {
            self.download_chapter(manga, chapter);
        }
        self.toast(format!("queued {} chapters ({lo}–{hi})", picked.len()));
    }

    /// Download every saved chapter whose number falls inside the range boxes.
    pub fn download_range(&mut self, key: &str) {
        let (lo, hi) = match parse_chapter_range(&self.range_from, &self.range_to) {
            Ok(range) => range,
            Err(message) => {
                self.error(format!("range: {message}"));
                return;
            }
        };
        let Some(entry) = self.store.library.get(key).cloned() else {
            return;
        };
        if entry.remote.is_empty() {
            self.error("no chapter list yet — press Refresh first");
            return;
        }
        let picked: Vec<store::RemoteChapter> = entry
            .remote
            .iter()
            .filter(|c| chapter_in_range(c.number, lo, hi))
            .cloned()
            .collect();
        if picked.is_empty() {
            self.error(format!("no chapters between {lo} and {hi}"));
            return;
        }
        for ch in &picked {
            self.download_remote_chapter(&entry, ch);
        }
        self.toast(format!("queued {} chapters ({lo}–{hi})", picked.len()));
    }

    /// Set the reader zoom as a percentage (100 % = whole page visible).
    pub fn set_reader_zoom(&mut self, percent: f32) {
        let zoom = (percent / 100.0).clamp(0.05, 10.0);
        if let Some(v) = self.viewer.as_mut() {
            v.zoom = zoom;
        }
        self.store.cfg.reader_zoom = zoom;
        self.mark_config_dirty();
    }

    /// Remember the live zoom without touching the disk (called every frame the
    /// user scrolls/pinches); `Drop`/window close persists it.
    pub fn remember_zoom(&mut self, zoom: f32) {
        self.store.cfg.reader_zoom = zoom.clamp(0.05, 10.0);
    }

    /// Mark settings as needing a write.  Dragging a slider fires `changed()`
    /// every frame, so writing config.json inside the setter would hit the disk
    /// 60 times a second; the pump flushes once the pointer is released.
    fn mark_config_dirty(&mut self) {
        self.config_dirty = true;
    }

    pub fn remember_fit_width(&mut self, fit_width: bool) {
        self.store.cfg.reader_fit_width = fit_width;
    }

    pub fn set_reader_fit_width(&mut self, fit_width: bool) {
        if let Some(v) = self.viewer.as_mut() {
            v.fit_width = fit_width;
            v.offset = egui::Vec2::ZERO;
        }
        self.store.cfg.reader_fit_width = fit_width;
        self.mark_config_dirty();
    }

    /// Flip or reset chapter-list display order. This only affects how rows
    /// are arranged; reading and next/previous navigation stay in chapter
    /// number order.
    pub fn set_chapters_reversed(&mut self, reversed: bool) {
        if self.store.cfg.chapters_reversed == reversed {
            return;
        }
        self.store.cfg.chapters_reversed = reversed;
        self.store.save_config();
        self.toast(if reversed {
            "chapter order reversed — first chapter is at the top"
        } else {
            "chapter order reset"
        });
    }

    pub fn set_max_downloads(&mut self, max: usize) {
        let max = max.clamp(1, 8);
        if self.store.cfg.max_downloads == max {
            return;
        }
        self.store.cfg.max_downloads = max;
        self.mark_config_dirty();
        self.pump_downloads();
    }

    // ------------------------------------------------------------ groups

    /// User-defined source groups from config (persisted across launches).
    pub fn source_groups(&self) -> &[store::SourceGroup] {
        &self.store.cfg.source_groups
    }

    /// Native sources visible with the current NSFW setting and source-group
    /// filter applied. Group membership is matched by source name.
    pub fn visible_native_sources(&self) -> Vec<&'static NativeSource> {
        let mut list = self.native_sources();
        if let Some(group) = self.active_source_group() {
            list.retain(|s| group.sources.iter().any(|n| n == s.name));
        }
        list
    }

    pub fn active_source_group(&self) -> Option<&store::SourceGroup> {
        let filter = self.source_group_filter.as_deref()?;
        self.store
            .cfg
            .source_groups
            .iter()
            .find(|g| g.name.eq_ignore_ascii_case(filter))
    }

    /// Filter the Browse sources by a user group (or `None` for all). When the
    /// active source is not part of the chosen group, pick its first source;
    /// an empty group leaves the current selection untouched and shows a hint.
    pub fn set_source_group_filter(&mut self, group: Option<String>) {
        self.source_group_filter = group;
        let visible = self.visible_native_sources();
        if let Some(first) = visible.first() {
            if self.native_sel != Some(first.id) {
                self.select_native(first.id);
            }
        }
    }

    pub fn create_source_group(&mut self) {
        let name = self.new_source_group_name.trim().to_string();
        if name.is_empty() {
            return;
        }
        if self.store.ensure_source_group(&name) {
            self.toast(format!(
                "source group “{name}” created — right-click a source or use the Sources tab to assign it"
            ));
            self.new_source_group_name.clear();
            self.show_new_source_group = false;
        } else {
            self.error("choose a unique group name (1–40 characters)");
        }
    }

    pub fn delete_source_group(&mut self, name: &str) {
        if self.store.remove_source_group(name) {
            if self
                .source_group_filter
                .as_deref()
                .map(|f| f.eq_ignore_ascii_case(name))
                .unwrap_or(false)
            {
                self.source_group_filter = None;
            }
            self.toast(format!("source group “{name}” removed"));
        }
    }

    pub fn set_source_group_membership(&mut self, group: &str, source: &str, member: bool) {
        self.store.set_source_in_group(group, source, member);
    }

    pub fn add_group(&mut self) {
        let name = self.new_group_name.trim().to_string();
        if name.is_empty() {
            return;
        }
        if self.store.ensure_group(&name) {
            self.toast(format!("group “{name}” created"));
            if let Some(detail) = self.detail.clone() {
                let key = self.store.upsert(&detail, &self.current_source_name());
                self.ensure_favorite(&detail);
                self.store.toggle_group(&key, &name);
            }
        }
        self.new_group_name.clear();
        self.show_new_group = false;
    }

    pub fn delete_group(&mut self, name: &str) {
        self.store.remove_group(name);
        if self.library_group_filter.as_deref() == Some(name) {
            self.library_group_filter = None;
        }
        self.toast(format!("group “{name}” removed"));
    }

    pub fn toggle_entry_group(&mut self, key: &str, group: &str) {
        let was_member = self
            .store
            .library
            .get(key)
            .map(|e| e.groups.iter().any(|g| g == group))
            .unwrap_or(false);
        let was_favorite = self.favorite_key(key);
        let thumb = self
            .store
            .library
            .get(key)
            .map(|e| e.thumb_url.clone())
            .unwrap_or_default();
        if self.store.toggle_group(key, group) && !was_member {
            if !was_favorite {
                self.ensure_cover_cached(&thumb);
            }
            self.toast(if was_favorite {
                format!("added to {group}")
            } else {
                format!("added to {group} · saved to favorites")
            });
        }
    }

    pub fn toggle_detail_group(&mut self, group: &str, on: bool) {
        let Some(detail) = self.detail.clone() else {
            return;
        };
        let source_name = self.current_source_name();
        let key = self.store.upsert(&detail, &source_name);
        let was_favorite = self.favorite_key(&key);
        if self.store.set_group_membership(&key, group, on) && on {
            if !was_favorite {
                self.ensure_cover_cached(&detail.thumbnail_url);
            }
            let has_snapshot = self
                .store
                .library
                .get(&key)
                .map(|e| !e.remote.is_empty())
                .unwrap_or(false);
            if !has_snapshot && !self.chapters.is_empty() {
                let chapters = self.chapters.clone();
                self.store.record_remote(&key, &chapters);
            }
            self.toast(if was_favorite {
                format!("added to {group}")
            } else {
                format!("added to {group} · saved to favorites")
            });
        }
    }

    pub fn library_keys(&self) -> Vec<String> {
        let filter = self.library_group_filter.clone();
        let mut items: Vec<&LibraryEntry> = self
            .store
            .library
            .values()
            .filter(|e| e.favorite || e.has_downloads())
            .filter(|e| match &filter {
                None => true,
                Some(g) => e.groups.iter().any(|x| x == g),
            })
            .collect();
        items.sort_by(|a, b| b.added_at.cmp(&a.added_at));
        items.into_iter().map(|e| e.key.clone()).collect()
    }

    // ---------------------------------------------------------------- images

    fn thumb_cache_key(key: &str, url: &str) -> String {
        let url = url.trim();
        if url.is_empty() {
            // Missing covers all share one "nothing to load" placeholder.
            format!("t:empty:{key}")
        } else {
            // Content-addressed by URL so the same cover is decoded once and
            // shared by Browse, Offline and History.
            format!("t:{}", fnv_hex(url))
        }
    }

    /// Live state of a cover (download progress or the failure reason). `None`
    /// means nothing has been requested for this URL yet.
    pub fn thumb_status(
        &self,
        key: &str,
        url: &str,
    ) -> Option<crate::images::ImageStatus> {
        if url.trim().is_empty() {
            return None;
        }
        self.images.status(&Self::thumb_cache_key(key, url))
    }

    pub fn page_status(&self, src: &PageSrc) -> Option<crate::images::ImageStatus> {
        self.images.status(&src.key())
    }

    fn thumbnail_referer(&self, key: &str, url: &str) -> Option<String> {
        if let Some(known) = referer_for(url) {
            return Some(known.to_string());
        }
        // Library keys start with the numeric source id (`<source>/<manga>`).
        // Use that source's page as the hotlink referer, never whichever
        // unrelated source happens to be selected in the Browse sidebar.
        if let Some(id) = key.split('/').next().and_then(|s| s.parse::<usize>().ok()) {
            if let Some(src) = native::source(id) {
                return Some(site_referer(src));
            }
        }
        url_origin(url)
    }

    pub fn thumb(&mut self, key: &str, id: i64, url: &str) -> Option<egui::TextureHandle> {
        let url = url.trim();
        if url.is_empty() {
            return None;
        }
        let ck = Self::thumb_cache_key(key, url);
        if let Some(t) = self.images.get(&ck) {
            return Some(t.clone());
        }
        if self.images.claim(&ck) {
            let native =
                self.engine == EngineKind::Native || referer_for(url).is_some() || id <= 0;
            let referer = self.thumbnail_referer(key, url);
            self.spawn_image(
                ck,
                ImgSource::Thumb {
                    id,
                    url: url.to_string(),
                    referer,
                    native,
                },
                320,
            );
        }
        None
    }

    pub fn page_tex(&mut self, src: &PageSrc) -> Option<egui::TextureHandle> {
        let ck = src.key();
        if let Some(t) = self.images.get(&ck) {
            return Some(t.clone());
        }
        if self.images.claim(&ck) {
            let source = match src {
                PageSrc::Url { url, referer } => ImgSource::Url {
                    url: url.clone(),
                    referer: referer.clone(),
                },
                PageSrc::File(p) => ImgSource::File(p.clone()),
                PageSrc::Cbz { path, index } => ImgSource::Cbz {
                    path: path.clone(),
                    index: *index,
                },
            };
            self.spawn_image(ck, source, 2400);
        }
        None
    }

    fn spawn_image(&self, key: String, source: ImgSource, cap: u32) {
        let api = self.api.clone();
        let native_http = self.native_http.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.go(async move {
            let cache_url = match &source {
                ImgSource::Url { url, .. } if crate::page_cache::is_remote(url) => {
                    Some(url.clone())
                }
                _ => None,
            };
            let thumb_disk = match &source {
                ImgSource::Thumb { url, .. } if crate::page_cache::is_remote(url) => {
                    Some(thumb_disk_path(url))
                }
                _ => None,
            };
            // Track whether bytes came from a disk cache so a corrupt file is
            // invalidated on decode failure instead of being retried forever.
            let mut loaded_from_disk = false;
            let bytes = match source {
                ImgSource::Url { url, referer } => {
                    // Read-through chapter page cache: a page read once is
                    // decoded straight from disk on every later visit, even
                    // after restarting kalak.
                    if let Some(cached) = crate::page_cache::read_url(&url).await {
                        loaded_from_disk = true;
                        let len = cached.len() as u64;
                        let _ = tx.send(Msg::ImageProgress {
                            key: key.clone(),
                            loaded: len,
                            total: Some(len),
                            decoding: true,
                        });
                        ctx.request_repaint();
                        Ok(cached)
                    } else {
                        fetch_streamed(
                            &native_http,
                            &url,
                            referer.as_deref(),
                            &key,
                            &tx,
                            &ctx,
                        )
                        .await
                    }
                }
                ImgSource::Thumb {
                    id,
                    url,
                    referer,
                    native: use_native,
                } => {
                    let disk = thumb_disk_path(&url);
                    let is_remote = crate::page_cache::is_remote(&url);
                    // The disk cache is checked first: a cover that was ever
                    // shown is drawn instantly, even with no connection, instead
                    // of waiting for a network timeout before falling back.
                    let mut cached: Option<Vec<u8>> = None;
                    if let Ok(b) = tokio::fs::read(&disk).await {
                        if !b.is_empty() {
                            cached = Some(b);
                        }
                    }
                    match cached {
                        Some(b) => {
                            loaded_from_disk = true;
                            Ok(b)
                        }
                        // Local-only pseudo URLs (imported CBZ / scanned folder)
                        // never touch the network.
                        None if !is_remote => Err(format!("local cover missing for {url}")),
                        None => {
                            let fetched = if use_native {
                                fetch_streamed(
                                    &native_http,
                                    &url,
                                    referer.as_deref(),
                                    &key,
                                    &tx,
                                    &ctx,
                                )
                                .await
                            } else {
                                api.fetch_thumbnail(id, &url).await
                            };
                            match fetched {
                                // Written to disk only after successful decode.
                                Ok(b) => Ok(b),
                                Err(e) => match tokio::fs::read(&disk).await {
                                    Ok(b) if !b.is_empty() => {
                                        loaded_from_disk = true;
                                        Ok(b)
                                    }
                                    _ => Err(e),
                                },
                            }
                        }
                    }
                }
                ImgSource::File(p) => tokio::fs::read(p).await.map_err(|e| e.to_string()),
                ImgSource::Cbz { path, index } => {
                    let joined = tokio::task::spawn_blocking(move || {
                        crate::cbz::CbzArchive::open(&path)
                            .and_then(|a| a.read_page(index))
                            .map_err(|e| e.to_string())
                    })
                    .await;
                    match joined {
                        Ok(r) => r,
                        Err(e) => Err(e.to_string()),
                    }
                }
            };

            let res = match bytes {
                Ok(b) if b.is_empty() => {
                    Err("the image server returned an empty response".to_string())
                }
                Ok(b) => {
                    let joined = tokio::task::spawn_blocking(move || {
                        let decoded = crate::images::decode(&b, cap);
                        (decoded, b)
                    })
                    .await;
                    match joined {
                        Ok((Ok(image), original)) => {
                            // Cache only bytes that decoded successfully, so an
                            // HTML challenge/error page can never poison it.
                            if let Some(url) = cache_url.as_deref() {
                                let _ = crate::page_cache::store_url(url, &original).await;
                            }
                            // Persist a valid cover atomically (only after the
                            // decoder accepted it, never for an HTML error page).
                            if !loaded_from_disk {
                                if let Some(path) = thumb_disk.as_ref() {
                                    if image::guess_format(&original).is_ok() {
                                        let _ =
                                            tokio::fs::create_dir_all(store::thumbs_dir()).await;
                                        let tmp = path.with_extension("img.part");
                                        if tokio::fs::write(&tmp, &original).await.is_ok()
                                            && tokio::fs::rename(&tmp, path).await.is_err()
                                        {
                                            let _ = tokio::fs::remove_file(&tmp).await;
                                        }
                                    }
                                }
                            }
                            Ok(image)
                        }
                        Ok((Err(e), _)) => {
                            if loaded_from_disk {
                                if let Some(url) = cache_url.as_deref() {
                                    let _ = crate::page_cache::remove_url(url).await;
                                }
                                if let Some(path) = thumb_disk.as_ref() {
                                    let _ = tokio::fs::remove_file(path).await;
                                }
                            }
                            Err(format!("could not decode image: {e}"))
                        }
                        Err(e) => Err(format!("image decode task failed: {e}")),
                    }
                }
                Err(e) => Err(e),
            };
            let _ = tx.send(Msg::Image { key, res });
        });
    }

    /// Clear a failed page's error and fetch/decode it again.
    pub fn retry_page(&mut self, src: &PageSrc) {
        let ck = src.key();
        self.images.clear_failed(&ck);
        let _ = self.page_tex(src);
    }

    /// Clear a failed cover's error and try again.
    #[allow(dead_code)]
    pub fn retry_thumb(&mut self, key: &str, id: i64, url: &str) {
        let ck = Self::thumb_cache_key(key, url);
        self.images.clear_failed(&ck);
        let _ = self.thumb(key, id, url);
    }

    // ----------------------------------------------------------------- pump

    fn pump(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            self.handle(msg);
        }
        self.pump_downloads();
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Sources(Ok(list)) => {
                self.sources_loading = false;
                self.sources = list;
                let valid = self
                    .selected_source
                    .map(|id| self.sources.iter().any(|s| s.id == id))
                    .unwrap_or(false);
                if !valid {
                    self.selected_source = self.sources.first().map(|s| s.id);
                    self.genre_filter = None;
                    if self.selected_source.is_some() {
                        self.browse(1);
                    }
                }
                if let Some(names) = self.pending_source_names.take() {
                    if self.open_source_named(&names) {
                        self.toast("opened the extension's source");
                    } else {
                        self.toast("extension installed — its source is not listed yet");
                    }
                }
            }
            Msg::Sources(Err(e)) => {
                self.sources_loading = false;
                self.error(format!("could not load sources: {e}"));
            }
            Msg::Extensions(Ok(mut list)) => {
                self.ext_loading = false;
                list.sort_by(|a, b| {
                    a.lang.cmp(&b.lang).then_with(|| {
                        a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())
                    })
                });
                let installed = list.iter().filter(|e| e.is_installed).count();
                self.extensions = list;
                if installed > 0 && self.sources.is_empty() {
                    self.load_sources();
                }
            }
            Msg::Extensions(Err(e)) => {
                self.ext_loading = false;
                self.error(format!("extension catalogue: {e}"));
            }
            Msg::ExtAction(label, res) => match res {
                Ok(()) => self.toast(label),
                Err(e) => self.error(e),
            },
            Msg::Browse { seq, res } => {
                if seq != self.browse_seq {
                    return;
                }
                self.results_loading = false;
                match res {
                    Ok((mangas, has_next)) => {
                        self.results_has_next = has_next;
                        let mut seen: std::collections::HashSet<String> =
                            self.results.iter().map(|m| m.key()).collect();
                        for m in mangas {
                            if seen.insert(m.key()) {
                                self.results.push(m);
                            }
                        }
                    }
                    Err(e) => self.error(format!("browse failed: {e}")),
                }
            }
            Msg::Details(full) => {
                let key = full.key();
                let mut updated = false;
                if let Some(detail) = self.detail.as_mut() {
                    if detail.key() == key {
                        if !full.title.is_empty() {
                            detail.title = full.title;
                        }
                        if !full.thumbnail_url.is_empty() {
                            detail.thumbnail_url = full.thumbnail_url;
                        }
                        if full.description.as_deref().map(str::len).unwrap_or(0) > 0 {
                            detail.description = full.description;
                        }
                        if !full.genre.is_empty() {
                            detail.genre = full.genre;
                        }
                        if full.author.is_some() {
                            detail.author = full.author;
                        }
                        if !full.status.is_empty() {
                            detail.status = full.status;
                        }
                        updated = true;
                    }
                }
                // Keep the offline snapshot in sync (tags/cover/description),
                // so Offline shows the same metadata as the detail page.
                if updated && self.store.library.contains_key(&key) {
                    if let Some(detail) = self.detail.clone() {
                        let source = self.source_name_of(&detail);
                        self.store.upsert(&detail, &source);
                        self.store.save_library();
                    }
                }
            }
            Msg::Chapters {
                key,
                offline,
                res,
            } => {
                let detail_matches = self.detail.as_ref().map(|d| d.key() == key).unwrap_or(false);

                if offline {
                    // Offline rows come from entry.remote. Never overwrite the
                    // browse detail's self.chapters with another manga's list.
                    if self.offline_open.as_deref() == Some(key.as_str()) {
                        self.offline_loading = false;
                    }
                    match res {
                        Ok(list) => {
                            if self.store.library.contains_key(&key) {
                                self.store.record_remote(&key, &list);
                            }
                        }
                        Err(e) => {
                            let has_snapshot = self
                                .store
                                .library
                                .get(&key)
                                .map(|x| !x.remote.is_empty())
                                .unwrap_or(false);
                            if !has_snapshot {
                                self.error(format!("chapters: {e}"));
                            }
                        }
                    }
                    return;
                }

                if !detail_matches {
                    return;
                }
                self.chapters_loading = false;
                match res {
                    Ok(list) => {
                        if self.store.library.contains_key(&key) {
                            self.store.record_remote(&key, &list);
                        }
                        self.chapters = list;
                    }
                    Err(e) => self.error(format!("chapters: {e}")),
                }
            }
            Msg::Pages {
                request_id,
                chapter_id,
                res,
            } => {
                // Ignore late responses from a chapter the reader already left
                // (fast chapter rail, retry, or closing the viewer).
                let Some(pending_ref) = self.pending_open.as_ref() else {
                    return;
                };
                if pending_ref.request_id != request_id {
                    return;
                }
                let Some(pending) = self.pending_open.take() else {
                    return;
                };
                let fallback_page = pending.fallback_page;
                let progress_key =
                    store::chapter_progress_key(&pending.manga.key(), &chapter_id.to_string());
                let saved = self.store.reading_progress(&progress_key);
                let referer = self.pending_referer.take();
                match res {
                    Ok(urls) => {
                        let pages: Vec<PageSrc> = urls
                            .into_iter()
                            .filter(|u| !u.trim().is_empty())
                            .map(|url| PageSrc::Url {
                                url,
                                referer: referer.clone(),
                            })
                            .collect();
                        let Some(viewer) = self.viewer.as_mut() else {
                            return;
                        };
                        if viewer.pos != pending.pos {
                            return;
                        }
                        viewer.loading = false;
                        if pages.is_empty() {
                            viewer.pages.clear();
                            viewer.error =
                                Some("No pages were found for this chapter.".to_string());
                            return;
                        }
                        let total = pages.len();
                        viewer.pages = pages;
                        viewer.error = None;
                        // Resume the chapter where it was closed; if this is a
                        // first visit, respect the page-turn fallback.
                        viewer.index = saved
                            .map(|p| p.resume_page(total))
                            .or_else(|| fallback_page.map(|p| p.min(total - 1)))
                            .unwrap_or(0)
                            .min(total - 1);
                        viewer.offset = egui::Vec2::ZERO;
                        self.chapter_rail = Default::default();
                        self.page_scrubber = Default::default();
                        self.last_progress_sig = None;
                        self.progress_dirty = false;
                        // Only record History once a chapter actually has
                        // pages, so a failed click never replaces the working
                        // "Continue reading" target.
                        if let Some(cref) = pending.chapters.get(pending.pos) {
                            let chapter = Chapter {
                                id: cref.id,
                                name: cref.name.clone(),
                                chapter_number: cref.number,
                                page_count: 0,
                                scanlator: None,
                                source_order: 0,
                                is_read: false,
                                url: cref.url.clone(),
                            };
                            self.record_history_online(&pending.manga, &chapter);
                        }
                    }
                    Err(e) => {
                        if let Some(viewer) = self.viewer.as_mut() {
                            if viewer.pos == pending.pos {
                                viewer.loading = false;
                                viewer.pages.clear();
                                viewer.error = Some(e.clone());
                            }
                        }
                        self.error(format!("pages: {e}"));
                    }
                }
            }
            Msg::ImageProgress {
                key,
                loaded,
                total,
                decoding,
            } => {
                if decoding {
                    self.images.set_decoding(&key, loaded, total);
                } else {
                    self.images.set_progress(&key, loaded, total);
                }
            }
            Msg::Image { key, res } => match res {
                Ok(image) => {
                    let ctx = self.ctx.clone();
                    self.images.insert(key, image, &ctx);
                }
                Err(e) => {
                    self.log_line("image", &format!("{key}: {e}"));
                    self.images.fail_with(&key, e);
                }
            },
            Msg::Screenshot(res) => match res {
                Ok(path) => self.toast(format!("saved {path}")),
                Err(e) => self.error(format!("screenshot: {e}")),
            },
            Msg::DlProgress {
                id,
                generation,
                done,
                total,
            } => {
                if let Some(job) = self.downloads.iter_mut().find(|j| j.id == id) {
                    if job.generation != generation
                        || !matches!(job.state, DlState::Running | DlState::Pausing)
                    {
                        return;
                    }
                    job.done = done;
                    job.total = total;
                }
            }
            Msg::DlDone {
                id,
                generation,
                chapter,
            } => {
                let mut key = None;
                if let Some(job) = self.downloads.iter_mut().find(|j| j.id == id) {
                    if job.generation != generation
                        || !matches!(job.state, DlState::Running | DlState::Pausing)
                    {
                        return;
                    }
                    job.state = DlState::Done;
                    job.done = job.total;
                    key = Some(job.key.clone());
                }
                if let Some(key) = key {
                    self.store.register_chapter(&key, chapter);
                    self.store.save_library();
                }
            }
            Msg::DlFailed {
                id,
                generation,
                err,
            } => {
                let mut report_error = false;
                if let Some(job) = self.downloads.iter_mut().find(|j| j.id == id) {
                    if job.generation != generation
                        || !matches!(job.state, DlState::Running | DlState::Pausing)
                    {
                        return;
                    }
                    job.state = match job.control.stop_reason() {
                        Some(crate::download::StopReason::Cancelled) => DlState::Cancelled,
                        Some(crate::download::StopReason::Paused) => DlState::Paused,
                        None => {
                            report_error = true;
                            DlState::Failed(err.clone())
                        }
                    };
                }
                if report_error {
                    self.error(format!("download failed: {err}"));
                }
            }
            Msg::DlPaused { id, generation } => {
                if let Some(job) = self.downloads.iter_mut().find(|j| j.id == id) {
                    if job.generation == generation && job.state == DlState::Pausing {
                        // A Stop click may race with the Paused acknowledgement.
                        // Cancel wins so the row ends up terminated, not paused.
                        job.state = if matches!(
                            job.control.stop_reason(),
                            Some(crate::download::StopReason::Cancelled)
                        ) {
                            DlState::Cancelled
                        } else {
                            DlState::Paused
                        };
                    }
                }
            }
            Msg::DlCancelled { id, generation } => {
                if let Some(job) = self.downloads.iter_mut().find(|j| j.id == id) {
                    if job.generation == generation
                        && matches!(job.state, DlState::Running | DlState::Pausing)
                    {
                        job.state = DlState::Cancelled;
                    }
                }
            }
            Msg::CbzImported(Some(Ok(entry))) => self.apply_cbz_imports(vec![Ok(entry)]),
            Msg::CbzImported(Some(Err(error))) => self.apply_cbz_imports(vec![Err(error)]),
            Msg::CbzImported(None) => self.import_busy = false,
            Msg::CbzFolderScanned(Some((root, Ok(results)))) => {
                if results.is_empty() {
                    self.import_busy = false;
                    self.error(format!(
                        "no CBZ or ZIP files found inside {}",
                        root.display()
                    ));
                } else {
                    self.apply_cbz_imports(results);
                }
            }
            Msg::CbzFolderScanned(Some((root, Err(error)))) => {
                self.import_busy = false;
                self.error(format!("cannot scan {}: {error}", root.display()));
            }
            Msg::CbzFolderScanned(None) => self.import_busy = false,
            Msg::FolderScanned(Some((root, entries, total_pages))) => {
                self.apply_folder_entries(root, entries, total_pages)
            }
            Msg::FolderScanned(None) => self.import_busy = false,
            Msg::ServerProbe(alive) => {
                if alive {
                    self.server.status = ServerStatus::Running;
                    self.server_pct = None;
                    self.auto_reset_done = false;
                    self.boot_retries = 0;
                    self.load_sources();
                    self.load_extensions();
                } else if !self.server.alive() {
                    self.server.status = ServerStatus::Stopped;
                    self.error(format!("no server answering at {}", self.api.base));
                }
                // Otherwise a spawn is still in progress - the poller decides.
            }
            Msg::ServerPollFailed => {
                if self.server.alive() {
                    let hint = self.server.failure_hint();
                    self.server.status = ServerStatus::Error(format!(
                        "server did not answer at {} — {hint}",
                        self.api.base
                    ));
                    self.recover_if_needed();
                } else {
                    self.server.status = ServerStatus::Stopped;
                    if self.boot_retries >= 8 {
                        self.error(
                            "Suwayomi failed to start after 8 attempts — see Settings > Server log.                              This is an upstream startup bug in the server, not in kalak.",
                        );
                    } else {
                        self.error("server stopped before it answered — see the log in Settings");
                    }
                }
            }
            Msg::JreProgress(pct) => self.server_pct = Some(pct),
            Msg::JreReady(res) => {
                self.provisioning = None;
                match res {
                    Ok(()) => {
                        self.server.java = Server::detect_java(&self.store.cfg.java_path);
                        self.toast("Java runtime ready");
                        self.ensure_server();
                    }
                    Err(e) => {
                        self.server_pct = None;
                        self.server.status = ServerStatus::Error(e.clone());
                        self.error(e);
                    }
                }
            }
            Msg::Catalogue(Ok(Some((list, fp)))) => {
                let count = list.len();
                self.catalogue = list;
                self.catalogue_pct = None;
                self.catalogue_state = CatalogueState::Ready;
                self.store.store_state.fingerprint = fp;
                self.store.store_state.checked_at = store::now_secs();
                self.store.save_store_state();
                self.toast(format!("extension catalogue updated — {count} extensions"));
                self.ext_loading = true;
                let api = self.api.clone();
                let tx = self.tx.clone();
                self.go(async move {
                    let _ = api.fetch_extensions().await;
                    let _ = tx.send(Msg::Extensions(api.extensions().await));
                });
                self.load_sources();
            }
            Msg::Catalogue(Ok(None)) => {
                self.catalogue_pct = None;
                self.catalogue_state = CatalogueState::Ready;
                self.store.store_state.checked_at = store::now_secs();
                self.store.save_store_state();
            }
            Msg::Catalogue(Err(e)) => {
                self.catalogue_pct = None;
                self.catalogue_state = CatalogueState::Failed(e);
            }
            Msg::CatalogueProgress(pct) => self.catalogue_pct = Some(pct),
            Msg::ExtInstalled {
                pkg,
                res,
                installed,
                source_count,
                source_names,
            } => {
                self.ext_busy = None;
                match res {
                    Ok(()) if installed => {
                        self.toast(format!("installed {pkg} — {source_count} sources available"));
                        self.pending_source_names = Some(source_names);
                    }
                    Ok(()) => self.toast(format!("{pkg} queued; refreshing catalogue")),
                    Err(e) => self.error(format!("install failed: {e}")),
                }
                self.load_extensions();
                self.load_sources();
            }
            Msg::ServerProgress(pct) => {
                self.server_pct = Some(pct);
                self.server.status = ServerStatus::Downloading(pct);
            }
            Msg::ServerDownloaded(res) => {
                self.server_pct = None;
                self.provisioning = None;
                match res {
                    Ok(()) => {
                        self.toast("server downloaded");
                        self.start_server();
                    }
                    Err(e) => {
                        self.server.status = ServerStatus::Error(e.clone());
                        self.error(e);
                    }
                }
            }
        }
    }

    /// Recover from the two known startup failure modes.
    ///
    /// * `ExceptionInInitializerError` is a timing race inside 2.4.x: no state is
    ///   damaged, so simply starting again (with the C1-only JIT flag) wins it.
    /// * A stale/failed database needs wiping before a retry can work.
    fn recover_if_needed(&mut self) {
        if !matches!(self.server.status, ServerStatus::Error(_)) {
            return;
        }
        if Server::log_mentions(&["ExceptionInInitializerError", "LocalSourceSetupFailure"]) {
            if self.boot_retries < 8 {
                self.boot_retries += 1;
                self.server.stop();
                self.toast(format!(
                    "server startup race — retrying ({} of 8)",
                    self.boot_retries
                ));
                self.ensure_server();
            }
            return;
        }
        if self.auto_reset_done {
            return;
        }
        if Server::log_mentions(&[
            "Failed to setup Database",
            "Database may be already in use",
            "MigrationsRunFailure",
        ]) {
            self.auto_reset_done = true;
            Server::reset_data();
            self.server.stop();
            self.toast("server data was stale — rebuilt it, restarting…");
            self.ensure_server();
        }
    }

}

impl eframe::App for Kalak {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump();
        if self.applied_theme != Some(self.theme) {
            theme::set_active(self.theme);
            theme::apply_to_ctx(ctx, &self.theme);
            self.applied_theme = Some(self.theme);
        }
        self.images.begin_frame();
        self.server.reap();
        self.recover_if_needed();

        // The default window is sized for a normal desktop; on a small or
        // high-DPI screen it can be wider than the visible area, which pushes
        // the card-size slider (and other right-aligned controls) off-screen.
        // Correct it during the first few frames, after the WM has reported the
        // real monitor geometry. A window the user moves later is left alone.
        if self.screen_fix_frames > 0 {
            self.screen_fix_frames -= 1;
            if let Some(monitor) = ctx.input(|i| i.viewport().monitor_size) {
                let current = ctx
                    .input(|i| i.viewport().inner_rect.map(|r| r.size()))
                    .unwrap_or(monitor);
                let target = egui::vec2(
                    current.x.min(monitor.x - 24.0).max(620.0),
                    current.y.min(monitor.y - 80.0).max(440.0),
                );
                if target.x < current.x - 1.0 || target.y < current.y - 1.0 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target));
                }
                if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
                    let overflow_x = outer.max.x > monitor.x - 4.0;
                    let overflow_y = outer.max.y > monitor.y - 4.0;
                    if (overflow_x || overflow_y) && outer.min.x < monitor.x && outer.min.y < monitor.y
                    {
                        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                            8.0, 8.0,
                        )));
                    }
                }
            }
        }

        // Stop the managed server when the app closes.
        if ctx.input(|i| i.viewport().close_requested()) {
            self.save_reading_progress_now();
            self.store.save_library();
            self.store.save_config();
        }

        crate::ui::draw(self, ctx);
        let pointer_down = ctx.input(|i| i.pointer.any_down());
        self.sync_reading_progress(pointer_down);

        if self.config_dirty && !ctx.input(|i| i.pointer.any_down()) {
            self.store.save_config();
            self.config_dirty = false;
        }

        // Toasts expire on their own; keep animating only while they live.
        let now = ctx.input(|i| i.time);
        self.toasts.retain(|t| now - t.born < 5.0);
        if !self.toasts.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
        let reader_animating = self.images.any_pending()
            || self.pending_open.is_some()
            || self
                .viewer
                .as_ref()
                .map(|v| v.loading)
                .unwrap_or(false);
        if reader_animating {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        } else if self.chapter_rail.is_active() || crate::challenge::active_host().is_some()
        {
            // The chapter rail/animations need a clock. The page scrubber
            // schedules its own exact fade-in/fade-out/idle wake-ups inside
            // `reader::page_scrubber_overlay`, so it is not polled here.
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
    }
}

impl Drop for Kalak {
    fn drop(&mut self) {
        self.save_reading_progress_now();
        self.store.save_library();
        self.store.save_config();
        self.server.stop();
        // Do not leave a solved challenge browser running after kalak exits.
        crate::challenge::close_all();
    }
}

/// Extract the port from `http://host:port`.
/// Proxy the built-in sources should use: the system proxy when one is
/// enabled, otherwise a direct connection. SOCKS5 with remote DNS (`socks5h`)
/// is preferred so hostnames are resolved through the proxy. The old manual
/// proxy setting was retired with the Java backend and is deliberately ignored.
pub fn proxy_for() -> String {
    if let Some(server) = windows_system_proxy() {
        // Windows reports "host:port"; prefer SOCKS5 with remote DNS.
        if server.contains("://") {
            return server;
        }
        return format!("socks5h://{server}");
    }
    String::new()
}

fn windows_system_proxy() -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("reg");
        cmd.args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        ]);
        // A hidden child process: without this a console window flashes every
        // time the proxy is detected.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
        let out = cmd.output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let enabled = text
            .lines()
            .find(|l| l.contains("ProxyEnable"))
            .map(|l| l.trim_end().ends_with("0x1"))
            .unwrap_or(false);
        if !enabled {
            return None;
        }
        let server = text
            .lines()
            .find(|l| l.contains("ProxyServer"))
            .and_then(|l| l.split("REG_SZ").nth(1))
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        Some(server.to_string())
    }
    #[cfg(not(windows))]
    {
        std::env::var("ALL_PROXY")
            .or_else(|_| std::env::var("HTTPS_PROXY"))
            .ok()
    }
}

/// Referer a CDN expects, found by matching the image host against our sources
/// (e.g. `t.nhentai.net` -> `https://nhentai.net`). Several image CDNs 403
/// without it, and nhentai's thumbnails are exactly that case.
fn referer_for(url: &str) -> Option<&'static str> {
    let host = url
        .split("://")
        .nth(1)?
        .split(['/', '?'])
        .next()?
        .to_ascii_lowercase();
    let host = host.trim_start_matches("www.").to_string();
    fn dom2(h: &str) -> String {
        let p: Vec<&str> = h.split('.').collect();
        if p.len() >= 2 {
            format!("{}.{}", p[p.len() - 2], p[p.len() - 1])
        } else {
            h.to_string()
        }
    }
    // Image CDNs whose hostname is not the site's own domain but still checks
    // the Referer header. The Nato family shares 2xstorage for covers and pages.
    const CDN_REFERERS: [(&str, &str); 8] = [
        ("2xstorage.com", "https://www.manganato.gg/"),
        ("comick.pictures", "https://comick.dev"),
        ("readdetectiveconan.com", "https://mangapill.com/"),
        ("3hentai.xyz", "https://3hentai.net/"),
        ("waitst.com", "https://www.mangabats.com/"),
        ("cmzcdna.site", "https://comizy.io/"),
        ("cmzcdnb.site", "https://comizy.io/"),
        ("comizy.io", "https://comizy.io/"),
    ];
    for (suffix, base) in CDN_REFERERS {
        if host.ends_with(suffix) {
            return Some(base);
        }
    }
    let wanted = dom2(&host);
    for src in native::registry() {
        let base_host = src
            .base
            .split("://")
            .nth(1)
            .unwrap_or("")
            .split('/')
            .next()
            .unwrap_or("")
            .trim_start_matches("www.")
            .to_ascii_lowercase();
        if !base_host.is_empty() && dom2(&base_host) == wanted {
            return Some(src.base);
        }
    }
    None
}

fn prepare_cbz_import(source: &std::path::Path) -> Result<LibraryEntry, String> {
    let title = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Imported comic")
        .trim();
    let title = if title.is_empty() {
        "Imported comic"
    } else {
        title
    }
    .to_string();
    let archive = crate::cbz::CbzArchive::open(source)
        .map_err(|e| format!("cannot read {}: {e}", source.display()))?;
    let pages = archive.page_count();
    let id = native::hash_id(&format!("import:{}", source.display()));
    let dest_dir = store::manga_dir_root().join("_imported");
    std::fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("cannot create the import folder: {e}"))?;
    let dest = dest_dir.join(format!("{} [{}].cbz", store::sanitize(&title, 80), id));
    let same_file = dest.exists()
        && std::fs::canonicalize(&dest)
            .ok()
            .zip(std::fs::canonicalize(source).ok())
            .map(|(a, b)| a == b)
            .unwrap_or(false);
    if !same_file {
        std::fs::copy(source, &dest)
            .map_err(|e| format!("cannot copy {}: {e}", source.display()))?;
    }

    let thumb_url = format!("import://{id}");
    if let Ok(first) = archive.read_page(0) {
        let _ = std::fs::create_dir_all(store::thumbs_dir());
        let _ = std::fs::write(thumb_disk_path(&thumb_url), &first);
    }

    let key = format!("-1/{id}");
    Ok(LibraryEntry {
        key,
        manga_id: id,
        source_id: -1,
        source_name: "Imported".to_string(),
        title: title.clone(),
        thumb_url,
        favorite: true,
        added_at: store::now_secs(),
        imported: true,
        remote_at: store::now_secs(),
        chapters: vec![LocalChapter {
            id,
            name: title,
            number: 1.0,
            path: store::relative_to_root(&dest),
            is_cbz: true,
            pages,
        }],
        ..Default::default()
    })
}

/// Scan a folder tree and build ready-to-insert library entries, caching each
/// manga's first image as its cover. Runs on a helper thread (see `pick_folder`).
fn prepare_folder_entries(root: &std::path::Path) -> (Vec<LibraryEntry>, usize) {
    let scanned = store::scan_image_folders(root);
    let mut entries = Vec::new();
    let mut total_pages = 0usize;
    for m in scanned {
        if m.chapters.is_empty() {
            continue;
        }
        let norm = m.dir.to_string_lossy().replace('\\', "/").to_lowercase();
        let id = native::hash_id(&format!("folder:{norm}"));
        let key = format!("-1/{id}");
        let thumb_url = format!("folder://{id}");
        if let Some(first) = store::folder_pages(&m.chapters[0].dir).first() {
            if let Ok(bytes) = std::fs::read(first) {
                if !bytes.is_empty() {
                    let _ = std::fs::create_dir_all(store::thumbs_dir());
                    let _ = std::fs::write(thumb_disk_path(&thumb_url), &bytes);
                }
            }
        }
        let chapters: Vec<LocalChapter> = m
            .chapters
            .iter()
            .map(|c| {
                let cpath = store::relative_to_root(&c.dir);
                let cid = native::hash_id(&format!("folderch:{}", cpath.to_lowercase()));
                LocalChapter {
                    id: cid,
                    name: c.name.clone(),
                    number: c.number,
                    path: cpath,
                    is_cbz: false,
                    pages: c.pages,
                }
            })
            .collect();
        total_pages += chapters.iter().map(|c| c.pages).sum::<usize>();
        entries.push(LibraryEntry {
            key,
            manga_id: id,
            source_id: -1,
            source_name: "Folder".to_string(),
            title: m.title,
            thumb_url,
            favorite: true,
            added_at: store::now_secs(),
            imported: true,
            folder_import: true,
            remote_at: store::now_secs(),
            chapters,
            ..Default::default()
        });
    }
    (entries, total_pages)
}

/// Stable id for a snapshot chapter (URL preferred, name as fallback).
fn hash_id_or(url: &str, name: &str) -> i64 {
    if url.is_empty() {
        native::hash_id(name)
    } else {
        native::hash_id(url)
    }
}

/// Fetch remote image bytes through `NativeHttp` while forwarding real byte
/// progress to the UI. Used for both chapter pages and cover thumbnails.
async fn fetch_streamed(
    native: &NativeHttp,
    url: &str,
    referer: Option<&str>,
    key: &str,
    tx: &mpsc::Sender<Msg>,
    ctx: &egui::Context,
) -> Result<Vec<u8>, String> {
    let tx_p = tx.clone();
    let ctx_p = ctx.clone();
    let key_p = key.to_string();
    let mut emitted: u64 = 0;
    let result = native
        .get_bytes_with_progress(url, referer, move |loaded, total| {
            if loaded.saturating_sub(emitted) >= 16 * 1024
                || loaded == 0
                || total == Some(loaded)
            {
                emitted = loaded;
                let _ = tx_p.send(Msg::ImageProgress {
                    key: key_p.clone(),
                    loaded,
                    total,
                    decoding: false,
                });
                ctx_p.request_repaint();
            }
        })
        .await;
    if let Ok(bytes) = &result {
        let len = bytes.len() as u64;
        let _ = tx.send(Msg::ImageProgress {
            key: key.to_string(),
            loaded: len,
            total: Some(len),
            decoding: true,
        });
        ctx.request_repaint();
    }
    result
}

/// `https://host/path` -> `https://host`, used as a last-resort hotlink referer
/// for image hosts that are not in the known CDN map.
fn url_origin(url: &str) -> Option<String> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    if host.is_empty() || !matches!(scheme, "http" | "https") {
        None
    } else {
        Some(format!("{scheme}://{host}/"))
    }
}

/// Referer for a built-in source's page images. Several families (Nato,
/// MangaRead, Comizy) serve a hotlink-protection/placeholder response unless
/// the Referer is a directory URL ending in `/`. API sources keep their exact
/// verified base (Comick's CDN expects the bare origin).
fn site_referer(src: &NativeSource) -> String {
    let base = src.base.trim();
    match src.kind {
        native::Kind::Madara(_) | native::Kind::Stream(_) | native::Kind::Nato(_) => {
            format!("{}/", base.trim_end_matches('/'))
        }
        _ => base.to_string(),
    }
}


// ------------------------------------------------------------- chapter helpers

/// Canonical reading order: lowest chapter number first, independent of the
/// source's listing order (APIs/DOM often return newest-first, scans and
/// downloads use different orders). Equal/unknown numbers keep their relative
/// source order thanks to the stable sort.
fn sort_chapter_refs(list: &mut [ChapterRef]) {
    list.sort_by(|a, b| {
        a.number
            .partial_cmp(&b.number)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// Ids of every chapter before `target_id` in ascending chapter-number order,
/// regardless of whether the list is displayed newest-first or reversed.
/// Returns `None` when the target is not in the list.
fn previous_chapter_ids(entries: &[(i64, f32)], target_id: i64) -> Option<Vec<i64>> {
    let mut ordered: Vec<(i64, f32)> = entries.to_vec();
    ordered.sort_by(|a, b| {
        a.1.partial_cmp(&b.1)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let pos = ordered.iter().position(|(id, _)| *id == target_id)?;
    Some(ordered[..pos].iter().map(|(id, _)| *id).collect())
}

fn chapter_ref_from_chapter(c: &Chapter) -> ChapterRef {
    ChapterRef {
        id: c.id,
        name: c.label().to_string(),
        url: c.url.clone(),
        number: c.chapter_number,
    }
}

fn chapter_ref_from_remote(c: &store::RemoteChapter) -> ChapterRef {
    ChapterRef {
        id: if c.id != 0 {
            c.id
        } else {
            hash_id_or(&c.url, &c.name)
        },
        name: if c.name.is_empty() {
            "Chapter".to_string()
        } else {
            c.name.clone()
        },
        url: c.url.clone(),
        number: c.number,
    }
}

fn chapter_refs_from_remote(list: &[store::RemoteChapter]) -> Vec<ChapterRef> {
    let mut out: Vec<ChapterRef> = Vec::with_capacity(list.len());
    for c in list {
        let r = chapter_ref_from_remote(c);
        if out.iter().any(|o| {
            o.id == r.id || (!r.name.is_empty() && o.name.eq_ignore_ascii_case(&r.name))
        }) {
            continue;
        }
        out.push(r);
    }
    out
}

fn chapter_from_remote(c: &store::RemoteChapter) -> Chapter {
    Chapter {
        id: if c.id != 0 {
            c.id
        } else {
            hash_id_or(&c.url, &c.name)
        },
        name: c.name.clone(),
        chapter_number: c.number,
        page_count: c.page_count,
        scanlator: None,
        source_order: 0,
        is_read: false,
        url: c.url.clone(),
    }
}

fn manga_from_entry(entry: &LibraryEntry) -> Manga {
    Manga {
        id: entry.manga_id,
        source_id: entry.source_id,
        title: entry.title.clone(),
        thumbnail_url: entry.thumb_url.clone(),
        author: (!entry.author.is_empty()).then_some(entry.author.clone()),
        artist: None,
        description: (!entry.description.is_empty()).then_some(entry.description.clone()),
        genre: entry.genres.clone(),
        status: String::new(),
        in_library: entry.favorite,
        url: entry.url.clone(),
    }
}

fn manga_from_history(h: &store::HistoryEntry) -> Manga {
    Manga {
        id: h.manga_id,
        source_id: h.source_id,
        title: h.title.clone(),
        thumbnail_url: h.thumb_url.clone(),
        author: None,
        artist: None,
        description: None,
        genre: Vec::new(),
        status: String::new(),
        in_library: false,
        url: h.url.clone(),
    }
}


// -------------------------------------------------------------- screenshots

async fn save_page_file(
    http: &NativeHttp,
    src: &PageSrc,
    base: &str,
) -> Result<String, String> {
    let (bytes, fallback_ext) = match src {
        PageSrc::Url { url, referer } => {
            let bytes = http.get_bytes(url, referer.as_deref()).await?;
            (bytes, image_ext_from_url(url))
        }
        PageSrc::File(path) => {
            let bytes = tokio::fs::read(path).await.map_err(|e| e.to_string())?;
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("jpg")
                .to_ascii_lowercase();
            (bytes, normalize_image_ext(&ext))
        }
        PageSrc::Cbz { path, index } => {
            let path = path.clone();
            let index = *index;
            let bytes = tokio::task::spawn_blocking(move || {
                crate::cbz::CbzArchive::open(&path)
                    .and_then(|archive| archive.read_page(index))
                    .map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())??;
            (bytes, "jpg".to_string())
        }
    };
    if bytes.is_empty() {
        return Err("the page came back empty".to_string());
    }
    let ext = image_ext_from_bytes(&bytes).unwrap_or(fallback_ext);
    let dir = store::screenshots_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| e.to_string())?;
    let path = dir.join(format!("{base}.{ext}"));
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| e.to_string())?;
    Ok(store::relative_to_root(&path))
}

fn image_ext_from_url(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = path
        .rsplit('.')
        .next()
        .unwrap_or("jpg")
        .to_ascii_lowercase();
    normalize_image_ext(&ext)
}

fn normalize_image_ext(ext: &str) -> String {
    match ext {
        "jpeg" | "jpg" => "jpg".to_string(),
        "png" | "webp" | "gif" => ext.to_string(),
        _ => "jpg".to_string(),
    }
}

fn image_ext_from_bytes(bytes: &[u8]) -> Option<String> {
    match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => Some("png".to_string()),
        Ok(image::ImageFormat::Jpeg) => Some("jpg".to_string()),
        Ok(image::ImageFormat::WebP) => Some("webp".to_string()),
        Ok(image::ImageFormat::Gif) => Some("gif".to_string()),
        _ => None,
    }
}

fn url_port(url: &str) -> Result<u16, ()> {
    let after_scheme = url.split("://").nth(1).unwrap_or(url);
    let host_port = after_scheme.split('/').next().unwrap_or(after_scheme);
    let port = host_port.rsplit(':').next().unwrap_or("");
    port.parse::<u16>().map_err(|_| ())
}

/// Parse the two download-range boxes. Reversed bounds are accepted and
/// normalised so "to 10 from 1" behaves the same as "1 to 10".
fn parse_chapter_range(from: &str, to: &str) -> Result<(f32, f32), String> {
    let from: f32 = from
        .trim()
        .parse()
        .map_err(|_| "enter a start chapter number".to_string())?;
    let to: f32 = to
        .trim()
        .parse()
        .map_err(|_| "enter an end chapter number".to_string())?;
    if !from.is_finite() || !to.is_finite() {
        return Err("chapter numbers must be finite".to_string());
    }
    Ok(if from <= to { (from, to) } else { (to, from) })
}

/// Chapter numbers are usually one-decimal floats, so tolerate rounding noise
/// at both ends of an inclusive range.
fn chapter_in_range(number: f32, lo: f32, hi: f32) -> bool {
    number.is_finite() && number >= lo - 0.0001 && number <= hi + 0.0001
}

/// Direction of a mouse-wheel step over the reader's Page # field.
///
/// The user's convention is intentional and opposite to a document scroller:
/// wheel **up** (positive egui scroll delta) goes to the **next** page, wheel
/// **down** goes to the previous page. Tiny noise/deadzone deltas do nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelPageAction {
    Next,
    Previous,
}

pub fn wheel_page_action(scroll_delta_y: f32) -> Option<WheelPageAction> {
    if !scroll_delta_y.is_finite() || scroll_delta_y.abs() < 0.5 {
        return None;
    }
    if scroll_delta_y > 0.0 {
        Some(WheelPageAction::Next)
    } else {
        Some(WheelPageAction::Previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapter_ref(id: i64, name: &str, number: f32) -> ChapterRef {
        ChapterRef {
            id,
            name: name.to_string(),
            url: format!("https://example.test/{id}"),
            number,
        }
    }

    #[test]
    fn chapter_navigation_order_is_ascending_for_any_source_order() {
        // MangaDex/APIs and downloaded rows come newest-first; some HTML sites
        // list oldest-first. Both must navigate 1 -> 2 -> 3 -> 4.5 -> 10.
        let mut newest_first = vec![
            chapter_ref(10, "Chapter 10", 10.0),
            chapter_ref(45, "Chapter 4.5", 4.5),
            chapter_ref(3, "Chapter 3", 3.0),
            chapter_ref(2, "Chapter 2", 2.0),
            chapter_ref(1, "Chapter 1", 1.0),
        ];
        let mut oldest_first = newest_first.clone();
        oldest_first.reverse();
        sort_chapter_refs(&mut newest_first);
        sort_chapter_refs(&mut oldest_first);
        let ids = |v: &[ChapterRef]| v.iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(&newest_first), vec![1, 2, 3, 45, 10]);
        assert_eq!(ids(&oldest_first), vec![1, 2, 3, 45, 10]);
        // Equal/unknown numbers keep their relative order (stable sort).
        let mut ties = vec![
            chapter_ref(2, "Oneshot B", 0.0),
            chapter_ref(1, "Oneshot A", 0.0),
        ];
        sort_chapter_refs(&mut ties);
        assert_eq!(ids(&ties), vec![2, 1]);
    }

    #[test]
    fn wheel_over_page_field_up_is_next_and_down_is_previous() {
        // egui raw_scroll_delta.y is positive when the wheel is rolled up.
        assert_eq!(wheel_page_action(50.0), Some(WheelPageAction::Next));
        assert_eq!(wheel_page_action(0.6), Some(WheelPageAction::Next));
        assert_eq!(wheel_page_action(-50.0), Some(WheelPageAction::Previous));
        assert_eq!(wheel_page_action(-0.6), Some(WheelPageAction::Previous));
        // Deadzone, zero and non-finite noise never turn a page.
        assert_eq!(wheel_page_action(0.0), None);
        assert_eq!(wheel_page_action(0.4), None);
        assert_eq!(wheel_page_action(-0.4), None);
        assert_eq!(wheel_page_action(f32::NAN), None);
        assert_eq!(wheel_page_action(f32::INFINITY), None);
    }

    #[test]
    fn download_range_accepts_reversed_boxes_and_ignores_rounding_noise() {
        assert_eq!(parse_chapter_range(" 1 ", "10"), Ok((1.0, 10.0)));
        assert_eq!(parse_chapter_range("10", "1.0"), Ok((1.0, 10.0)));
        assert_eq!(parse_chapter_range("-2.5", "4"), Ok((-2.5, 4.0)));
        assert!(parse_chapter_range("", "10").is_err());
        assert!(parse_chapter_range("1", "ten").is_err());
        assert!(parse_chapter_range("NaN", "10").is_err());
        assert!(parse_chapter_range("1", "inf").is_err());
        assert!(chapter_in_range(1.0, 1.0, 10.0));
        assert!(chapter_in_range(4.50001, 4.5, 10.0));
        assert!(chapter_in_range(10.0, 1.0, 10.0));
        assert!(!chapter_in_range(10.1, 1.0, 10.0));
        assert!(!chapter_in_range(f32::NAN, 1.0, 10.0));
    }

    #[test]
    fn marking_previous_chapters_uses_chapter_numbers_not_row_order() {
        // Source order (newest first) with a decimal and a gap.
        let entries = vec![(50, 50.0), (45, 4.5), (10, 10.0), (1, 1.0), (2, 2.0)];
        assert_eq!(
            previous_chapter_ids(&entries, 10),
            Some(vec![1, 2, 45])
        );
        // Reversing the display order gives the same previous chapters.
        let mut reversed = entries.clone();
        reversed.reverse();
        assert_eq!(
            previous_chapter_ids(&reversed, 10),
            Some(vec![1, 2, 45])
        );
        assert_eq!(previous_chapter_ids(&entries, 1), Some(vec![]));
        assert_eq!(previous_chapter_ids(&entries, 50), Some(vec![1, 2, 45, 10]));
        assert_eq!(previous_chapter_ids(&entries, 999), None);
    }
}
