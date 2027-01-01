# kalak

A fast, native desktop manga reader written in Rust by **SmileM8**. Built with
egui/eframe on wgpu with an automatic OpenGL fallback, kalak combines built-in
source engines, a searchable library, offline downloads, persistent page caching
and a responsive reader in one native application — no JVM, no browser server
and no extensions.

> **Project status:** source-only for now. There is no release, prebuilt binary
> or bundled reading content in this repository. Build from source below.

## Highlights

- **Built-in sources** — HTML theme engines, JSON API clients and dedicated
  native adapters cover a broad set of manga sites. The popular-source update
  adds MANGA Plus by SHUEISHA, Webtoons.com, Asura Scans, Flame Comics,
  MangaDot, MangaK and TCB Scans. Adult sources stay hidden until you turn on
  the **NSFW 18+** button in the Browse source list or the Sources tab.
- **Per-source On / Off controls** — every built-in source has its own switch
  in the **Sources** tab. Only sources that are On appear in Browse. Choices
  are saved immediately in `config.json`; turning a source Off does not remove
  your saved library, downloads, reading progress or history.
- **Polished reading experience** — animated loading screens with real download
  progress, decode status, retry cards, stable zoom, page scrubbing and a fast
  chapter jump rail.
- **Offline library and groups** — favourite series, download chapters or a
  chapter range straight from Browse, import CBZ/ZIP archives, or scan image
  folders in place. Adding a manga to a group favorites it automatically, so
  grouped titles are always visible in Offline.
- **Download controls** — pause or stop each download from its own row, or use
  **Pause all**, **Resume all** and **Stop all** in the Downloads tab. Paused
  and stopped downloads keep their completed pages and continue from there when
  resumed or retried. A paused request frees its slot for the next queued one.
- **Chapter tracking** — read chapters are dimmed and show their saved page.
  Right-click any chapter and choose **Mark previous chapters as read** to gray
  out everything before it; **Reset grayed chapters** clears those manual marks
  without touching real reading positions. **First chapter first** flips the
  chapter list and returns to the top, and becomes **Reset order** while flipped.
- **Persistent page cache** — pages read online are cached on disk and reused
  when reopening a chapter or downloading it later. A fully read chapter
  downloads from its cache without fetching the images again.
- **Never lose your place** — each chapter stores its own last page. Reopening
  resumes there, with proportional remapping if a chapter's page count changes.
- **Responsive chapter overview** — the overview, tags and description stay
  inside a bounded height budget so chapters remain visible and usable on any
  window size or resolution.
- **Tag tools** — polished, consistently cased tag pills with live,
  case-insensitive multi-word tag search and filtering.
- **Source groups** — create your own groups, assign built-in sources and filter
  the source list; stored independently from your library groups.
- **Themes and customisation** — built-in dark theme, editable colour themes,
  card sizes, list/grid views and reader zoom settings.

## Reader controls

| Action | Control |
|---|---|
| Turn pages | Left/right page thirds, `←` / `→`, `Space`, or Prev/Next |
| Jump to a page | Type a page number in the Page box and press Enter or Go |
| Turn pages with the wheel | Hover the Page box: wheel **up** = next page, wheel **down** = previous page |
| Zoom / pan | Wheel or pinch to zoom, drag to pan, double-click to toggle zoom |
| Fit mode | Fit page (default) or Fit width; zoom and fit are remembered |
| Page scrubber | Click the **middle third of the page** to toggle it; drag the bar/thumb to scrub. Only the bar can start a drag, pointer capture continues even off the bar, and it fades after 2 idle seconds |
| Fast chapter jump | Rest the pointer at the bottom edge of the reader, scroll down in the lower area, or press `Chapters`; drag/click the rail to jump with a live preview |
| Close chapter | `Close` or `Esc` — your page is saved automatically |

Chapters are read in ascending chapter-number order regardless of how a source
lists them. History is recorded only after a chapter's pages load successfully.

## Sources and content

kalak is a client only. It does **not** contain, host or bundle any manga,
gallery pages, covers, books or third-party reading content. Images are fetched
directly from the third-party sites you choose to browse and are stored only in
your local cache/download folders.

Source sites change frequently. If a source changes its markup, blocks plain
HTTP clients or shuts down, kalak reports the failure; availability depends on
your network, region and the upstream site. Run the live diagnostic to see what
is reachable from your connection:

```powershell
cargo run --release -- --selftest
cargo run --release -- --selftest manga nato   # filter by name fragments
```

`--selftest` lists titles, chapter count, page count and decoded cover/page
dimensions. It is non-interactive and never opens a browser window.

The dedicated Keiyoushi-inspired adapters can also be audited across Popular,
Latest, Search, details, chapters, pages and decoded images with:

```powershell
cargo test live_popular_sources_full_flow -- --ignored --nocapture
```

Every built-in source is listed in the **Sources** tab with an **On / Off**
switch. Turned-off sources are hidden from the Browse sidebar and its group
counts, and are not selected when you open the app. Adult sources start off for
new and existing installations; press the **NSFW 18+** toggle in the Browse
source list or Sources tab to show them. A source that is On also follows your
source-group filter. TCB Scans has no Latest feed, so that tab is disabled while
it is selected; the other additions support Popular, Latest and Search.

Some bundled sources are intended for adults (18+). You are responsible for
following the laws, age requirements and terms of service that apply where you
use the program. Only access content you are entitled to view.

## Build from source

**Requirements:** Rust 1.80 or newer with Cargo, a C/C++ build toolchain for
native dependencies, and network access to crates.io the first time dependencies
are fetched. Windows and Linux are supported. On Linux, install pkg-config
and the X11/Wayland development headers first. Linux HTTPS uses Rustls, so
OpenSSL development packages are not required. File pickers use the XDG desktop
portal (with a `zenity` fallback), normally provided by the desktop environment:

```bash
sudo apt-get install pkg-config libx11-dev libxcursor-dev \
  libxi-dev libxrandr-dev libxkbcommon-dev libwayland-dev libgl1-mesa-dev
```

Build and run on either platform:

```powershell
git clone https://github.com/SmileM8/kalak.git
cd kalak
cargo build --release
cargo test
```

The optimized executable is written to `target\release\kalak.exe` on Windows or
`target/release/kalak` on Linux. Dependencies are pinned by `Cargo.lock`; no
vendored third-party source is stored in this repository.

`.cargo/config.toml` enables static linking of the MSVC C runtime for
`x86_64-pc-windows-msvc`, producing a self-contained executable. `build.rs`
embeds the application icon when the Windows SDK resource compiler is present;
without it the build still succeeds without an embedded file icon.

## Where kalak stores data

Everything is kept beside the executable by default, or under the directory in
the `KALAK_HOME` environment variable when set:

```text
config.json                    settings, per-source On/Off choices and source groups
state/library.json             favourites, downloads, groups and chapter snapshots
state/history.json             last opened chapter per manga
state/progress.json            per-chapter reading positions (max 500 entries)
state/read_marks.json          chapters manually grayed from the context menu
state/themes.json              saved colour themes
state/cookies.json             optional browser-check cookies (never committed)
cache/thumbs/                  cover thumbnails
cache/pages/                   validated online page cache (2 GiB default budget)
library/                       downloaded chapters and imported CBZ files
screenshots/                   pages saved with "Save page"
```

These runtime files, the local build directory and any downloaded books are
ignored by Git. Nothing is uploaded by kalak; there is no telemetry or account
system.

## Project layout

| Path | Purpose |
|---|---|
| `src/main.rs` | Entry point, renderer selection, `--selftest`, `--challenge` |
| `src/app.rs` | Application state, async orchestration, reading progress, downloads |
| `src/ui.rs` | Responsive egui interface, chapter overview, reader chrome |
| `src/reader.rs` | Loading overlays, progress spinner, page scrubber, chapter rail |
| `src/tags.rs` | Tag casing, normalisation and live search |
| `src/native/` | Built-in source registry, HTTP transport, HTML/theme engines, JSON APIs, bespoke popular-source adapters |
| `src/store.rs` | Settings, library, history, themes, reading progress, manual read marks and source groups |
| `src/images.rs` | GPU texture cache, decode bounds and loading status |
| `src/page_cache.rs` | Persistent validated page cache |
| `src/download.rs` | Resumable validated downloads, cache reuse and pause/cancel signals |
| `src/cbz.rs` | ZIP/CBZ reader and writer |
| `src/net.rs`, `src/challenge.rs` | Network helpers and optional interactive browser-check fallback |
| `src/theme.rs`, `src/fonts.rs` | Themes and system CJK font fallback |
| `assets/` | Logo, icon and their pure-Python generators |

## Notes

- CBZ writing uses stored ZIP entries because images are already compressed;
  reading supports stored and deflated archives.
- Very tall images are downscaled to fit GPU texture limits (maximum side
  8192 px) while preserving aspect ratio.
- The legacy backend modules retained in `src/` exist only for state-file
  compatibility; the native engine is always used.

## License

Copyright (c) 2026 **SmileM8**. All rights not expressly granted are reserved.

kalak is source-available under the **PolyForm Noncommercial License 1.0.0**
([canonical text](https://polyformproject.org/licenses/noncommercial/1.0.0),
included in [LICENSE](LICENSE), with the copyright notice in [NOTICE](NOTICE)). You may use, study, modify and share the
software for noncommercial purposes under those terms.

**Commercial use is not permitted.** You may not sell kalak, charge for access
to it, bundle it into a paid product or service, or otherwise use it for a
commercial purpose without prior written permission from SmileM8. The copyright
holder retains all commercial rights to the software.
