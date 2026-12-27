// kalak — a fast native manga reader for the desktop.
//
// Rendering: wgpu (Vulkan/DX12/Metal) first, automatic OpenGL fallback.
// `KALAK_RENDERER=wgpu|gl` forces one.

// Release builds are GUI apps: no console window flashes next to the reader.
// The one CLI entry point (--selftest) attaches to the parent console itself.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod app;
mod catalogue;
mod challenge;
mod cbz;
mod download;
mod filedlg;
mod fonts;
mod images;
mod model;
mod native;
mod net;
mod page_cache;
mod reader;
mod server;
mod store;
mod tags;
mod theme;
mod ui;

use std::sync::atomic::{AtomicU8, Ordering};

static RENDERER: AtomicU8 = AtomicU8::new(0);

/// Human-readable name of the active renderer, for the settings pane.
pub fn renderer_name() -> &'static str {
    match RENDERER.load(Ordering::Relaxed) {
        1 => "wgpu",
        2 => "OpenGL (glow)",
        _ => "unknown",
    }
}

/// The kalak logo, embedded so the exe carries its own artwork.
pub const LOGO_PNG: &[u8] = include_bytes!("../assets/logo.png");

/// Window / taskbar icon, downscaled once from the embedded logo.
fn window_icon() -> std::sync::Arc<egui::IconData> {
    let fallback = egui::IconData {
        rgba: vec![255, 92, 69, 255],
        width: 1,
        height: 1,
    };
    let data = image::load_from_memory(LOGO_PNG)
        .map(|img| img.thumbnail(256, 256).to_rgba8())
        .map(|rgba| {
            let (w, h) = rgba.dimensions();
            egui::IconData {
                rgba: rgba.into_raw(),
                width: w,
                height: h,
            }
        })
        .unwrap_or(fallback);
    std::sync::Arc::new(data)
}

fn options(renderer: eframe::Renderer) -> eframe::NativeOptions {
    let icon = window_icon();
    eframe::NativeOptions {
        renderer,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 800.0])
            .with_min_inner_size([820.0, 560.0])
            .with_icon(icon)
            .with_title("kalak 2.2"),
        vsync: true,
        ..Default::default()
    }
}

/// `kalak --selftest`: exercise every built-in source and report pass/fail.
///
/// Listing -> chapters -> pages for one title per source. This is the fastest
/// way to validate scrapers on a machine that can reach the sites.
fn selftest() -> i32 {
    // The self-test is non-interactive: never open a browser window for a
    // Cloudflare/MangaDex check, just report the source as failing.
    std::env::set_var("KALAK_NO_BROWSER_CHECK", "1");
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("runtime: {e}");
            return 2;
        }
    };
    rt.block_on(async {
        let proxy = app::proxy_for("");
        println!("proxy: {}", if proxy.is_empty() { "(direct)" } else { &proxy });
        let http = native::NativeHttp::with_proxy(Some(&proxy));
        let filters: Vec<String> = std::env::args()
            .skip_while(|a| a != "--selftest")
            .skip(1)
            .map(|a| a.to_ascii_lowercase())
            .collect();
        // Retired/dead origins stay in the registry only to keep old library
        // ids stable; the self-test covers every active source.
        let selected: Vec<&native::SourceDef> = native::sources_for(true)
            .into_iter()
            .filter(|s| {
                filters.is_empty()
                    || filters.iter().any(|f| s.name.to_ascii_lowercase().contains(f))
            })
            .collect();
        let mut failures = 0usize;
        for src in &selected {
            print!("{:<18}", src.name);
            match native::listing(&http, src, native::Mode::Popular, 1, "").await {
                Ok(items) if !items.is_empty() => {
                    let first = items[0].clone();
                    match native::chapters(&http, src, &first.url).await {
                        Ok(chapters) if !chapters.is_empty() => {
                            let ch = chapters[0].clone();
                            match native::pages(&http, src, &ch.url).await {
                                Ok(pages) if !pages.is_empty() => {
                                    // Counts alone used to report gallery listings
                                    // and placeholder/ad responses as "working".
                                    // Fetch and decode a real cover and first page.
                                    let referer = selftest_referer(src);
                                    let cover = match items
                                        .iter()
                                        .find(|m| !m.thumbnail_url.is_empty())
                                    {
                                        Some(m) => {
                                            match http
                                                .get_bytes(&m.thumbnail_url, Some(&referer))
                                                .await
                                            {
                                                Ok(b) => images::decode(&b, 512).map(|i| {
                                                    format!("{}x{}", i.width(), i.height())
                                                }),
                                                Err(e) => Err(e),
                                            }
                                        }
                                        None => Err("no cover URL in listing".to_string()),
                                    };
                                    let page = match http.get_bytes(&pages[0], Some(&referer)).await
                                    {
                                        Ok(b) => images::decode(&b, 512).map(|i| {
                                            format!("{}x{}", i.width(), i.height())
                                        }),
                                        Err(e) => Err(e),
                                    };
                                    match (cover, page) {
                                        (Ok(cover_px), Ok(page_px)) => println!(
                                            "OK   {} titles · {} chapters · {} pages · cover {cover_px} · page {page_px}",
                                            items.len(),
                                            chapters.len(),
                                            pages.len()
                                        ),
                                        (cover, page) => {
                                            failures += 1;
                                            println!(
                                                "FAIL images: cover {:?} · page {:?}",
                                                summarize_image(cover),
                                                summarize_image(page)
                                            );
                                        }
                                    }
                                }
                                other => {
                                    failures += 1;
                                    println!("FAIL pages: {:?}", summarize(other));
                                }
                            }
                        }
                        other => {
                            failures += 1;
                            println!("FAIL chapters: {:?}", summarize(other));
                        }
                    }
                }
                other => {
                    failures += 1;
                    println!("FAIL listing: {:?}", summarize(other));
                }
            }
        }
        println!(
            "\n{} of {} sources OK",
            selected.len() - failures,
            selected.len()
        );
        if failures == 0 { 0 } else { 1 }
    })
}

/// Referer used to fetch page/cover bytes in the self-test. HTML theme sites
/// need a directory URL ending in `/`; API engines keep their exact base.
fn selftest_referer(src: &native::SourceDef) -> String {
    match src.kind {
        native::Kind::Madara(_) | native::Kind::Stream(_) | native::Kind::Nato(_) => {
            format!("{}/", src.base.trim().trim_end_matches('/'))
        }
        _ => src.base.trim().to_string(),
    }
}

fn summarize_image(r: Result<String, String>) -> String {
    match r {
        Ok(px) => format!("ok {px}"),
        Err(e) => e.chars().take(90).collect(),
    }
}

fn summarize<T>(r: Result<Vec<T>, String>) -> String {
    match r {
        Ok(v) if v.is_empty() => "empty result".to_string(),
        Ok(_) => "ok".to_string(),
        Err(e) => e.chars().take(90).collect(),
    }
}

/// A release build has no console of its own; attach it to the terminal that
/// launched `--selftest` (or create one when double-clicked).
#[cfg(windows)]
fn attach_console() {
    use std::os::windows::ffi::OsStrExt;

    type Handle = *mut core::ffi::c_void;
    const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const OPEN_EXISTING: u32 = 3;

    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
        fn AllocConsole() -> i32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut core::ffi::c_void,
            disposition: u32,
            flags: u32,
            template: Handle,
        ) -> Handle;
        fn SetStdHandle(which: u32, handle: Handle) -> i32;
        fn GetStdHandle(which: u32) -> Handle;
    }

    let conout: Vec<u16> = std::ffi::OsStr::new("CONOUT$")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: all pointers are valid, NUL-terminated buffers that outlive the
    // calls; handles are only installed as the process std handles.
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 && AllocConsole() == 0 {
            return;
        }
        // Keep inherited redirections (cmd `> file`, IDE pipes) working: only
        // install CONOUT$ when there is no usable std handle at all.
        let valid = |h: Handle| !(h.is_null() || h as isize == -1);
        let out_handle = GetStdHandle(STD_OUTPUT_HANDLE);
        let err_handle = GetStdHandle(STD_ERROR_HANDLE);
        if !valid(out_handle) && !valid(err_handle) {
            let handle = CreateFileW(
                conout.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if valid(handle) {
                SetStdHandle(STD_OUTPUT_HANDLE, handle);
                SetStdHandle(STD_ERROR_HANDLE, handle);
            }
        }
    }
}

fn main() -> eframe::Result<()> {
    if std::env::args().any(|a| a == "--selftest") {
        #[cfg(windows)]
        attach_console();
        std::process::exit(selftest());
    }
    // `kalak --challenge <url>` opens the browser-check window on its own; used
    // to validate the hand-off without starting the UI.
    if let Some(pos) = std::env::args().position(|a| a == "--challenge") {
        #[cfg(windows)]
        attach_console();
        let url = std::env::args().nth(pos + 1).unwrap_or_default();
        if url.is_empty() {
            eprintln!("usage: kalak --challenge <url>");
            return Ok(());
        }
        match challenge::authorize_blocking(&url, native::USER_AGENT, &app::proxy_for("")) {
            Ok(keep) => {
                println!(
                    "browser check cleared; {}",
                    if keep {
                        "keeping the browser open as a transport"
                    } else {
                        "cookies stored in state/cookies.json"
                    }
                );
                if keep {
                    match challenge::browser_fetch_text(&url) {
                        Some(Ok(body)) => {
                            println!(
                                "browser transport fetched {} bytes (still a challenge: {})",
                                body.len(),
                                challenge::looks_like_challenge(&body)
                            );
                            let text = String::from_utf8_lossy(&body);
                            let image = text
                                .split(['"', '\''])
                                .find(|part| {
                                    part.starts_with("http")
                                        && (part.contains(".jpg")
                                            || part.contains(".jpeg")
                                            || part.contains(".png")
                                            || part.contains(".webp"))
                                });
                            if let Some(image) = image {
                                match challenge::browser_fetch_bytes(image) {
                                    Some(Ok(bytes)) => println!(
                                        "browser image transport fetched {} bytes from {}",
                                        bytes.len(),
                                        image
                                    ),
                                    Some(Err(e)) => println!("browser image transport failed: {e}"),
                                    None => println!("no browser image transport available"),
                                }
                            }
                        }
                        Some(Err(e)) => println!("browser transport failed: {e}"),
                        None => println!("no browser transport available"),
                    }
                }
            }
            Err(e) => {
                eprintln!("browser check failed: {e}");
                std::process::exit(1);
            }
        }
        challenge::close_all();
        return Ok(());
    }
    app::init_runtime();
    std::fs::create_dir_all(store::thumbs_dir()).ok();

    let pref = std::env::var("KALAK_RENDERER")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let force_gl = matches!(pref.as_str(), "gl" | "glow" | "opengl");
    let force_wgpu = matches!(pref.as_str(), "wgpu" | "vulkan" | "dx12");

    if !force_gl {
        RENDERER.store(1, Ordering::Relaxed);
        let res = eframe::run_native(
            "kalak",
            options(eframe::Renderer::Wgpu),
            Box::new(|cc| Ok(Box::new(app::Kalak::new(cc)))),
        );
        match res {
            Ok(()) => return Ok(()),
            Err(e) => {
                if force_wgpu {
                    return Err(e);
                }
                        eprintln!("[kalak] wgpu unavailable ({e}); falling back to OpenGL");
            }
        }
    }

    RENDERER.store(2, Ordering::Relaxed);
    eframe::run_native(
        "kalak",
        options(eframe::Renderer::Glow),
        Box::new(|cc| Ok(Box::new(app::Kalak::new(cc)))),
    )
}
