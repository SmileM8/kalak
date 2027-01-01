//! All drawing code. Business logic lives in `app.rs`; this module only reads
//! state and calls `Kalak` methods on user input.

use crate::app::{ConfirmAction, DlState, Kalak, Tab};
use crate::api::BrowseKind;
use crate::model::{Chapter, Manga, Source};
use crate::store::LibraryEntry;
use egui::{Align, Color32, CornerRadius, Layout, Rect, RichText, Sense, Vec2};

fn bg() -> Color32 {
    crate::theme::active().bg
}
fn panel() -> Color32 {
    crate::theme::active().panel
}
fn card() -> Color32 {
    crate::theme::active().card
}
fn card_hover() -> Color32 {
    crate::theme::active().card_hover
}
fn text() -> Color32 {
    crate::theme::active().text
}
fn muted_c() -> Color32 {
    crate::theme::active().muted
}
fn accent() -> Color32 {
    crate::theme::active().accent
}
fn ok() -> Color32 {
    crate::theme::active().ok
}
fn warn() -> Color32 {
    crate::theme::active().warn
}
fn viewer_bg() -> Color32 {
    crate::theme::active().viewer_bg
}

pub fn install_theme(ctx: &egui::Context) {
    let t = crate::theme::active();
    crate::theme::apply_to_ctx(ctx, &t);
}

fn heading(label: &str, size: f32) -> RichText {
    RichText::new(label).size(size).strong().color(text())
}

fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).size(12.0).color(muted_c())
}

fn card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(card())
        .corner_radius(CornerRadius::same(7))
        .inner_margin(egui::Margin::symmetric(9, 7))
}

/// Rounded, high-contrast tag pill used by the Browse tag wall and the detail
/// header. Display casing is produced by `tags::display_tag`.
fn tag_chip(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let fill = if active { accent() } else { card() };
    let ink = if active {
        Color32::from_rgb(20, 14, 14)
    } else {
        text()
    };
    let border = if active {
        accent()
    } else {
        Color32::from_rgb(52, 52, 68)
    };
    let button = egui::Button::new(RichText::new(label).size(11.5).strong().color(ink))
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(11))
        .min_size(Vec2::new(0.0, 22.0));
    ui.add(button)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn draw(app: &mut Kalak, ctx: &egui::Context) {
    if app.viewer.is_some() {
        viewer(app, ctx);
        confirm_dialog(app, ctx);
        toasts(app, ctx);
        return;
    }

    top_bar(app, ctx);
    if app.tab == Tab::Browse && app.detail.is_none() && !app.store.cfg.sidebar_collapsed {
        source_panel(app, ctx);
    }

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(bg()).inner_margin(egui::Margin::same(14)))
        .show(ctx, |ui| {
            match app.tab {
                Tab::Browse => {
                    if app.detail.is_some() {
                        detail(app, ui);
                    } else {
                        browse(app, ui);
                    }
                }
                Tab::Extensions => extensions(app, ui),
                Tab::Library => {
                    if app.offline_open.is_some() {
                        offline_detail(app, ui);
                    } else {
                        library(app, ui);
                    }
                }
                Tab::Downloads => downloads(app, ui),
                Tab::History => history(app, ui),
                Tab::Settings => settings(app, ui),
            }
        });

    confirm_dialog(app, ctx);
    toasts(app, ctx);
}

/// Modal confirmation for destructive actions (deleting an offline manga).
fn confirm_dialog(app: &mut Kalak, ctx: &egui::Context) {
    let Some(confirm) = app.confirm.clone() else {
        return;
    };
    let mut decided: Option<bool> = None;
    egui::Window::new(confirm.title)
        .id(egui::Id::new("kalak-confirm"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .max_width(430.0)
        .show(ctx, |ui| {
            ui.label(
                RichText::new(&confirm.body)
                    .size(12.5)
                    .color(text()),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let delete_label = match &confirm.action {
                    ConfirmAction::RemoveLibrary { keep_files, .. } => {
                        if *keep_files {
                            "Remove from library"
                        } else {
                            "Delete permanently"
                        }
                    }
                    ConfirmAction::DeleteDownload { .. } => "Delete chapter",
                };
                if ui.button(delete_label).clicked() {
                    decided = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    decided = Some(false);
                }
            });
        });
    match decided {
        Some(true) => app.confirm_yes(),
        Some(false) => app.confirm_no(),
        None => {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                app.confirm_no();
            }
        }
    }
}

// ---------------------------------------------------------------------- chrome

fn logo_texture(app: &mut Kalak, ctx: &egui::Context) -> Option<egui::TextureHandle> {
    if app.logo.is_none() {
        if let Ok(img) = image::load_from_memory(crate::LOGO_PNG) {
            let rgba = img.thumbnail(128, 128).to_rgba8();
            let (w, h) = rgba.dimensions();
            app.logo = Some(ctx.load_texture(
                "kalak-logo",
                egui::ColorImage::from_rgba_unmultiplied(
                    [w as usize, h as usize],
                    rgba.as_raw(),
                ),
                egui::TextureOptions::LINEAR,
            ));
        }
    }
    app.logo.clone()
}

fn top_bar(app: &mut Kalak, ctx: &egui::Context) {
    egui::TopBottomPanel::top("top")
        .frame(
            egui::Frame::NONE
                .fill(panel())
                .inner_margin(egui::Margin::symmetric(14, 7)),
        )
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if app.tab == Tab::Browse {
                    let collapsed = app.store.cfg.sidebar_collapsed;
                    let label = if collapsed {
                        "Show sources »"
                    } else {
                        "« Hide sources"
                    };
                    let btn = egui::Button::new(RichText::new(label).size(11.5).color(muted_c()));
                    if ui
                        .add(btn)
                        .on_hover_text("Collapse or expand the left sources panel")
                        .clicked()
                    {
                        app.toggle_sidebar();
                    }
                    ui.add_space(6.0);
                }
                if let Some(tex) = logo_texture(app, ctx) {
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        tex.id(),
                        Vec2::splat(24.0),
                    )));
                }
                ui.label(RichText::new("kalak").size(19.0).strong().color(text()));
                ui.add_space(2.0);
                ui.label(
                    RichText::new(concat!("v", env!("CARGO_PKG_VERSION"), " · manga reader"))
                        .size(10.5)
                        .color(muted_c()),
                );
                ui.add_space(16.0);

                for (tab, label) in [
                    (Tab::Browse, "Browse"),
                    (Tab::Extensions, "Sources"),
                    (Tab::Library, "Offline"),
                    (Tab::Downloads, "Downloads"),
                    (Tab::Settings, "Settings"),
                    (Tab::History, "History"),
                ] {
                    let selected = app.tab == tab;
                    let label = RichText::new(label)
                        .size(13.5)
                        .color(if selected { accent() } else { muted_c() });
                    let resp = ui.selectable_label(selected, label);
                    if selected {
                        ui.painter().rect_filled(
                            Rect::from_min_size(
                                egui::pos2(resp.rect.left(), resp.rect.bottom() - 1.0),
                                Vec2::new(resp.rect.width(), 2.0),
                            ),
                            CornerRadius::same(1),
                            accent(),
                        );
                    }
                    if resp.clicked() {
                        app.tab = tab;
                        if tab == Tab::Browse
                            && app.detail.is_some()
                            && app.chapters.is_empty()
                            && !app.chapters_loading
                        {
                            app.refresh_detail();
                        }
                        if tab == Tab::Extensions && app.catalogue.is_empty() {
                            app.sync_catalogue(true);
                        }
                    }
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(host) = crate::challenge::active_host() {
                        ui.label(
                            RichText::new(format!("browser check: {host}"))
                                .size(11.5)
                                .color(accent()),
                        );
                    } else if let Some(host) = crate::challenge::session_host() {
                        ui.label(
                            RichText::new(format!("browser: {host}"))
                                .size(11.0)
                                .color(ok()),
                        );
                    }
                });
            });
        });
}

/// "All" + one chip per user-defined source group. Clicking the active chip
/// returns to all sources. Groups with no visible (NSFW-filtered) members show
/// a zero count and an empty-state hint.
fn source_group_chips(app: &mut Kalak, ui: &mut egui::Ui) {
    let groups: Vec<String> = app
        .source_groups()
        .iter()
        .map(|g| g.name.clone())
        .collect();
    let all = app.native_sources().len();
    let counts: Vec<usize> = groups
        .iter()
        .map(|g| {
            app.native_sources()
                .into_iter()
                .filter(|s| {
                    app.source_groups()
                        .iter()
                        .find(|x| x.name.eq_ignore_ascii_case(g))
                        .map(|x| x.sources.iter().any(|n| n == s.name))
                        .unwrap_or(false)
                })
                .count()
        })
        .collect();
    ui.horizontal_wrapped(|ui| {
        if ui
            .selectable_label(
                app.source_group_filter.is_none(),
                RichText::new(format!("All ({all})")).size(11.5),
            )
            .clicked()
        {
            app.set_source_group_filter(None);
        }
        for (name, count) in groups.iter().zip(counts.iter()) {
            let active = app
                .source_group_filter
                .as_deref()
                .map(|f| f.eq_ignore_ascii_case(name))
                .unwrap_or(false);
            let label = RichText::new(format!("{} ({count})", truncate(name, 20)))
                .size(11.5)
                .color(if active { accent() } else { text() });
            if ui.selectable_label(active, label).clicked() {
                if active {
                    app.set_source_group_filter(None);
                } else {
                    app.set_source_group_filter(Some(name.clone()));
                }
            }
        }
    });
}

/// Inline "+ New group" editor plus a delete action for the active group.
fn source_group_editor(app: &mut Kalak, ui: &mut egui::Ui) {
    ui.horizontal_wrapped(|ui| {
        if app.show_new_source_group {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut app.new_source_group_name)
                    .hint_text("group name")
                    .desired_width(130.0)
                    .char_limit(40),
            );
            let submit = (resp.has_focus() || resp.lost_focus())
                && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.small_button("Add").clicked() || submit {
                app.create_source_group();
            }
            if ui.small_button("Cancel").clicked() {
                app.show_new_source_group = false;
                app.new_source_group_name.clear();
            }
        } else if ui
            .small_button("+ New group")
            .on_hover_text("Create a group for the built-in sources")
            .clicked()
        {
            app.show_new_source_group = true;
        }
        let active_name = app.active_source_group().map(|g| g.name.clone());
        if let Some(name) = active_name {
            if ui
                .small_button("Remove group")
                .on_hover_text("Remove this group only — its sources stay available")
                .clicked()
            {
                app.delete_source_group(&name);
            }
        }
    });
}

fn source_panel(app: &mut Kalak, ctx: &egui::Context) {
    egui::SidePanel::left("sources")
        .resizable(true)
        .default_width(272.0)
        .width_range(210.0..=430.0)
        .frame(
            egui::Frame::NONE
                .fill(panel())
                .inner_margin(egui::Margin::same(10)),
        )
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(heading("Sources", 15.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut nsfw = app.store.cfg.nsfw_sources;
                    if ui
                        .toggle_value(&mut nsfw, "NSFW 18+")
                        .on_hover_text("Adult sources are hidden by default. Click to show or hide them.")
                        .changed()
                    {
                        app.set_nsfw_sources(nsfw);
                    }
                    ui.label(muted(app.engine.label()));
                });
            });
            ui.add_space(6.0);

            match app.engine {
                crate::app::EngineKind::Native => {
                    source_group_chips(app, ui);
                    ui.add_space(2.0);
                    source_group_editor(app, ui);
                    ui.add_space(4.0);
                    let list: Vec<(usize, &'static str, &'static str, bool, &'static str)> = app
                        .visible_native_sources()
                        .into_iter()
                        .map(|s| (s.id, s.name, s.lang, s.nsfw, s.status))
                        .collect();
                    if list.is_empty() {
                        let msg = match app.active_source_group() {
                            Some(g) => format!(
                                "No sources in “{}” are on. Add or turn on sources in the Sources tab.",
                                g.name
                            ),
                            None => "No sources are on. Open the Sources tab and turn one on to show it here.".to_string(),
                        };
                        ui.add_space(8.0);
                        ui.label(muted(msg));
                    }
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for (id, name, lang, nsfw, status) in list {
                                let selected = app.native_sel == Some(id);
                                let (rect, resp) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 34.0),
                                    Sense::click(),
                                );
                                let bg = if selected {
                                    Color32::from_rgb(48, 32, 30)
                                } else if resp.hovered() {
                                    card()
                                } else {
                                    panel()
                                };
                                ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
                                ui.painter().circle_filled(
                                    egui::pos2(rect.left() + 8.0, rect.center().y),
                                    3.0,
                                    if status == "verified" { ok() } else { muted_c() },
                                );
                                ui.painter().text(
                                    egui::pos2(rect.left() + 17.0, rect.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    truncate(name, 24),
                                    egui::FontId::proportional(13.0),
                                    if selected { accent() } else { text() },
                                );
                                if nsfw {
                                    ui.painter().text(
                                        egui::pos2(rect.right() - 38.0, rect.center().y),
                                        egui::Align2::RIGHT_CENTER,
                                        "18+",
                                        egui::FontId::proportional(9.5),
                                        warn(),
                                    );
                                }
                                ui.painter().text(
                                    egui::pos2(rect.right() - 8.0, rect.center().y),
                                    egui::Align2::RIGHT_CENTER,
                                    lang.to_uppercase(),
                                    egui::FontId::proportional(9.5),
                                    muted_c(),
                                );
                                if resp.clicked() {
                                    app.select_native(id);
                                }
                                let groups: Vec<String> = app
                                    .source_groups()
                                    .iter()
                                    .map(|g| g.name.clone())
                                    .collect();
                                let memberships: Vec<(String, bool)> = groups
                                    .iter()
                                    .map(|g| {
                                        let on = app
                                            .source_groups()
                                            .iter()
                                            .find(|x| x.name.eq_ignore_ascii_case(g))
                                            .map(|x| x.sources.iter().any(|n| n == name))
                                            .unwrap_or(false);
                                        (g.clone(), on)
                                    })
                                    .collect();
                                resp.context_menu(|ui| {
                                    ui.label(
                                        RichText::new(format!("Group “{}”", truncate(name, 24)))
                                            .size(11.5)
                                            .color(accent()),
                                    );
                                    if memberships.is_empty() {
                                        ui.label(muted("No groups yet"));
                                    }
                                    for (group, mut on) in memberships.clone() {
                                        if ui.checkbox(&mut on, &group).changed() {
                                            app.set_source_group_membership(&group, name, on);
                                        }
                                    }
                                    ui.separator();
                                    if ui.button("New group…").clicked() {
                                        app.show_new_source_group = true;
                                        ui.close_menu();
                                    }
                                    ui.separator();
                                    if ui
                                        .button("Turn off — hide from Browse")
                                        .on_hover_text("You can turn it back on in the Sources tab")
                                        .clicked()
                                    {
                                        app.set_source_enabled(name, false);
                                        ui.close_menu();
                                    }
                                });
                            }
                            ui.add_space(8.0);
                            ui.label(muted(
                                "Right-click a source to add or remove it from your groups.",
                            ));
                            ui.label(muted(
                                "Turn each source on or off in the Sources tab. Built-in Rust scrapers — no extensions, no JVM.",
                            ));
                        });
                }
                crate::app::EngineKind::Suwayomi => {
                    if app.sources.is_empty() {
                        leave_hint(ui, app);
                        return;
                    }
                    let rows = app.sources.len();
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show_rows(ui, 40.0, rows, |ui, range| {
                            for i in range {
                                source_row(app, ui, i);
                            }
                        });
                }
            }
        });
}

/// Shown when the Suwayomi engine has no sources yet.
fn leave_hint(ui: &mut egui::Ui, app: &mut Kalak) {
    let installed = app.extensions.iter().filter(|e| e.is_installed).count();
    ui.add_space(8.0);
    ui.label(muted(format!("{installed} extensions installed")));
    ui.add_space(4.0);
    ui.label(RichText::new("No sources yet.").color(text()));
    ui.label(muted("Install an extension in Suwayomi, or switch engine in Settings."));
    ui.add_space(8.0);
    if ui.button("Open Extensions").clicked() {
        app.tab = Tab::Extensions;
        app.load_extensions();
    }
}

/// Sources tab for the native engine: every built-in source, including those
/// turned off, with its persisted On / Off control.
fn native_sources_view(app: &mut Kalak, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.label(heading("Built-in sources", 18.0));
        ui.add_space(6.0);
        let mut nsfw = app.store.cfg.nsfw_sources;
        if ui
            .toggle_value(&mut nsfw, "NSFW (18+)")
            .on_hover_text("Off by default. Click to reveal adult sources in Browse and below.")
            .changed()
        {
            app.set_nsfw_sources(nsfw);
        }
        let managed = app.managed_native_sources();
        let on = managed
            .iter()
            .filter(|s| app.source_enabled(s.name))
            .count();
        let off = managed.len().saturating_sub(on);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(muted(format!("{on} on · {off} off")));
        });
    });
    ui.add_space(4.0);
    ui.label(muted(
        "Each source has its own On / Off switch. Only sources that are On appear in Browse. Turning one Off keeps your saved library, downloads and history.",
    ));
    ui.label(muted(
        "kalak scrapes these sites directly in Rust — nothing to install, no JVM, no server.",
    ));
    ui.label(muted(
        "Verify every scraper on your network with:  kalak.exe --selftest",
    ));
    ui.add_space(6.0);

    // ---- user-defined source groups (persisted in config.json)
    ui.label(RichText::new("Source groups").size(13.0).strong().color(accent()));
    ui.label(muted(
        "Create your own groups, then add or remove any source with the Groups menu on a source (or right-click it in Browse).",
    ));
    ui.add_space(3.0);
    source_group_chips(app, ui);
    source_group_editor(app, ui);
    let active_group = app.active_source_group().map(|g| g.name.clone());
    if let Some(group) = active_group {
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(muted(format!(
                "Showing “{}”. Membership is editable per source below.",
                truncate(&group, 30)
            )));
            if app.managed_native_sources().iter().any(|s| {
                app.active_source_group()
                    .map(|g| !g.sources.iter().any(|n| n == s.name))
                    .unwrap_or(false)
            }) && ui
                .small_button("Add all shown")
                .on_hover_text("Add every source listed below, including ones that are Off, to this group")
                .clicked()
            {
                let names: Vec<&'static str> = app
                    .managed_native_sources()
                    .into_iter()
                    .map(|s| s.name)
                    .collect();
                for name in names {
                    app.set_source_group_membership(&group, name, true);
                }
            }
        });
    }
    ui.add_space(8.0);

    let managed = app.managed_native_sources();
    let list: Vec<(&'static str, &'static str, bool, &'static str, bool)> = managed
        .into_iter()
        .map(|s| {
            (
                s.name,
                s.lang,
                s.nsfw,
                s.status,
                app.source_enabled(s.name),
            )
        })
        .collect();
    if list.is_empty() {
        ui.add_space(12.0);
        ui.label(muted(
            "No sources match this group and NSFW filter. Switch to “All” or enable NSFW (18+) above.",
        ));
        return;
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (name, lang, nsfw, status, enabled) in list {
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let mut on = enabled;
                        let toggle_label = RichText::new(if enabled { "On" } else { "Off" })
                            .size(11.0)
                            .strong()
                            .color(if enabled { ok() } else { muted_c() });
                        if ui
                            .toggle_value(&mut on, toggle_label)
                            .on_hover_text(if enabled {
                                "On: this source appears in Browse. Click to hide it."
                            } else {
                                "Off: hidden from Browse. Click to show it again."
                            })
                            .changed()
                        {
                            app.set_source_enabled(name, on);
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(name)
                                    .size(13.0)
                                    .color(if enabled { text() } else { muted_c() }),
                            ),
                        );
                        if nsfw {
                            ui.label(RichText::new("18+").size(9.5).color(warn()));
                        }
                        ui.label(muted(lang.to_uppercase()));
                        let memberships: Vec<(String, bool)> = app
                            .source_groups()
                            .iter()
                            .map(|g| (g.name.clone(), g.sources.iter().any(|n| n == name)))
                            .collect();
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.menu_button("Groups", |ui| {
                                if memberships.is_empty() {
                                    ui.label(muted("No groups yet"));
                                }
                                for (group, mut on) in memberships.clone() {
                                    if ui.checkbox(&mut on, &group).changed() {
                                        app.set_source_group_membership(&group, name, on);
                                    }
                                }
                                ui.separator();
                                if ui.button("New group…").clicked() {
                                    app.show_new_source_group = true;
                                    ui.close_menu();
                                }
                            });
                            if status == "verified" {
                                ui.label(RichText::new("verified").size(10.0).color(ok()));
                            }
                        });
                    });
                });
                ui.add_space(2.0);
            }
        });
}

fn source_row(app: &mut Kalak, ui: &mut egui::Ui, index: usize) {
    let src: Source = app.sources[index].clone();
    let selected = app.selected_source == Some(src.id);
    let bg = if selected {
        Color32::from_rgb(48, 32, 30)
    } else {
        panel()
    };
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::click());
    let bg = if resp.hovered() && !selected { card() } else { bg };
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);

    let tex = app.thumb(&format!("src:{}", src.id), src.id, &src.icon_url);
    let mut x = rect.left() + 7.0;
    if let Some(tex) = tex {
        let side = 24.0;
        let r = Rect::from_min_size(
            egui::pos2(x, rect.center().y - side / 2.0),
            Vec2::splat(side),
        );
        ui.painter().image(
            tex.id(),
            r,
            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        x += side + 7.0;
    } else if src.icon_url.is_empty() {
        let r = Rect::from_center_size(rect.left_center() + Vec2::new(19.0, 0.0), Vec2::splat(24.0));
        ui.painter().circle_filled(r.center(), 11.0, Color32::from_rgb(44, 44, 58));
    }

    ui.painter().text(
        egui::pos2(x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        truncate(&src.name, 26),
        egui::FontId::proportional(13.0),
        if selected { accent() } else { text() },
    );
    ui.painter().text(
        egui::pos2(rect.right() - 7.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        src.lang.to_uppercase(),
        egui::FontId::proportional(10.0),
        muted_c(),
    );

    if resp.clicked() {
        app.select_source(src.id);
    }
}

// ---------------------------------------------------------------------- browse

fn browse(app: &mut Kalak, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        let latest_ok = if app.engine == crate::app::EngineKind::Native {
            app.native_current()
                .map(|s| s.supports_latest())
                .unwrap_or(true)
        } else {
            app.selected_source
                .and_then(|id| app.sources.iter().find(|s| s.id == id))
                .map(|s| s.supports_latest)
                .unwrap_or(true)
        };

        for (kind, label) in [
            (BrowseKind::Popular, "Popular"),
            (BrowseKind::Latest, "Latest"),
            (BrowseKind::Search, "Search"),
        ] {
            let active = app.browse_kind == kind;
            let enabled = kind != BrowseKind::Latest || latest_ok;
            if !enabled {
                ui.add_enabled(
                    false,
                    egui::Label::new(RichText::new(label).size(14.0).color(muted_c())),
                );
                continue;
            }
            if ui
                .selectable_label(
                    active,
                    RichText::new(label)
                        .size(14.0)
                        .color(if active { accent() } else { muted_c() }),
                )
                .clicked()
            {
                app.browse_kind = kind;
                app.browse(1);
            }
        }

        if app.browse_kind == BrowseKind::Search {
            ui.add_space(8.0);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut app.browse_query)
                    .hint_text("search this source…")
                    .desired_width(240.0),
            );
            let submit =
                (resp.has_focus() || resp.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if submit || ui.button("Go").clicked() {
                app.genre_filter = None;
                app.browse(1);
            }
        }

        ui.add_space(8.0);
        let name = app.current_source_name();
        let head_w = (ui.available_width() - 210.0).max(60.0);
        ui.add_sized(
            [head_w, 18.0],
            egui::Label::new(muted(if name.is_empty() {
                "no source".to_string()
            } else {
                name
            }))
            .truncate(),
        );
        if app.results_loading {
            ui.spinner();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut card_w = app.store.cfg.browse_card_size;
            if ui
                .add(
                    egui::Slider::new(&mut card_w, 96.0..=300.0)
                        .show_value(false)
                        .text("Card size"),
                )
                .changed()
            {
                app.set_browse_card_size(card_w);
            }
        });
    });

    let (tags, indices) = app.browse_tags();

    // Tag browser: compact toolbar plus a styled, searchable tag wall.
    ui.scope(|ui| {
        ui.spacing_mut().button_padding = Vec2::new(8.0, 3.0);
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
        ui.horizontal(|ui| {
            let open = app.tags_open;
            let label = if open { "Tags  −" } else { "Tags  +" };
            if ui
                .selectable_label(
                    open,
                    RichText::new(label)
                        .size(12.5)
                        .strong()
                        .color(if open { accent() } else { muted_c() }),
                )
                .on_hover_text("Browse and search every tag in the loaded results")
                .clicked()
            {
                app.tags_open = !open;
            }
            if open {
                let search = ui.add(
                    egui::TextEdit::singleline(&mut app.tag_query)
                        .hint_text("Search tags…")
                        .desired_width(190.0),
                );
                if search.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    app.tag_query.clear();
                }
                if !app.tag_query.trim().is_empty() && ui.small_button("Clear search").clicked() {
                    app.tag_query.clear();
                }
            }
            if let Some(active) = app.genre_filter.clone() {
                if ui
                    .small_button(format!("Clear “{}”", crate::tags::display_tag(&active)))
                    .on_hover_text("Show results from every tag again")
                    .clicked()
                {
                    app.genre_filter = None;
                }
            }
            let matched = crate::tags::filter_tags(&tags, &app.tag_query).len();
            let summary = if app.tags_open && !app.tag_query.trim().is_empty() {
                format!("{matched} of {} tags · {} titles", tags.len(), indices.len())
            } else {
                format!("{} titles · {} tags", indices.len(), tags.len())
            };
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(muted(summary));
            });
        });

        if app.tags_open {
            let matched = crate::tags::filter_tags(&tags, &app.tag_query);
            let shown: Vec<usize> = matched.into_iter().take(600).collect();
            egui::Frame::NONE
                .fill(panel())
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("tag-wall")
                        .max_height(118.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                            ui.horizontal_wrapped(|ui| {
                                if tag_chip(ui, "All", app.genre_filter.is_none()).clicked() {
                                    app.genre_filter = None;
                                }
                                for idx in &shown {
                                    let raw = &tags[*idx];
                                    let active = app
                                        .genre_filter
                                        .as_deref()
                                        .map(|f| crate::tags::same_tag(raw, f))
                                        .unwrap_or(false);
                                    let label = crate::tags::display_tag(raw);
                                    let resp = tag_chip(ui, &label, active)
                                        .on_hover_text(format!("{raw}\nClick to filter titles by this tag"));
                                    if resp.clicked() {
                                        app.genre_filter = if active {
                                            None
                                        } else {
                                            Some(raw.clone())
                                        };
                                    }
                                }
                                if shown.is_empty() {
                                    ui.label(muted(if tags.is_empty() {
                                        "Tags will appear once results finish loading."
                                    } else {
                                        "No tag matches that search. Try a shorter word."
                                    }));
                                }
                            });
                        });
                });
            ui.add_space(2.0);
        }
    });

    ui.add_space(6.0);

    let have_source = match app.engine {
        crate::app::EngineKind::Native => app.native_sel.is_some(),
        crate::app::EngineKind::Suwayomi => app.selected_source.is_some(),
    };
    if !have_source {
        if app.engine == crate::app::EngineKind::Native {
            ui.label(muted(
                "No sources are on. Open Sources and turn one on to show it in Browse.",
            ));
        } else {
            ui.label(muted("Pick a source on the left."));
        }
        return;
    }
    if app.results.is_empty() {
        if app.results_loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(muted("loading…"));
            });
        } else if app.browse_kind == BrowseKind::Search && app.browse_query.trim().is_empty() {
            ui.label(muted("Type a title and press Enter."));
        } else {
            ui.label(muted("Nothing here. Try Latest, another source, or search."));
        }
        return;
    }

    let footer_h = 42.0;
    let grid_h = (ui.available_height() - footer_h).max(120.0);
    ui.allocate_ui(Vec2::new(ui.available_width(), grid_h), |ui| {
        grid(app, ui, &indices);
    });

    ui.horizontal(|ui| {
        if app.results_loading {
            ui.spinner();
            ui.label(muted("loading more…"));
        } else if app.results_has_next {
            if ui.button("Load more").clicked() {
                app.load_more();
            }
        } else {
            ui.label(muted(format!("{} results", indices.len())));
        }
    });
}

/// Split a long title into two lines, preferring a space break.
fn two_lines(s: &str, per_line: usize) -> (String, String) {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= per_line {
        return (s.to_string(), String::new());
    }
    let mut cut = per_line;
    for (i, ch) in s.char_indices().take(per_line + 1) {
        if ch == ' ' {
            cut = s[..i].chars().count().max(1);
        }
    }
    let first: String = chars[..cut].iter().collect();
    let rest: String = chars[cut..].iter().collect();
    (first, truncate(rest.trim_start(), per_line))
}

/// Virtualised thumbnail grid: only visible rows are laid out, so a 1,700 item
/// source costs the same per frame as a 20 item one. The ScrollArea keeps a
/// stable id so returning from a manga restores the exact scroll position.
fn grid(app: &mut Kalak, ui: &mut egui::Ui, indices: &[usize]) {
    let card_w = app.store.cfg.browse_card_size.clamp(96.0, 300.0);
    let gap = 10.0;
    let avail = ui.available_width().max(card_w + gap);
    let cols = (((avail + gap) / (card_w + gap)).floor() as usize).max(1);
    let rows = indices.len().div_ceil(cols).max(1);
    let cover_h = card_w * 1.42;
    let card_h = cover_h + 52.0;

    egui::ScrollArea::vertical()
        .id_salt("browse-grid")
        .auto_shrink([false, false])
        .show_rows(ui, card_h + gap, rows, |ui, range| {
            // Infinite scroll: when the last visible rows are reached, pull the
            // next page (guarded by results_loading inside load_more).
            if range.end + 3 >= rows && app.results_has_next && !app.results_loading {
                app.load_more();
            }
            for row in range {
                ui.horizontal(|ui| {
                    for c in 0..cols {
                        let slot = row * cols + c;
                        let Some(&idx) = indices.get(slot) else {
                            break;
                        };
                        let m: Manga = app.results[idx].clone();
                        let tex = app.thumb(&m.key(), m.id, &m.thumbnail_url);
                        manga_card(ui, app, &m, tex.as_ref(), card_w, card_h, cover_h);
                    }
                });
                ui.add_space(gap);
            }
        });
}

fn manga_card(
    ui: &mut egui::Ui,
    app: &mut Kalak,
    m: &Manga,
    tex: Option<&egui::TextureHandle>,
    w: f32,
    h: f32,
    cover_h: f32,
) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let bg = if resp.hovered() { card_hover() } else { card() };
    ui.painter().rect_filled(rect, CornerRadius::same(8), bg);

    let cover = Rect::from_min_size(rect.min + Vec2::splat(5.0), Vec2::new(w - 10.0, cover_h));
    match tex {
        Some(t) => {
            ui.painter().image(
                t.id(),
                cover,
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        None => {
            paint_cover_state(ui, app, cover, &m.key(), &m.thumbnail_url);
        }
    }

    let per_line = ((w - 12.0) / 6.4).clamp(8.0, 40.0) as usize;
    let (line1, line2) = two_lines(&m.title, per_line);
    let title_size = if w >= 170.0 { 12.5 } else { 11.5 };
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, cover.bottom() + 5.0),
        egui::Align2::LEFT_TOP,
        line1,
        egui::FontId::proportional(title_size),
        text(),
    );
    if !line2.is_empty() {
        ui.painter().text(
            egui::pos2(rect.left() + 8.0, cover.bottom() + 19.0),
            egui::Align2::LEFT_TOP,
            line2,
            egui::FontId::proportional(title_size),
            text(),
        );
    }
    let sub = if m.status.is_empty() {
        m.genre
            .first()
            .map(|g| crate::tags::display_tag(g))
            .unwrap_or_default()
    } else {
        match m.genre.first() {
            Some(g) => format!("{} · {}", titlecase(&m.status), crate::tags::display_tag(g)),
            None => titlecase(&m.status),
        }
    };
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, cover.bottom() + 36.0),
        egui::Align2::LEFT_TOP,
        truncate(&sub, per_line + 4),
        egui::FontId::proportional(10.0),
        muted_c(),
    );

    if resp.clicked() {
        app.open_detail(m.clone());
    }
}

// ---------------------------------------------------------------------- detail

// -- detail layout budgets -------------------------------------------------

/// Space between the bounded overview and the chapters toolbar.
const OVERVIEW_GAP: f32 = 6.0;
/// Fixed height of the chapters toolbar (title, counts, overview toggle).
const CHAPTERS_HEADER_H: f32 = 30.0;
/// Height the chapter list keeps for itself whenever the overview is shown.
/// The overview only ever receives the height left over above this reserve,
/// so chapters can never be pushed out of the window.
const CHAPTERS_LIST_MIN: f32 = 148.0;
/// Natural height of the roomy overview (124x176 cover + padding).
const OVERVIEW_NORMAL_H: f32 = 188.0;
/// Tallest compact overview (80x112 cover + padding).
const OVERVIEW_COMPACT_MAX_H: f32 = 118.0;
/// Below this the overview becomes a slim, internally scrollable strip.
const OVERVIEW_MIN_H: f32 = 44.0;
/// The roomy side-by-side layout needs this much content width.
const OVERVIEW_NORMAL_MIN_W: f32 = 700.0;
/// Gap between chapter cards. Kept equal to the `show_rows` item spacing so
/// the virtualized pitch is exact.
const CHAPTER_ROW_GAP: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverviewMode {
    /// Cover 124x176, full metadata/tags/description column.
    Normal,
    /// Smaller cover that shrinks with the budget; tags and description scroll
    /// inside the bounded overview surface.
    Compact,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct OverviewPlan {
    mode: OverviewMode,
    height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverviewPref {
    /// Collapse only when the window is too short for an overview + usable list.
    Auto,
    /// The user explicitly asked to see the overview.
    Open,
    /// The user pinned the overview closed.
    Collapsed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DetailLayoutPlan {
    overview: Option<OverviewPlan>,
    /// Height left for the chapter list (chapters toolbar already subtracted).
    list_height: f32,
}

/// Decide how the remaining detail height is split between the overview and
/// the chapter list. The chapter list is always the priority: the overview is
/// capped at the space left after reserving [`CHAPTERS_LIST_MIN`], switches to
/// the compact cover when that space is small or the window is narrow, and is
/// hidden automatically once even a slim strip would eat into the list.
fn plan_detail(avail_w: f32, avail_h: f32, pref: OverviewPref) -> DetailLayoutPlan {
    let avail_w = avail_w.max(1.0);
    let avail_h = avail_h.max(0.0);
    let usable = avail_h - CHAPTERS_HEADER_H - CHAPTERS_LIST_MIN - OVERVIEW_GAP;
    let roomy = avail_w >= OVERVIEW_NORMAL_MIN_W && usable >= OVERVIEW_NORMAL_H;
    let compact = |height: f32| OverviewPlan {
        mode: OverviewMode::Compact,
        height,
    };
    let overview = match pref {
        OverviewPref::Collapsed => None,
        OverviewPref::Auto => {
            if usable < OVERVIEW_MIN_H {
                None
            } else if roomy {
                Some(OverviewPlan {
                    mode: OverviewMode::Normal,
                    height: OVERVIEW_NORMAL_H,
                })
            } else {
                Some(compact(usable.min(OVERVIEW_COMPACT_MAX_H)))
            }
        }
        OverviewPref::Open => {
            if roomy {
                Some(OverviewPlan {
                    mode: OverviewMode::Normal,
                    height: OVERVIEW_NORMAL_H,
                })
            } else if usable >= OVERVIEW_MIN_H {
                Some(compact(usable.min(OVERVIEW_COMPACT_MAX_H)))
            } else {
                // Explicit "Show overview" in a short window: keep a scrollable
                // strip as long as a useful list (>= 96px) still fits below it.
                let cap = (avail_h - CHAPTERS_HEADER_H - OVERVIEW_GAP - 96.0).max(0.0);
                let height = OVERVIEW_MIN_H.min(cap);
                if height >= 24.0 {
                    Some(compact(height))
                } else {
                    None
                }
            }
        }
    };
    let consumed = match overview {
        Some(p) => p.height + OVERVIEW_GAP + CHAPTERS_HEADER_H,
        None => CHAPTERS_HEADER_H,
    };
    DetailLayoutPlan {
        overview,
        list_height: (avail_h - consumed).max(0.0),
    }
}

fn detail(app: &mut Kalak, ui: &mut egui::Ui) {
    let Some(manga) = app.detail.clone() else {
        return;
    };
    let manga_key = manga.key();

    // Bounded header: a very long title truncates instead of pushing the
    // Refresh button off-screen. Laid out right-to-left so Refresh keeps its
    // natural width and the title only ever gets what is left.
    ui.horizontal(|ui| {
        if ui.button("Back").clicked() {
            app.detail = None;
            return;
        }
        ui.add_space(4.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Refresh chapters").clicked() {
                app.refresh_detail();
            }
            if app.chapters_loading {
                ui.spinner();
            }
            ui.add_space(2.0);
            let title_w = ui.available_width().max(0.0);
            if title_w > 4.0 {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add_sized(
                        [title_w, 24.0],
                        egui::Label::new(heading(&manga.title, 18.0)).truncate(),
                    )
                    .on_hover_ui(|ui| {
                        ui.set_max_width(360.0);
                        ui.label(RichText::new(&manga.title).size(12.5).color(text()));
                    });
                });
            }
        });
    });
    if app.detail.is_none() {
        return;
    }

    // From here on top-level vertical spacing is explicit so the height budget
    // in `plan_detail` maps 1:1 onto what is actually allocated.
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.add_space(4.0);

    let pref_id = ui.make_persistent_id(("detail-overview-pref", &manga_key));
    let pref = match ui.data_mut(|d| *d.get_temp_mut_or(pref_id, 0u8)) {
        1 => OverviewPref::Open,
        2 => OverviewPref::Collapsed,
        _ => OverviewPref::Auto,
    };
    let plan = plan_detail(ui.available_width(), ui.available_height(), pref);

    if let Some(overview) = plan.overview {
        overview_panel(app, ui, &manga, &manga_key, overview);
        ui.add_space(OVERVIEW_GAP);
    }

    // Persisted progress is keyed `manga_key|chapter:<id>`. Scan the bounded
    // store once to find the most recently read chapter of this manga.
    let progress_prefix = format!("{}|chapter:", manga_key.trim());
    let mut latest_progress_key: Option<String> = None;
    let mut latest_seen = i64::MIN;
    for (key, p) in &app.store.progress {
        if key.starts_with(&progress_prefix) {
            if p.updated_at >= latest_seen {
                latest_seen = p.updated_at;
                latest_progress_key = Some(key.clone());
            }
        }
    }
    // Count each current row once, whether it has real reading progress or a
    // manual gray-out mark. Old progress for removed chapters is ignored.
    let read_saved = app
        .chapters
        .iter()
        .filter(|ch| {
            let key = crate::store::chapter_progress_key(&manga_key, &ch.id.to_string());
            app.store.progress.contains_key(&key) || app.store.is_chapter_marked_read(&key)
        })
        .count();
    let manual_marks = app.store.manual_read_count(&manga_key);

    // Chapters toolbar: count, read count, loading state and the overview
    // toggle stay reachable at every height.
    let mut toggle_overview = false;
    let mut refresh_clicked = false;
    let mut toggle_order = false;
    let mut reset_marks = false;
    let reversed = app.store.cfg.chapters_reversed;
    let overview_shown = plan.overview.is_some();
    let total_chapters = app.chapters.len();
    let chapters_loading = app.chapters_loading;
    let header = ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), CHAPTERS_HEADER_H),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_height(CHAPTERS_HEADER_H);
            ui.label(heading("Chapters", 14.5));
            let narrow = ui.available_width() < 420.0;
            if narrow {
                ui.label(muted(format!("{total_chapters} ch")));
            } else {
                ui.label(muted(format!("{total_chapters} chapters")));
            }
            if read_saved > 0 && (!narrow || ui.available_width() > 130.0) {
                ui.label(muted(format!("· {read_saved} read")));
            }
            if chapters_loading {
                ui.spinner();
            }
            if total_chapters == 0 && !chapters_loading {
                if ui.small_button("Refresh chapters").clicked() {
                    refresh_clicked = true;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if manual_marks > 0
                    && ui
                        .small_button("Reset grayed chapters")
                        .on_hover_text(
                            "Clear chapters grayed with the context menu; saved reading positions stay",
                        )
                        .clicked()
                {
                    reset_marks = true;
                }
                let order_label = if reversed {
                    "Reset order"
                } else {
                    "First chapter first"
                };
                if ui
                    .small_button(order_label)
                    .on_hover_text(if reversed {
                        "Restore the normal chapter order"
                    } else {
                        "Flip the list so the first chapter is at the top"
                    })
                    .clicked()
                {
                    toggle_order = true;
                }
                let label = if overview_shown {
                    "Hide overview"
                } else {
                    "Show overview"
                };
                if ui.small_button(label).clicked() {
                    toggle_overview = true;
                }
            });
        },
    );
    let _ = header;
    if toggle_overview {
        // Clicking from Auto/Collapsed pins it open; clicking while shown pins
        // it closed. Stored as a plain u8 so it needs no app-state field.
        let next: u8 = if overview_shown { 2 } else { 1 };
        ui.data_mut(|d| d.insert_temp(pref_id, next));
    }
    if refresh_clicked {
        app.refresh_detail();
    }
    if toggle_order {
        app.set_chapters_reversed(!reversed);
    }
    if reset_marks {
        app.reset_read_marks(&manga_key);
    }

    let list_w = ui.available_width();
    let list_h = ui.available_height().max(0.0);
    if list_h <= 1.0 {
        return;
    }

    if app.chapters.is_empty() {
        ui.allocate_ui_with_layout(
            Vec2::new(list_w, list_h),
            Layout::top_down(Align::Center),
            |ui| {
                ui.add_space((list_h * 0.18).min(36.0));
                if chapters_loading {
                    ui.add_space(4.0);
                    ui.spinner();
                    ui.add_space(8.0);
                    ui.label(muted("Loading chapters…"));
                } else {
                    ui.label(RichText::new("No chapters yet").size(13.0).color(text()));
                    ui.add_space(4.0);
                    ui.label(muted(
                        "Press Refresh chapters to fetch the list from the source.",
                    ));
                }
            },
        );
        return;
    }

    let row_h = chapter_row_metrics(list_w).height;
    let action = ui
        .allocate_ui_with_layout(
            Vec2::new(list_w, list_h),
            Layout::top_down(Align::Min),
            |ui| {
                // Row cards are separated by exactly CHAPTER_ROW_GAP; `show_rows`
                // adds `item_spacing.y` between rows, so passing `row_h` here
                // gives every virtual row a pitch of row_h + gap that matches
                // the height the row actually paints.
                ui.spacing_mut().item_spacing = Vec2::new(0.0, CHAPTER_ROW_GAP);
                ui.set_clip_rect(ui.clip_rect().intersect(ui.max_rect()));
                let chapters: &[Chapter] = &app.chapters;
                let store = &app.store;
                let latest = latest_progress_key.as_deref();
                let count = chapters.len();
                egui::ScrollArea::vertical()
                    .id_salt(("chapter-list", reversed))
                    .auto_shrink([false, false])
                    .max_height(list_h)
                    .min_scrolled_height(0.0)
                    .min_scrolled_width(0.0)
                    .show_rows(ui, row_h, chapters.len(), |ui, range| {
                        let mut clicked: Option<ChapterAction> = None;
                        for i in range {
                            let ch = &chapters[if reversed { count - 1 - i } else { i }];
                            let progress_key = crate::store::chapter_progress_key(
                                &manga_key,
                                &ch.id.to_string(),
                            );
                            let progress = store.reading_progress(&progress_key);
                            let view = ChapterRowView {
                                chapter: ch,
                                downloaded: store.is_downloaded(&manga_key, ch.id),
                                progress,
                                marked_read: store.is_chapter_marked_read(&progress_key),
                                is_latest: progress.is_some()
                                    && latest == Some(progress_key.as_str()),
                            };
                            let row_action = chapter_row(ui, &view);
                            if clicked.is_none() {
                                clicked = row_action;
                            }
                        }
                        clicked
                    })
                    .inner
            },
        )
        .inner;

    if let Some(action) = action {
        // Only a clicked row clones a single chapter; the per-frame path never
        // copies the chapter vector or any manga entry.
        match action {
            ChapterAction::Read(ch) => app.read_chapter(&manga, &ch),
            ChapterAction::Download(ch) => app.download_chapter(&manga, &ch),
            ChapterAction::MarkPreviousRead(ch) => {
                let entries: Vec<(i64, f32)> = app
                    .chapters
                    .iter()
                    .map(|c| (c.id, c.chapter_number))
                    .collect();
                app.mark_previous_read(&manga_key, ch.id, &entries);
            }
            ChapterAction::DeleteDownload { chapter_id, name } => {
                app.ask_delete_download(manga_key.clone(), chapter_id, name)
            }
        }
    }
}

/// Fill hint for the range boxes: from the tenth-newest chapter through the
/// newest. Fewer than ten chapters simply selects the whole range.
fn latest_ten_range(numbers: &[f32]) -> Option<(f32, f32)> {
    let mut finite: Vec<f32> = numbers.iter().copied().filter(|n| n.is_finite()).collect();
    finite.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let newest = *finite.last()?;
    // Pick the tenth-newest chapter by position, not by subtracting 9 from
    // its number: chapter lists often have gaps, skipped numbers or decimals.
    let oldest = finite[finite.len().saturating_sub(10)];
    Some((oldest, newest))
}

/// Bounded overview: the outer scroll area never exceeds `plan.height`, so on
/// short or narrow windows the metadata scrolls inside the overview instead of
/// growing the page and pushing the chapter list off-screen.
fn overview_panel(
    app: &mut Kalak,
    ui: &mut egui::Ui,
    manga: &Manga,
    key: &str,
    plan: OverviewPlan,
) {
    let width = ui.available_width();
    let height = plan.height.max(1.0);
    let compact = plan.mode == OverviewMode::Compact;
    let cover_h = if compact {
        (height - 12.0).clamp(32.0, 112.0)
    } else {
        176.0
    };
    let cover_w = if compact {
        (cover_h * 0.72).max(24.0)
    } else {
        124.0
    };
    ui.allocate_ui_with_layout(
        Vec2::new(width, height),
        Layout::top_down(Align::Min),
        |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("detail-overview", key))
                .max_height(height)
                .min_scrolled_height(0.0)
                .min_scrolled_width(0.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Restore normal vertical rhythm inside the scroll surface.
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.set_width(ui.available_width());
                    ui.horizontal_top(|ui| {
                        // Cover column (shrinks in compact mode).
                        ui.vertical(|ui| {
                            ui.set_width(cover_w);
                            let tex = app.thumb(key, manga.id, &manga.thumbnail_url);
                            let (rect, _) = ui.allocate_exact_size(
                                Vec2::new(cover_w, cover_h),
                                Sense::hover(),
                            );
                            match tex {
                                Some(t) => {
                                    let img = egui::Image::new(
                                        egui::load::SizedTexture::new(t.id(), rect.size()),
                                    )
                                    .corner_radius(CornerRadius::same(if compact { 6 } else { 8 }))
                                    .fit_to_exact_size(rect.size());
                                    img.paint_at(ui, rect);
                                }
                                None => {
                                    paint_cover_state(
                                        ui,
                                        app,
                                        rect,
                                        key,
                                        &manga.thumbnail_url,
                                    );
                                }
                            }
                        });

                        ui.add_space(if compact { 2.0 } else { 6.0 });
                        ui.vertical(|ui| {
                            let right_w = ui.available_width().max(80.0);
                            ui.set_max_width(right_w);

                            let author = manga.author_line();
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(6.0, 2.0);
                                if !author.is_empty() {
                                    let shown = if compact {
                                        truncate(&author, 64)
                                    } else {
                                        truncate(&author, 110)
                                    };
                                    ui.label(
                                        RichText::new(shown)
                                            .size(if compact { 11.5 } else { 12.0 })
                                            .color(text()),
                                    );
                                }
                                if !manga.status.is_empty() {
                                    egui::Frame::NONE
                                        .fill(card())
                                        .corner_radius(CornerRadius::same(7))
                                        .inner_margin(egui::Margin::symmetric(6, 1))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(titlecase(&manga.status))
                                                    .size(10.0)
                                                    .strong()
                                                    .color(accent()),
                                            );
                                        });
                                }
                            });
                            ui.add_space(if compact { 2.0 } else { 3.0 });

                            // Wrapped so every action stays reachable at any width.
                            ui.scope(|ui| {
                                ui.spacing_mut().button_padding = Vec2::new(
                                    if compact { 7.0 } else { 9.0 },
                                    3.0,
                                );
                                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                                ui.horizontal_wrapped(|ui| {
                                    let fav = app.favorite_key(key) || manga.in_library;
                                    let fav_label = if fav { "In library" } else { "Favorite" };
                                    if ui.button(fav_label).clicked() {
                                        app.toggle_favorite(manga);
                                    }
                                    if ui.button("Download all").clicked() {
                                        app.download_all(manga);
                                    }
                                    let groups = app.store.cfg.groups.clone();
                                    let assigned = key.to_string();
                                    ui.menu_button("Groups", |ui| {
                                        if groups.is_empty() {
                                            ui.label(muted("no groups yet"));
                                            if ui.button("New group…").clicked() {
                                                app.show_new_group = true;
                                                app.tab = Tab::Library;
                                            }
                                        }
                                        for g in &groups {
                                            let on = app
                                                .store
                                                .library
                                                .get(&assigned)
                                                .map(|e| e.groups.iter().any(|x| x == g))
                                                .unwrap_or(false);
                                            let mut value = on;
                                            if ui.checkbox(&mut value, g).changed() {
                                                app.toggle_detail_group(g, value);
                                            }
                                        }
                                    });
                                    let downloaded = app
                                        .store
                                        .library
                                        .get(&assigned)
                                        .map(|e| e.chapters.len())
                                        .unwrap_or(0);
                                    if downloaded > 0 {
                                        ui.label(
                                            RichText::new(format!("{downloaded} offline"))
                                                .size(11.0)
                                                .color(ok()),
                                        );
                                    }
                                });
                            });

                            // Range downloads belong to the series, not to a
                            // saved library row. Keep them available here even
                            // before the user favorites anything.
                            ui.add_space(if compact { 2.0 } else { 4.0 });
                            let numbers: Vec<f32> = app
                                .chapters
                                .iter()
                                .map(|c| c.chapter_number)
                                .collect();
                            let can_range = !numbers.is_empty();
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                                ui.label(
                                    RichText::new("Download range")
                                        .size(if compact { 11.0 } else { 11.5 })
                                        .color(text()),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut app.range_from)
                                        .hint_text("from")
                                        .desired_width(48.0),
                                );
                                ui.label(muted("–"));
                                ui.add(
                                    egui::TextEdit::singleline(&mut app.range_to)
                                        .hint_text("to")
                                        .desired_width(48.0),
                                );
                                if ui
                                    .add_enabled(can_range, egui::Button::new("Download range"))
                                    .on_hover_text(
                                        "Download these chapters; the series is saved to Offline automatically",
                                    )
                                    .clicked()
                                {
                                    app.download_range_browsing(manga);
                                }
                                if ui
                                    .add_enabled(can_range, egui::Button::new("Latest 10"))
                                    .clicked()
                                {
                                    if let Some((lo, hi)) = latest_ten_range(&numbers) {
                                        app.range_from = format!("{lo}");
                                        app.range_to = format!("{hi}");
                                    }
                                }
                            });

                            if !manga.genre.is_empty() {
                                ui.add_space(if compact { 1.0 } else { 2.0 });
                                ui.scope(|ui| {
                                    ui.spacing_mut().button_padding = Vec2::new(8.0, 2.0);
                                    egui::ScrollArea::vertical()
                                        .id_salt(("detail-tags", key))
                                        .max_height(if compact { 24.0 } else { 50.0 })
                                        .min_scrolled_height(0.0)
                                        .min_scrolled_width(0.0)
                                        .auto_shrink([false, true])
                                        .show(ui, |ui| {
                                            ui.spacing_mut().item_spacing =
                                                Vec2::new(5.0, 5.0);
                                            ui.horizontal_wrapped(|ui| {
                                                for g in &manga.genre {
                                                    let label = crate::tags::display_tag(g);
                                                    let _ = tag_chip(ui, &label, false);
                                                }
                                            });
                                        });
                                });
                            } else if app.chapters_loading {
                                ui.label(muted("loading tags…"));
                            }

                            // Description: bounded inner scroll in normal mode;
                            // two-line scroll in compact mode, dropped from the
                            // slim strip (still reachable by expanding the window
                            // or opening the overview at a taller size).
                            if !compact || height >= 84.0 {
                                let desc = manga
                                    .description
                                    .as_deref()
                                    .map(str::trim)
                                    .unwrap_or("");
                                if !desc.is_empty() {
                                    ui.add_space(2.0);
                                    let desc_h = if compact { 34.0 } else { 68.0 };
                                    let desc = strip_html(desc);
                                    egui::ScrollArea::vertical()
                                        .id_salt(("desc", key))
                                        .max_height(desc_h)
                                        .min_scrolled_height(0.0)
                                        .min_scrolled_width(0.0)
                                        .auto_shrink([false, true])
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(desc)
                                                        .size(if compact { 11.0 } else { 11.25 })
                                                        .color(muted_c()),
                                                )
                                                .wrap(),
                                            );
                                        });
                                }
                            }
                        });
                    });
                });
        },
    );
}

// -- chapter rows ------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChapterRowLayout {
    /// One line: title + progress pill on the left, actions on the right.
    Wide,
    /// Title + pill on the first line, actions right-aligned on the second.
    Narrow,
    /// Very narrow fallback: actions wrap onto their own line.
    Tiny,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ChapterRowMetrics {
    layout: ChapterRowLayout,
    height: f32,
}

/// Deterministic row geometry derived from the available width only. The same
/// function feeds `show_rows` and every painted row, so the virtualized pitch
/// always matches the height actually used and rows can never overlap.
fn chapter_row_metrics(width: f32) -> ChapterRowMetrics {
    if width >= 560.0 {
        ChapterRowMetrics {
            layout: ChapterRowLayout::Wide,
            height: 34.0,
        }
    } else if width >= 190.0 {
        ChapterRowMetrics {
            layout: ChapterRowLayout::Narrow,
            height: 56.0,
        }
    } else {
        ChapterRowMetrics {
            layout: ChapterRowLayout::Tiny,
            height: 80.0,
        }
    }
}

/// What a clicked chapter row wants done. The owning chapter is cloned only
/// when the click happens; rendering borrows it.
enum ChapterAction {
    Read(Chapter),
    Download(Chapter),
    MarkPreviousRead(Chapter),
    DeleteDownload { chapter_id: i64, name: String },
}

/// Everything a row needs, resolved once per visible row by `detail`.
struct ChapterRowView<'a> {
    chapter: &'a Chapter,
    downloaded: bool,
    progress: Option<crate::store::ReadingProgress>,
    /// Manually grayed via the row's right-click menu, without a fake page
    /// position. Real `progress` still drives the last-page pill.
    marked_read: bool,
    is_latest: bool,
}

fn mix_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

/// Collapse control characters so a site-provided title never breaks the
/// single-line row layout.
fn single_line(s: &str) -> std::borrow::Cow<'_, str> {
    if s.chars().any(|c| c.is_control()) {
        std::borrow::Cow::Owned(
            s.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect(),
        )
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Laid-out "last page" pill for a chapter row. Completed chapters switch to
/// the success colour and carry a "Read ·" prefix; partial ones use accent.
struct ProgressPill {
    galley: std::sync::Arc<egui::Galley>,
    ink: Color32,
    fill: Color32,
    stroke: Color32,
    width: f32,
}

fn progress_pill(
    ui: &egui::Ui,
    progress: crate::store::ReadingProgress,
) -> ProgressPill {
    let done = progress.pages > 0 && progress.page + 1 >= progress.pages;
    let label = if progress.pages > 0 {
        if done {
            format!(
                "Read · p. {}/{}",
                (progress.page + 1).min(progress.pages),
                progress.pages
            )
        } else {
            format!("p. {}/{}", progress.page + 1, progress.pages)
        }
    } else {
        format!("p. {}", progress.page + 1)
    };
    let ink = if done { ok() } else { accent() };
    let fill = mix_color(bg(), ink, 0.16);
    let stroke = mix_color(bg(), ink, 0.50);
    let galley = ui.fonts(|f| {
        f.layout_no_wrap(label, egui::FontId::proportional(10.5), ink)
    });
    let width = galley.size().x + 14.0;
    ProgressPill {
        galley,
        ink,
        fill,
        stroke,
        width,
    }
}

/// Unread rows keep the bright card colour; opened rows get a darker,
/// desaturated surface. The most recently read chapter gets a faint accent
/// tint and a 3px accent bar on the left. Shared by online and offline rows so
/// "already read" looks identical everywhere.
fn paint_row_surface(
    painter: &egui::Painter,
    rect: Rect,
    read: bool,
    hovered: bool,
    is_latest: bool,
    height: f32,
    radius: u8,
) {
    let base = if read {
        if hovered {
            mix_color(card_hover(), bg(), 0.50)
        } else {
            mix_color(card(), bg(), 0.42)
        }
    } else if hovered {
        card_hover()
    } else {
        card()
    };
    let fill = if is_latest {
        mix_color(base, accent(), 0.06)
    } else {
        base
    };
    let border = if read {
        mix_color(fill, text(), 0.045)
    } else {
        mix_color(card(), text(), 0.07)
    };
    painter.rect_filled(rect, CornerRadius::same(radius), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(radius),
        egui::Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    if is_latest {
        let bar_h = (height - 16.0).max(10.0);
        let bar = Rect::from_min_size(
            egui::pos2(rect.left() + 4.0, rect.center().y - bar_h * 0.5),
            Vec2::new(3.0, bar_h),
        );
        painter.rect_filled(bar, CornerRadius::same(2), accent());
    }
}

/// Paint `title · scanlator` followed immediately by the progress pill. The
/// pill is reserved for first, so the last-page badge is never the part that
/// gets elided when the title is long or the row is narrow.
fn paint_chapter_heading(
    ui: &egui::Ui,
    painter: &egui::Painter,
    region: Rect,
    title: &str,
    scanlator: Option<&str>,
    read: bool,
    progress: Option<crate::store::ReadingProgress>,
) {
    if region.width() <= 0.0 || region.height() <= 0.0 {
        return;
    }
    let center_y = region.center().y;
    let pill = progress.map(|p| progress_pill(ui, p));
    let reserve = pill.as_ref().map_or(0.0, |p| p.width + 6.0);
    let title_room = (region.width() - reserve - 2.0).max(0.0);
    let show_title = title_room >= 12.0;
    let title_color = if read {
        mix_color(muted_c(), card(), 0.28)
    } else {
        text()
    };
    let scan_color = if read {
        mix_color(muted_c(), card(), 0.60)
    } else {
        muted_c()
    };

    let mut used_w = 0.0;
    if show_title {
        let title = single_line(title);
        let mut job = egui::text::LayoutJob::default();
        job.wrap = egui::text::TextWrapping::truncate_at_width(title_room);
        job.break_on_newline = false;
        job.append(
            &title,
            0.0,
            egui::TextFormat {
                font_id: egui::FontId::proportional(12.5),
                color: title_color,
                ..Default::default()
            },
        );
        if let Some(scan) = scanlator
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let scan = single_line(scan);
            let scan_font = egui::FontId::proportional(11.0);
            job.append(
                "  ·  ",
                0.0,
                egui::TextFormat {
                    font_id: scan_font.clone(),
                    color: scan_color,
                    ..Default::default()
                },
            );
            job.append(
                &scan,
                0.0,
                egui::TextFormat {
                    font_id: scan_font,
                    color: scan_color,
                    ..Default::default()
                },
            );
        }
        let galley = ui.fonts(|f| f.layout_job(job));
        used_w = galley.size().x.min(title_room);
        let pos = egui::pos2(region.left(), center_y - galley.size().y * 0.5);
        painter.galley(pos, galley, title_color);
    }

    if let Some(p) = pill {
        let px = if show_title {
            (region.left() + used_w + 6.0).min(region.right() - p.width)
        } else {
            region.left()
        };
        let pill_rect = Rect::from_min_size(
            egui::pos2(px, center_y - 9.0),
            Vec2::new(p.width, 18.0),
        );
        painter.rect_filled(pill_rect, CornerRadius::same(9), p.fill);
        painter.rect_stroke(
            pill_rect,
            CornerRadius::same(9),
            egui::Stroke::new(1.0_f32, p.stroke),
            egui::StrokeKind::Inside,
        );
        painter.galley(
            egui::pos2(px + 7.0, center_y - p.galley.size().y * 0.5),
            p.galley,
            p.ink,
        );
    }
}

/// Styled row button. Primary ("Read" on an unread chapter) is accent-filled;
/// secondary buttons keep the native widget states for clear hover feedback,
/// and stay legible on dimmed (already opened) rows.
fn row_button_widget(label: &str, primary: bool, read: bool) -> egui::Button<'static> {
    let ink = if primary {
        Color32::from_rgb(20, 14, 14)
    } else if read {
        mix_color(text(), muted_c(), 0.30)
    } else {
        text()
    };
    let button = egui::Button::new(RichText::new(label.to_owned()).size(11.5).color(ink))
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(0.0, 22.0));
    if primary {
        button
            .fill(accent())
            .stroke(egui::Stroke::new(1.0_f32, accent()))
    } else {
        button
    }
}

fn row_meta_text(page_count: i32, downloaded: bool) -> Option<String> {
    if downloaded {
        Some("offline".to_string())
    } else if page_count > 0 {
        Some(format!("{page_count}p"))
    } else {
        None
    }
}

fn row_meta_color(downloaded: bool, read: bool) -> Color32 {
    if downloaded {
        if read {
            mix_color(ok(), card(), 0.35)
        } else {
            ok()
        }
    } else if read {
        mix_color(muted_c(), card(), 0.35)
    } else {
        muted_c()
    }
}

/// Shared right-click menu for online chapter rows and their buttons.
fn chapter_context_menu(
    response: &egui::Response,
    ch: &Chapter,
    action: &mut Option<ChapterAction>,
) {
    response.context_menu(|ui| {
        ui.label(
            RichText::new(format!("Chapter {}", ch.label()))
                .size(11.5)
                .color(accent()),
        );
        ui.separator();
        if ui
            .button("Mark previous chapters as read")
            .on_hover_text("Gray out every chapter before this one")
            .clicked()
        {
            *action = Some(ChapterAction::MarkPreviousRead(ch.clone()));
            ui.close_menu();
        }
    });
}

/// Emit the action widgets for one row in right-to-left order (so they hug
/// the right edge) and report the leftmost x they consumed, which bounds the
/// title that is painted separately on the left.
fn chapter_action_widgets(
    ui: &mut egui::Ui,
    ch: &Chapter,
    downloaded: bool,
    read: bool,
    show_meta: bool,
    action: &mut Option<ChapterAction>,
    track_left: &mut f32,
) {
    if downloaded {
        let menu = egui::menu::menu_custom_button(
            ui,
            row_button_widget("More", false, read),
            |ui| {
                if ui.button("Delete downloaded chapter…").clicked() {
                    *action = Some(ChapterAction::DeleteDownload {
                        chapter_id: ch.id,
                        name: ch.label().to_string(),
                    });
                    ui.close_menu();
                }
            },
        );
        *track_left = (*track_left).min(menu.response.rect.left());
        chapter_context_menu(&menu.response, ch, action);
    }
    let dl = ui.add(row_button_widget("Download", false, read));
    *track_left = (*track_left).min(dl.rect.left());
    chapter_context_menu(&dl, ch, action);
    if dl.clicked() {
        *action = Some(ChapterAction::Download(ch.clone()));
    }
    let rd = ui.add(row_button_widget("Read", !read, read));
    *track_left = (*track_left).min(rd.rect.left());
    chapter_context_menu(&rd, ch, action);
    if rd.clicked() {
        *action = Some(ChapterAction::Read(ch.clone()));
    }
    if show_meta {
        if let Some(meta) = row_meta_text(ch.page_count, downloaded) {
            let resp = ui.label(
                RichText::new(meta)
                    .size(10.5)
                    .color(row_meta_color(downloaded, read)),
            );
            *track_left = (*track_left).min(resp.rect.left());
        }
    }
}

/// Draw one chapter card and return the action, if any, chosen this frame.
/// Takes only the view data (no `&mut Kalak`), so the caller can hold a shared
/// borrow of `app.chapters`/`app.store` for the whole visible range.
fn chapter_row(ui: &mut egui::Ui, view: &ChapterRowView<'_>) -> Option<ChapterAction> {
    let width = ui.available_width().max(1.0);
    let metrics = chapter_row_metrics(width);
    let ch = view.chapter;
    let read = view.progress.is_some() || view.marked_read || ch.is_read;
    let mut action: Option<ChapterAction> = None;

    // Allocate the card itself on the ScrollArea's row Ui: this picks up the
    // 4px item spacing between cards, matching `show_rows`' predicted pitch.
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, metrics.height), Sense::hover());
    let surface = ui.interact(
        rect,
        ui.id().with(("chapter-surface", ch.id)),
        Sense::click(),
    );
    let hovered = surface.hovered();
    chapter_context_menu(&surface, ch, &mut action);
    let painter = ui.painter().clone();

    paint_row_surface(&painter, rect, read, hovered, view.is_latest, metrics.height, 7);

    let left_pad = if metrics.layout == ChapterRowLayout::Wide {
        14.0
    } else {
        12.0
    };
    let content = Rect::from_min_max(
        egui::pos2(rect.left() + left_pad, rect.top() + 5.0),
        egui::pos2(
            (rect.right() - 10.0).max(rect.left() + left_pad + 1.0),
            rect.bottom() - 5.0,
        ),
    );

    match metrics.layout {
        ChapterRowLayout::Wide => {
            let mut group_left = content.right();
            {
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(content)
                        .layout(Layout::right_to_left(Align::Center))
                        .id_salt(("chapter-actions", ch.id)),
                );
                child.spacing_mut().button_padding = Vec2::new(8.0, 2.0);
                child.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
                chapter_action_widgets(
                    &mut child,
                    ch,
                    view.downloaded,
                    read,
                    true,
                    &mut action,
                    &mut group_left,
                );
            }
            let title_right = (group_left - 10.0).max(content.left() + 24.0);
            let title_rect = Rect::from_min_max(
                content.min,
                egui::pos2(title_right.min(content.right()), content.bottom()),
            );
            paint_chapter_heading(
                ui,
                &painter,
                title_rect,
                ch.label(),
                ch.scanlator.as_deref(),
                read,
                view.progress,
            );
        }
        ChapterRowLayout::Narrow => {
            let line1 = Rect::from_min_max(
                content.min,
                egui::pos2(content.right(), content.top() + 20.0),
            );
            paint_chapter_heading(
                ui,
                &painter,
                line1,
                ch.label(),
                ch.scanlator.as_deref(),
                read,
                view.progress,
            );
            let actions = Rect::from_min_size(
                egui::pos2(content.left(), line1.bottom() + 4.0),
                Vec2::new(content.width(), 22.0),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(actions)
                    .layout(Layout::right_to_left(Align::Center))
                    .id_salt(("chapter-actions", ch.id)),
            );
            child.spacing_mut().button_padding = Vec2::new(7.0, 2.0);
            child.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
            let mut unused = 0.0;
            chapter_action_widgets(
                &mut child,
                ch,
                view.downloaded,
                read,
                content.width() >= 300.0,
                &mut action,
                &mut unused,
            );
        }
        ChapterRowLayout::Tiny => {
            let line1 = Rect::from_min_max(
                content.min,
                egui::pos2(content.right(), content.top() + 20.0),
            );
            paint_chapter_heading(
                ui,
                &painter,
                line1,
                ch.label(),
                ch.scanlator.as_deref(),
                read,
                view.progress,
            );
            let line2 = Rect::from_min_size(
                egui::pos2(content.left(), line1.bottom() + 4.0),
                Vec2::new(content.width(), 22.0),
            );
            {
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(line2)
                        .layout(Layout::right_to_left(Align::Center))
                        .id_salt(("chapter-actions", ch.id)),
                );
                child.spacing_mut().button_padding = Vec2::new(6.0, 2.0);
                child.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                let dl = child.add(row_button_widget("Download", false, read));
                chapter_context_menu(&dl, ch, &mut action);
                if dl.clicked() {
                    action = Some(ChapterAction::Download(ch.clone()));
                }
                let rd = child.add(row_button_widget("Read", !read, read));
                chapter_context_menu(&rd, ch, &mut action);
                if rd.clicked() {
                    action = Some(ChapterAction::Read(ch.clone()));
                }
            }
            let line3 = Rect::from_min_size(
                egui::pos2(content.left(), line2.bottom() + 4.0),
                Vec2::new(content.width(), 22.0),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(line3)
                    .layout(Layout::right_to_left(Align::Center))
                    .id_salt(("chapter-actions-more", ch.id)),
            );
            child.spacing_mut().button_padding = Vec2::new(6.0, 2.0);
            child.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
            if view.downloaded {
                let more = egui::menu::menu_custom_button(
                    &mut child,
                    row_button_widget("More", false, read),
                    |ui| {
                        if ui.button("Delete downloaded chapter…").clicked() {
                            action = Some(ChapterAction::DeleteDownload {
                                chapter_id: ch.id,
                                name: ch.label().to_string(),
                            });
                            ui.close_menu();
                        }
                    },
                );
                chapter_context_menu(&more.response, ch, &mut action);
            }
            if let Some(meta) = row_meta_text(ch.page_count, view.downloaded) {
                let _ = child.label(
                    RichText::new(meta)
                        .size(10.5)
                        .color(row_meta_color(view.downloaded, read)),
                );
            }
        }
    }
    action
}
// ------------------------------------------------------------------ extensions

fn extensions(app: &mut Kalak, ui: &mut egui::Ui) {
    use crate::app::CatalogueState;

    if app.engine == crate::app::EngineKind::Native {
        native_sources_view(app, ui);
        return;
    }

    ui.horizontal(|ui| {
        ui.label(heading("Extensions", 18.0));
        ui.add_space(6.0);
        ui.add(
            egui::TextEdit::singleline(&mut app.ext_query)
                .hint_text("filter name / language / package…")
                .desired_width(240.0),
        );
        ui.checkbox(&mut app.ext_only_installed, "installed only");
        let mut nsfw = app.store.cfg.nsfw_sources;
        if ui.checkbox(&mut nsfw, "NSFW (18+)").changed() {
            app.set_nsfw_sources(nsfw);
        }
        if ui.button("Sync catalogue").clicked() {
            app.sync_catalogue(true);
        }
        if let Some(pkg) = &app.ext_busy {
            ui.spinner();
            ui.label(muted(format!("installing {}", short_pkg(pkg))));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let installed = app.extensions.iter().filter(|e| e.is_installed).count();
            ui.label(muted(format!(
                "{installed} installed · {} in catalogue",
                app.catalogue.len()
            )));
        });
    });

    // catalogue state line
    ui.add_space(2.0);
    match &app.catalogue_state {
        CatalogueState::Syncing => {
            ui.horizontal(|ui| {
                ui.spinner();
                match app.catalogue_pct {
                    Some(pct) => ui.label(muted(format!("downloading index.json… {pct}%"))),
                    None => ui.label(muted("checking keiyoushi index.json for changes…")),
                };
            });
        }
        CatalogueState::Failed(e) => {
            ui.label(
                RichText::new(format!(
                    "using cached index — sync failed: {}",
                    truncate(e, 90)
                ))
                .size(11.0)
                .color(warn()),
            );
        }
        CatalogueState::Ready if !app.catalogue.is_empty() => {
            ui.label(
                RichText::new(format!(
                    "index.json loaded from data/ · {} extensions · {} sources",
                    app.catalogue.len(),
                    app.catalogue.iter().map(|e| e.sources.len()).sum::<usize>()
                ))
                .size(10.5)
                .color(muted_c()),
            );
        }
        _ => {}
    }

    ui.add_space(5.0);

    if app.catalogue.is_empty() {
        if matches!(app.catalogue_state, CatalogueState::Syncing) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(muted("fetching the extension index…"));
            });
        } else {
            ui.label(muted("No extension index yet."));
            if ui.button("Download index.json now").clicked() {
                app.sync_catalogue(true);
            }
        }
        return;
    }

    let q = app.ext_query.to_ascii_lowercase();
    let only_installed = app.ext_only_installed;
    let show_nsfw = app.store.cfg.nsfw_sources;
    let query_pkg = q.clone();

    let list: Vec<crate::catalogue::StoreExtension> = app
        .catalogue
        .iter()
        .filter(|e| {
            let nsfw_ok = show_nsfw || !e.is_nsfw();
            let installed = app
                .extensions
                .iter()
                .any(|i| i.pkg_name == e.package_name && i.is_installed);
            let inst_ok = !only_installed || installed;
            let text_ok = query_pkg.is_empty()
                || e.name.to_ascii_lowercase().contains(&query_pkg)
                || e.lang().to_ascii_lowercase().contains(&query_pkg)
                || e.package_name.to_ascii_lowercase().contains(&query_pkg);
            nsfw_ok && inst_ok && text_ok
        })
        .cloned()
        .collect();

    let available = ui.available_height().max(120.0);
    ui.allocate_ui(Vec2::new(ui.available_width(), available), |ui| {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, 50.0, list.len(), |ui, range| {
                for i in range {
                    catalogue_row(app, ui, &list[i]);
                }
            });
    });
}

fn catalogue_row(app: &mut Kalak, ui: &mut egui::Ui, ext: &crate::catalogue::StoreExtension) {
    let server_ext = app.extensions.iter().find(|e| e.pkg_name == ext.package_name);
    let installed = server_ext.map(|e| e.is_installed).unwrap_or(false);
    let outdated = installed
        && server_ext
            .map(|e| e.version_name != ext.version_name)
            .unwrap_or(false);
    let busy = app.ext_busy.as_deref() == Some(ext.package_name.as_str());
    let pkg = ext.package_name.clone();

    card_frame().show(ui, |ui| {
        ui.horizontal(|ui| {
            let tex = app.thumb(&format!("ext:{}", ext.package_name), 0, &ext.resources.icon_url);
            match tex {
                Some(t) => {
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        t.id(),
                        Vec2::splat(26.0),
                    )));
                }
                None => {
                    ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                }
            }

            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    let label = ui.add(
                        egui::Label::new(
                            RichText::new(truncate(&ext.name, 40)).size(13.0).color(text()),
                        )
                        .truncate(),
                    );
                    // Full source list (with home pages) on hover.
                    if !ext.sources.is_empty() {
                        let mut tip = String::from("sources:
");
                        for src in ext.sources.iter().take(12) {
                            tip.push_str(&format!(
                                "· {} [{}] {}
",
                                src.name, src.language, src.home_url
                            ));
                        }
                        label.on_hover_text(tip);
                    }
                    if ext.is_nsfw() {
                        ui.label(RichText::new("18+").size(9.5).color(accent()));
                    } else if ext.is_mixed() {
                        ui.label(RichText::new("mixed").size(9.5).color(warn()));
                    }
                    if outdated {
                        ui.label(RichText::new("update").size(9.5).color(ok()));
                    }
                });
                ui.label(
                    RichText::new(truncate(
                        &format!(
                            "{} · v{} · lib {} · {} source{} · {}",
                            ext.lang().to_uppercase(),
                            ext.version_name,
                            if ext.extension_lib.is_empty() {
                                "?"
                            } else {
                                &ext.extension_lib
                            },
                            ext.sources.len(),
                            if ext.sources.len() == 1 { "" } else { "s" },
                            ext.short_pkg()
                        ),
                        74,
                    ))
                    .size(10.5)
                    .color(muted_c()),
                );
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if busy {
                    ui.spinner();
                } else if installed {
                    if ui.button("Remove").clicked() {
                        app.uninstall_extension(pkg.clone());
                    }
                    if outdated && ui.button("Update").clicked() {
                        app.install_catalogue_extension(pkg.clone());
                    }
                    ui.label(RichText::new("installed").size(10.5).color(ok()));
                } else if ui.button("Install").clicked() {
                    app.install_catalogue_extension(pkg.clone());
                }

                // one-click jump to this extension's sources
                if ui
                    .add_enabled(
                        !ext.sources.is_empty(),
                        egui::Button::new(RichText::new("Sources").size(11.0)),
                    )
                    .clicked()
                {
                    let names: Vec<String> =
                        ext.sources.iter().map(|s| s.name.clone()).collect();
                    if !installed {
                        app.toast("install the extension first, then open its sources");
                    } else if !app.open_source_named(&names) {
                        app.toast("reloading sources…");
                        app.load_sources();
                    }
                }
            });
        });
    });
    ui.add_space(2.0);
}

// ---------------------------------------------------------------------- library

fn library(app: &mut Kalak, ui: &mut egui::Ui) {
    let groups = app.store.cfg.groups.clone();
    ui.horizontal(|ui| {
        ui.label(heading("Offline", 18.0));
        let hint_w = (ui.available_width() - 560.0).max(80.0);
        ui.add_sized(
            [hint_w, 18.0],
            egui::Label::new(muted("favourites, downloads and scanned folders — readable without internet"))
                .truncate(),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let busy = app.import_busy;
            let scan = ui.add_enabled(!busy, egui::Button::new("Scan folder…"));
            if scan.clicked() {
                app.pick_folder();
            }
            let scan_cbz = ui.add_enabled(!busy, egui::Button::new("Scan CBZ folder…"));
            if scan_cbz.clicked() {
                app.pick_cbz_folder();
            }
            let add = ui.add_enabled(!busy, egui::Button::new("Add CBZ…"));
            if add.clicked() {
                app.pick_cbz();
            }
            if busy {
                ui.spinner();
                ui.label(muted("scanning…"));
            }
            let mut card_w = app.store.cfg.offline_card_size;
            if ui
                .add(
                    egui::Slider::new(&mut card_w, 110.0..=380.0)
                        .show_value(false)
                        .text("Card size"),
                )
                .changed()
            {
                app.set_offline_card_size(card_w);
            }
            ui.add_space(6.0);
            let list = app.store.cfg.offline_list_view;
            if ui
                .selectable_label(list, RichText::new("List").size(12.0).color(if list { accent() } else { muted_c() }))
                .clicked()
            {
                app.set_offline_list_view(true);
            }
            if ui
                .selectable_label(!list, RichText::new("Grid").size(12.0).color(if list { muted_c() } else { accent() }))
                .clicked()
            {
                app.set_offline_list_view(false);
            }
        });
    });

    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        let sel = app.library_group_filter.clone();
        if ui
            .selectable_label(sel.is_none(), RichText::new("All").size(12.0))
            .clicked()
        {
            app.library_group_filter = None;
        }
        for g in &groups {
            let active = sel.as_deref() == Some(g.as_str());
            let count = app
                .store
                .library
                .values()
                .filter(|e| e.groups.iter().any(|x| x == g))
                .count();
            if ui
                .selectable_label(
                    active,
                    RichText::new(format!("{g} ({count})"))
                        .size(12.0)
                        .color(if active { accent() } else { muted_c() }),
                )
                .clicked()
            {
                app.library_group_filter = if active { None } else { Some(g.clone()) };
            }
        }

        if app.show_new_group {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut app.new_group_name)
                    .hint_text("group name")
                    .desired_width(130.0),
            );
            let submit =
                (resp.has_focus() || resp.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.small_button("Add").clicked() || submit {
                app.add_group();
            }
            if ui.small_button("Cancel").clicked() {
                app.show_new_group = false;
                app.new_group_name.clear();
            }
        } else if ui.button("+ Group").clicked() {
            app.show_new_group = true;
        }

        if !groups.is_empty() {
            ui.menu_button("Manage", |ui| {
                ui.label(muted("delete a group"));
                let current = app.library_group_filter.clone();
                for g in &groups {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(truncate(g, 22)).size(12.0).color(text()));
                        if current.as_deref() == Some(g.as_str()) {
                            ui.label(RichText::new("showing").size(10.0).color(accent()));
                        }
                        if ui.small_button("Delete").clicked() {
                            app.delete_group(g);
                        }
                    });
                }
            });
        }
    });
    ui.add_space(6.0);

    let keys = app.library_keys();
    if keys.is_empty() {
        ui.add_space(18.0);
        ui.label(muted("Nothing saved yet."));
        ui.label(muted(
            "Favorite a manga, download a chapter, add a .cbz file or scan image folders and it shows up here.",
        ));
        return;
    }

    if app.store.cfg.offline_list_view {
        library_list(app, ui, &keys);
        return;
    }

    let card_w = app.store.cfg.offline_card_size.clamp(110.0, 380.0);
    let gap = 12.0;
    let avail = ui.available_width().max(card_w + gap);
    let cols = (((avail + gap) / (card_w + gap)).floor() as usize).max(1);
    let rows = keys.len().div_ceil(cols).max(1);
    let cover_h = card_w * 1.4;
    let card_h = cover_h + 50.0;

    let available = ui.available_height().max(120.0);
    ui.allocate_ui(Vec2::new(ui.available_width(), available), |ui| {
        egui::ScrollArea::vertical()
            .id_salt("offline-grid")
            .auto_shrink([false, false])
            .show_rows(ui, card_h + gap, rows, |ui, range| {
                for row in range {
                    ui.horizontal(|ui| {
                        for c in 0..cols {
                            let slot = row * cols + c;
                            let Some(key) = keys.get(slot) else { break };
                            let Some(entry) = app.store.library.get(key).cloned() else {
                                continue;
                            };
                            offline_card(ui, app, &entry, card_w, card_h, cover_h);
                        }
                    });
                    ui.add_space(gap);
                }
            });
    });
}

fn offline_card(
    ui: &mut egui::Ui,
    app: &mut Kalak,
    entry: &LibraryEntry,
    w: f32,
    h: f32,
    cover_h: f32,
) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let bg = if resp.hovered() { card_hover() } else { card() };
    ui.painter().rect_filled(rect, CornerRadius::same(8), bg);

    let cover = Rect::from_min_size(rect.min + Vec2::splat(5.0), Vec2::new(w - 10.0, cover_h));
    match app.thumb(&entry.key, entry.manga_id, &entry.thumb_url) {
        Some(t) => {
            ui.painter().image(
                t.id(),
                cover,
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        None => {
            paint_cover_state(ui, app, cover, &entry.key, &entry.thumb_url);
        }
    }

    let per_line = ((w - 12.0) / 6.4).clamp(8.0, 70.0) as usize;
    let (line1, line2) = two_lines(&entry.title, per_line);
    let title_size = if w >= 200.0 { 13.0 } else { 12.0 };
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, cover.bottom() + 5.0),
        egui::Align2::LEFT_TOP,
        line1,
        egui::FontId::proportional(title_size),
        text(),
    );
    if !line2.is_empty() {
        ui.painter().text(
            egui::pos2(rect.left() + 8.0, cover.bottom() + 20.0),
            egui::Align2::LEFT_TOP,
            line2,
            egui::FontId::proportional(title_size),
            text(),
        );
    }
    let mut meta = format!("{} offline", entry.chapters.len());
    if entry.folder_import {
        let pages: usize = entry.chapters.iter().map(|c| c.pages).sum();
        meta = if entry.chapters.len() > 1 {
            format!("folder · {} ch · {}p", entry.chapters.len(), pages)
        } else {
            format!("folder · {} pages", pages)
        };
    } else if entry.imported {
        meta = "imported cbz".to_string();
    } else if entry.chapters.is_empty() {
        meta = "favorite · not downloaded".to_string();
    }
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, cover.bottom() + 36.0),
        egui::Align2::LEFT_TOP,
        truncate(&meta, per_line + 4),
        egui::FontId::proportional(10.0),
        muted_c(),
    );

    if resp.clicked() {
        app.open_offline(entry.key.clone());
    }
    resp.context_menu(|ui| {
        if ui.button("Open chapters").clicked() {
            app.open_offline(entry.key.clone());
            ui.close_menu();
        }
        if !entry.chapters.is_empty() && ui.button("Read first chapter").clicked() {
            let e = entry.clone();
            let ch = e.chapters[0].clone();
            app.read_local_chapter(&e, &ch);
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Delete manga…").clicked() {
            app.ask_remove_manga(entry.key.clone());
            ui.close_menu();
        }
    });
}

// ---------------------------------------------------------------------- history

fn history(app: &mut Kalak, ui: &mut egui::Ui) {
    let items = app.history_items();
    ui.horizontal(|ui| {
        ui.label(heading("History", 18.0));
        ui.label(muted(format!("{} manga", items.len())));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if !items.is_empty() && ui.button("Clear history").clicked() {
                app.clear_history();
            }
        });
    });
    ui.add_space(6.0);

    if items.is_empty() {
        ui.add_space(18.0);
        ui.label(muted("Nothing read yet."));
        ui.label(muted("Open a chapter and its manga appears here so you can continue it."));
        return;
    }

    let card_w = app.store.cfg.offline_card_size.clamp(110.0, 380.0);
    let gap = 12.0;
    let avail = ui.available_width().max(card_w + gap);
    let cols = (((avail + gap) / (card_w + gap)).floor() as usize).max(1);
    let rows = items.len().div_ceil(cols).max(1);
    let cover_h = card_w * 1.4;
    let card_h = cover_h + 70.0;

    let available = ui.available_height().max(120.0);
    ui.allocate_ui(Vec2::new(ui.available_width(), available), |ui| {
        egui::ScrollArea::vertical()
            .id_salt("history-grid")
            .auto_shrink([false, false])
            .show_rows(ui, card_h + gap, rows, |ui, range| {
                for row in range {
                    ui.horizontal(|ui| {
                        for c in 0..cols {
                            let slot = row * cols + c;
                            let Some(entry) = items.get(slot) else { break };
                            history_card(ui, app, entry, card_w, card_h, cover_h);
                        }
                    });
                    ui.add_space(gap);
                }
            });
    });
}

fn history_card(
    ui: &mut egui::Ui,
    app: &mut Kalak,
    entry: &crate::store::HistoryEntry,
    w: f32,
    h: f32,
    cover_h: f32,
) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let bg = if resp.hovered() { card_hover() } else { card() };
    ui.painter().rect_filled(rect, CornerRadius::same(8), bg);

    let cover = Rect::from_min_size(rect.min + Vec2::splat(5.0), Vec2::new(w - 10.0, cover_h));
    match app.thumb(&entry.key, entry.manga_id, &entry.thumb_url) {
        Some(t) => {
            ui.painter().image(
                t.id(),
                cover,
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        None => {
            paint_cover_state(ui, app, cover, &entry.key, &entry.thumb_url);
        }
    }

    let per_line = ((w - 12.0) / 6.4).clamp(8.0, 70.0) as usize;
    let (line1, line2) = two_lines(&entry.title, per_line);
    let title_size = if w >= 200.0 { 13.0 } else { 12.0 };
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, cover.bottom() + 5.0),
        egui::Align2::LEFT_TOP,
        line1,
        egui::FontId::proportional(title_size),
        text(),
    );
    if !line2.is_empty() {
        ui.painter().text(
            egui::pos2(rect.left() + 8.0, cover.bottom() + 20.0),
            egui::Align2::LEFT_TOP,
            line2,
            egui::FontId::proportional(title_size),
            text(),
        );
    }
    let read = format!("Read: {}", truncate(&entry.chapter_name, per_line + 6));
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, cover.bottom() + 37.0),
        egui::Align2::LEFT_TOP,
        read,
        egui::FontId::proportional(10.0),
        muted_c(),
    );
    let age = ago(crate::store::now_secs() - entry.read_at);
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, cover.bottom() + 50.0),
        egui::Align2::LEFT_TOP,
        age,
        egui::FontId::proportional(9.5),
        muted_c(),
    );
    ui.painter().text(
        egui::pos2(rect.right() - 9.0, cover.bottom() + 50.0),
        egui::Align2::RIGHT_TOP,
        "Continue",
        egui::FontId::proportional(10.0),
        accent(),
    );

    if resp.clicked() {
        app.open_history(entry);
    }
    resp.context_menu(|ui| {
        if ui.button("Continue chapter").clicked() {
            app.open_history(entry);
            ui.close_menu();
        }
        if ui.button("Open manga").clicked() {
            app.open_history_manga(entry);
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Remove from history").clicked() {
            app.remove_history(&entry.key);
            ui.close_menu();
        }
    });
}

fn ago(secs: i64) -> String {
    if secs < 60 {
        "just now".to_string()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

/// List layout for Offline (the Grid/List toggle in the header).
fn library_list(app: &mut Kalak, ui: &mut egui::Ui, keys: &[String]) {
    let available = ui.available_height().max(120.0);
    ui.allocate_ui(Vec2::new(ui.available_width(), available), |ui| {
        egui::ScrollArea::vertical()
            .id_salt("offline-list")
            .auto_shrink([false, false])
            .show_rows(ui, 86.0, keys.len(), |ui, range| {
                for i in range {
                    let Some(entry) = app.store.library.get(&keys[i]).cloned() else {
                        continue;
                    };
                    library_list_row(app, ui, &entry);
                }
            });
    });
}

fn library_list_row(app: &mut Kalak, ui: &mut egui::Ui, entry: &LibraryEntry) {
    let entry = entry.clone();
    card_frame().show(ui, |ui| {
        let full = ui.available_width();
        ui.horizontal(|ui| {
            match app.thumb(&entry.key, entry.manga_id, &entry.thumb_url) {
                Some(t) => {
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        t.id(),
                        Vec2::new(48.0, 66.0),
                    )));
                }
                None => {
                    ui.allocate_exact_size(Vec2::new(48.0, 66.0), Sense::hover());
                }
            }

            let text_w = (full - 330.0).max(110.0);
            ui.allocate_ui_with_layout(
                Vec2::new(text_w, 66.0),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(truncate(&entry.title, 58)).size(13.0).color(text()),
                        )
                        .truncate(),
                    );
                    let mut meta = format!(
                        "{} · {} offline chapter(s)",
                        entry.source_name, entry.chapters.len()
                    );
                    if entry.favorite {
                        meta.push_str(" · favorite");
                    }
                    ui.label(RichText::new(truncate(&meta, 70)).size(10.5).color(muted_c()));
                    if !entry.genres.is_empty() {
                        ui.label(
                            RichText::new(truncate(&entry.genres.join(" · "), 70))
                                .size(10.0)
                                .color(muted_c()),
                        );
                    }
                },
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Delete…").clicked() {
                    app.ask_remove_manga(entry.key.clone());
                }
                if ui.button("Chapters").clicked() {
                    app.open_offline(entry.key.clone());
                }
                if !entry.chapters.is_empty() && ui.button("Read").clicked() {
                    let ch = entry.chapters[0].clone();
                    app.read_local_chapter(&entry, &ch);
                }
                let groups = app.store.cfg.groups.clone();
                let assigned = entry.groups.clone();
                ui.menu_button("Groups", |ui| {
                    if groups.is_empty() {
                        ui.label(muted("no groups yet"));
                    }
                    for g in &groups {
                        let mut on = assigned.iter().any(|x| x == g);
                        if ui.checkbox(&mut on, g).changed() {
                            app.toggle_entry_group(&entry.key, g);
                        }
                    }
                });
                if entry.imported {
                    ui.label(RichText::new("imported").size(10.0).color(ok()));
                }
            });
        });
    });
    ui.add_space(3.0);
}

// -------------------------------------------------------------------- downloads

fn downloads(app: &mut Kalak, ui: &mut egui::Ui) {
    let active = app
        .downloads
        .iter()
        .filter(|j| matches!(j.state, DlState::Queued | DlState::Running | DlState::Pausing))
        .count();
    let paused = app
        .downloads
        .iter()
        .filter(|j| j.state == DlState::Paused)
        .count();
    let finished = app.downloads.iter().any(|j| {
        matches!(
            j.state,
            DlState::Done | DlState::Failed(_) | DlState::Cancelled
        )
    });
    let can_pause = app
        .downloads
        .iter()
        .any(|j| matches!(j.state, DlState::Queued | DlState::Running));
    let can_stop = active > 0 || paused > 0;

    ui.horizontal_wrapped(|ui| {
        if app.detail.is_some() && ui.button("Back to manga").clicked() {
            app.tab = Tab::Browse;
        }
        ui.label(heading("Downloads", 18.0));
        ui.add_space(6.0);
        if ui
            .add_enabled(can_pause, egui::Button::new("Pause all"))
            .on_hover_text("Pause every queued and running download")
            .clicked()
        {
            app.pause_all_downloads();
        }
        if ui
            .add_enabled(paused > 0, egui::Button::new("Resume all"))
            .on_hover_text("Resume every paused download")
            .clicked()
        {
            app.resume_all_downloads();
        }
        if ui
            .add_enabled(can_stop, egui::Button::new("Stop all"))
            .on_hover_text("Terminate every queued, running or paused download")
            .clicked()
        {
            app.cancel_all_downloads();
        }
        if ui
            .add_enabled(finished, egui::Button::new("Clear finished"))
            .clicked()
        {
            app.clear_finished_downloads();
        }
        let mut summary = format!("{active} active");
        if paused > 0 {
            summary.push_str(&format!(" · {paused} paused"));
        }
        ui.label(muted(summary));
        ui.label(muted(format!(
            "· saving as {}",
            if app.store.cfg.download_as_cbz { ".cbz" } else { "image folders" }
        )));
    });
    ui.add_space(6.0);

    if app.downloads.is_empty() {
        ui.label(muted(
            "No downloads yet. Open a manga and press “Download” or “Download all”.",
        ));
        return;
    }

    let jobs: Vec<(u64, String, String, String, usize, usize, DlState)> = app
        .downloads
        .iter()
        .map(|j| {
            (
                j.id,
                j.key.clone(),
                j.title.clone(),
                j.chapter.clone(),
                j.done,
                j.total,
                j.state.clone(),
            )
        })
        .collect();

    egui::ScrollArea::vertical()
        .id_salt("download-list")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (id, key, title, chapter, done, total, state) in jobs {
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let full = ui.available_width();
                        let label = ui.add_sized(
                            [(full - 110.0).max(120.0), 18.0],
                            egui::Label::new(
                                RichText::new(truncate(&format!("{title} — {chapter}"), 90))
                                    .size(12.5)
                                    .color(text()),
                            )
                            .truncate()
                            .sense(Sense::click()),
                        );
                        if label.clicked() {
                            app.open_entry_detail(&key);
                        }
                        label.on_hover_text("Open this manga in Browse");
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let (status, color) = match &state {
                                DlState::Queued => ("queued", muted_c()),
                                DlState::Running => ("downloading", Color32::from_rgb(120, 160, 255)),
                                DlState::Pausing => ("pausing…", warn()),
                                DlState::Paused => ("paused", warn()),
                                DlState::Done => ("done", ok()),
                                DlState::Failed(_) => ("failed", accent()),
                                DlState::Cancelled => ("stopped", muted_c()),
                            };
                            ui.label(RichText::new(status).size(10.5).color(color));
                        });
                    });
                    let frac = if total == 0 {
                        0.0
                    } else {
                        (done as f32 / total as f32).clamp(0.0, 1.0)
                    };
                    let color = match &state {
                        DlState::Failed(_) => accent(),
                        DlState::Done => ok(),
                        DlState::Paused | DlState::Pausing => warn(),
                        DlState::Cancelled => muted_c(),
                        _ => Color32::from_rgb(120, 160, 255),
                    };
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(ui.available_width())
                            .fill(color),
                    );
                    ui.add_space(3.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            match &state {
                                DlState::Queued | DlState::Running | DlState::Pausing => {
                                    if ui
                                        .small_button("✕ Stop")
                                        .on_hover_text("Stop this download")
                                        .clicked()
                                    {
                                        app.cancel_download(id);
                                    }
                                    if matches!(&state, DlState::Running | DlState::Queued)
                                        && ui
                                            .small_button("Pause")
                                            .on_hover_text(if state == DlState::Queued {
                                                "Pause this queued download"
                                            } else {
                                                "Pause after the current network wait"
                                            })
                                            .clicked()
                                    {
                                        app.pause_download(id);
                                    }
                                }
                                DlState::Paused => {
                                    if ui
                                        .small_button("✕ Stop")
                                        .on_hover_text("Stop this download")
                                        .clicked()
                                    {
                                        app.cancel_download(id);
                                    }
                                    if ui
                                        .small_button("Resume")
                                        .on_hover_text("Continue from the pages already saved")
                                        .clicked()
                                    {
                                        app.resume_download(id);
                                    }
                                }
                                DlState::Failed(_) | DlState::Cancelled => {
                                    if ui
                                        .small_button("Retry")
                                        .on_hover_text("Continue from the pages already saved")
                                        .clicked()
                                    {
                                        app.resume_download(id);
                                    }
                                }
                                DlState::Done => {}
                            }
                            let detail = match &state {
                                DlState::Queued => "waiting for a download slot".to_string(),
                                DlState::Running => {
                                    if total > 0 {
                                        format!("{done} of {total} pages")
                                    } else {
                                        "resolving chapter pages…".to_string()
                                    }
                                }
                                DlState::Pausing => "stopping at a safe point…".to_string(),
                                DlState::Paused => {
                                    if total > 0 {
                                        format!("{done} of {total} pages saved for resume")
                                    } else {
                                        "paused before pages were loaded".to_string()
                                    }
                                }
                                DlState::Done => format!("{total} pages saved offline"),
                                DlState::Failed(e) => truncate(e, 72),
                                DlState::Cancelled => {
                                    "stopped — Retry continues from completed pages".to_string()
                                }
                            };
                            ui.label(muted(detail));
                        });
                    });
                });
                ui.add_space(3.0);
            }
        });
}

// --------------------------------------------------------------------- settings

fn settings(app: &mut Kalak, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.label(heading("Settings", 18.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Save settings").clicked() {
                app.store.save_config();
                app.toast("settings saved");
            }
        });
    });
    ui.add_space(6.0);

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            section(ui, "Reader & cards");
            ui.horizontal(|ui| {
                let mut card_w = app.store.cfg.browse_card_size;
                if ui
                    .add(egui::Slider::new(&mut card_w, 96.0..=300.0).text("Browse card size"))
                    .changed()
                {
                    app.set_browse_card_size(card_w);
                }
            });
            ui.horizontal(|ui| {
                let mut card_w = app.store.cfg.offline_card_size;
                if ui
                    .add(egui::Slider::new(&mut card_w, 110.0..=380.0).text("Offline card size"))
                    .changed()
                {
                    app.set_offline_card_size(card_w);
                }
            });
            let mut dbl = app.store.cfg.reader_double_click_zoom;
            if ui
                .checkbox(&mut dbl, "Double-click the reader to zoom")
                .changed()
            {
                app.set_reader_double_click_zoom(dbl);
            }
            ui.label(muted(
                "Zoom range 5 %–1000 %. Clicking the left/right third turns pages and never triggers double-click zoom.",
            ));
            ui.label(muted(
                "The reader keeps its zoom between pages, chapters and restarts.",
            ));

            // ---------------------------------------------------------- themes
            ui.add_space(10.0);
            section(ui, "Theme");
            let names = app.store.themes.names();
            let active = app.store.themes.active.clone();
            ui.horizontal_wrapped(|ui| {
                for name in &names {
                    let selected = *name == active;
                    let label = RichText::new(name)
                        .size(12.0)
                        .color(if selected { accent() } else { muted_c() });
                    if ui.selectable_label(selected, label).clicked() {
                        app.apply_theme(name);
                    }
                }
                if ui.button("+ Duplicate current").clicked() {
                    app.theme_edit_name = if active.trim().is_empty()
                        || active == crate::theme::DEFAULT_THEME_NAME
                    {
                        "my theme".to_string()
                    } else {
                        format!("{active} copy")
                    };
                }
            });

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(muted("name"));
                ui.add(
                    egui::TextEdit::singleline(&mut app.theme_edit_name)
                        .hint_text("theme name")
                        .desired_width(180.0),
                );
                if ui.button("Save theme").clicked() {
                    app.save_current_theme();
                }
                if ui.button("Revert edits").clicked() {
                    app.reset_theme_edit();
                }
                if active != crate::theme::DEFAULT_THEME_NAME
                    && ui.button("Delete theme").clicked()
                {
                    let name = active.clone();
                    app.delete_theme(&name);
                }
            });

            ui.add_space(4.0);
            let mut edit = app.theme_edit;
            let slots = edit.slots();
            egui::Grid::new("theme-slots")
                .num_columns(2)
                .spacing([14.0, 4.0])
                .show(ui, |ui| {
                    for (i, (label, colour)) in slots.iter().enumerate() {
                        let mut rgb = [colour.r(), colour.g(), colour.b()];
                        if ui.color_edit_button_srgb(&mut rgb).changed() {
                            edit.with_slot(
                                i,
                                Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
                            );
                        }
                        ui.label(RichText::new(*label).size(12.0).color(text()));
                        ui.end_row();
                    }
                });
            if edit != app.theme_edit {
                app.preview_theme(edit);
            }
            ui.label(muted(
                "changes preview live; “Save theme” stores them, the built-in theme stays untouched",
            ));

            // -------------------------------------------------------- downloads
            ui.add_space(10.0);
            section(ui, "Downloads");
            ui.checkbox(&mut app.store.cfg.download_as_cbz, "Store chapters as .cbz");
            let mut maxd = app.store.cfg.max_downloads as u32;
            if ui
                .add(egui::Slider::new(&mut maxd, 1..=8).text("parallel chapter downloads"))
                .changed()
            {
                app.set_max_downloads(maxd as usize);
            }
            ui.label(muted(
                "interrupted chapter downloads resume from the last complete page",
            ));

            ui.add_space(10.0);
            section(ui, "Appearance");
            ui.label(muted(format!("renderer: {}", crate::renderer_name())));
            ui.label(muted(
                "wgpu by default, automatic OpenGL fallback. Force with KALAK_RENDERER=wgpu or =gl.",
            ));

            ui.add_space(10.0);
            section(ui, "Folders");
            ui.label(muted(format!("app root: {}", crate::store::root().display())));
            ui.label(muted(format!(
                "downloads: {}",
                crate::store::manga_dir_root().display()
            )));
            ui.label(muted(format!(
                "thumbnails: {}",
                crate::store::thumbs_dir().display()
            )));
            ui.label(muted(format!(
                "screenshots: {}",
                crate::store::screenshots_dir().display()
            )));
        });
}


fn section(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).size(12.5).strong().color(accent()));
    ui.add_space(2.0);
}

// ----------------------------------------------------------------------- viewer

fn fmt_bytes(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.0} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

fn loading_detail(info: &crate::images::LoadInfo) -> String {
    use crate::images::LoadStage;
    match info.stage {
        LoadStage::Downloading => match info.total.filter(|t| *t > 0) {
            Some(total) => format!("{} / {} downloaded", fmt_bytes(info.loaded), fmt_bytes(total)),
            None if info.loaded > 0 => format!("{} downloaded", fmt_bytes(info.loaded)),
            None => "Connecting to image server…".to_string(),
        },
        LoadStage::Decoding => "Decoding and preparing page…".to_string(),
    }
}

/// Reader error card. The whole area is clickable to retry, so no separate
/// button hit-test is needed on top of the page interaction layer.
fn paint_reader_error(
    painter: &egui::Painter,
    area: Rect,
    title: &str,
    detail: &str,
    action: &str,
) {
    painter.rect_filled(
        area,
        CornerRadius::ZERO,
        Color32::from_rgba_unmultiplied(5, 5, 7, 215),
    );
    let max_w = (area.width() - 24.0).max(140.0);
    let card = Rect::from_center_size(
        area.center(),
        Vec2::new(460.0_f32.min(max_w), 184.0),
    );
    if area.width() < 220.0 || area.height() < 150.0 {
        painter.text(
            area.center(),
            egui::Align2::CENTER_CENTER,
            truncate(title, 48),
            egui::FontId::proportional(14.0),
            warn(),
        );
        return;
    }
    for (dy, grow, a) in [(9.0f32, 6.0f32, 58u8), (4.0, 2.0, 82u8)] {
        painter.rect_filled(
            card.translate(Vec2::new(0.0, dy)).expand(grow),
            CornerRadius::same((15.0 + grow) as u8),
            Color32::from_black_alpha(a),
        );
    }
    painter.rect(
        card,
        CornerRadius::same(15),
        panel(),
        egui::Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 186, 96, 90)),
        egui::StrokeKind::Inside,
    );
    painter.text(
        egui::pos2(card.center().x, card.top() + 28.0),
        egui::Align2::CENTER_TOP,
        "!",
        egui::FontId::proportional(28.0),
        warn(),
    );
    painter.text(
        egui::pos2(card.center().x, card.top() + 66.0),
        egui::Align2::CENTER_TOP,
        truncate(title, 56),
        egui::FontId::proportional(15.0),
        text(),
    );
    painter.text(
        egui::pos2(card.center().x, card.top() + 94.0),
        egui::Align2::CENTER_TOP,
        truncate(detail, 92),
        egui::FontId::proportional(11.5),
        muted_c(),
    );
    let pill = Rect::from_center_size(
        egui::pos2(card.center().x, card.bottom() - 28.0),
        Vec2::new(214.0_f32.min(card.width() - 24.0), 28.0),
    );
    painter.rect_filled(pill, CornerRadius::same(14), accent());
    painter.text(
        pill.center(),
        egui::Align2::CENTER_CENTER,
        action,
        egui::FontId::proportional(12.0),
        Color32::from_rgb(18, 12, 12),
    );
}

/// Loading / missing-cover placeholder for thumbnail cards. While a cover is in
/// flight this paints the same animated spinner/progress ring as reader pages.
fn paint_cover_state(
    ui: &egui::Ui,
    app: &Kalak,
    rect: Rect,
    key: &str,
    url: &str,
) {
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), Color32::from_rgb(24, 24, 31));
    if url.trim().is_empty() {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "No cover",
            egui::FontId::proportional(10.5),
            muted_c(),
        );
        return;
    }
    let time = ui.input(|i| i.time);
    match app.thumb_status(key, url) {
        Some(crate::images::ImageStatus::Failed(_)) => {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Cover unavailable",
                egui::FontId::proportional(10.5),
                muted_c(),
            );
        }
        Some(crate::images::ImageStatus::Loading(info)) => {
            let r = (rect.width().min(rect.height()) * 0.11).clamp(9.0, 20.0);
            crate::reader::paint_spinner(
                painter,
                rect.center(),
                r,
                time,
                info.fraction(),
                accent(),
            );
        }
        None => {
            let r = (rect.width().min(rect.height()) * 0.11).clamp(9.0, 20.0);
            crate::reader::paint_spinner(painter, rect.center(), r, time, None, accent());
        }
    }
}

fn viewer(app: &mut Kalak, ctx: &egui::Context) {
    // Snapshot labels and read-only metadata so `app` stays free for the
    // interactive calls below.
    let Some(v) = app.viewer.as_ref() else {
        return;
    };
    let title = truncate(&v.title, 38);
    let chapter_name = v
        .chapters
        .get(v.pos)
        .map(|c| truncate(&c.name, 44))
        .unwrap_or_default();
    let full_chapter_name = v
        .chapters
        .get(v.pos)
        .map(|c| c.name.clone())
        .unwrap_or_default();
    let (mut index, count, pos, pos_count, local, loading) =
        (v.index, v.pages.len(), v.pos, v.chapters.len(), v.local, v.loading);
    let error = v.error.clone();
    let (fit_width, zoom_pct) = (v.fit_width, v.zoom * 100.0);
    let manga_key = v.manga_key.clone();
    // Labels + saved positions for the fast chapter rail. The currently open
    // chapter always previews its live page; every other chapter previews the
    // position saved when it was last closed.
    let mut rail_labels: Vec<String> = Vec::with_capacity(pos_count);
    let mut rail_progress: Vec<(usize, usize)> = Vec::with_capacity(pos_count);
    for (i, c) in v.chapters.iter().enumerate() {
        rail_labels.push(c.name.clone());
        if i == pos {
            if !loading && error.is_none() && count > 0 {
                rail_progress.push((index, count));
            } else {
                rail_progress.push((0, 0));
            }
        } else {
            match app
                .store
                .reading_progress(&crate::store::chapter_progress_key(
                    &manga_key,
                    &c.id.to_string(),
                )) {
                Some(p) if p.pages > 0 => rail_progress.push((p.page.min(p.pages - 1), p.pages)),
                _ => rail_progress.push((0, 0)),
            }
        }
    }

    let mut close_clicked = false;
    egui::TopBottomPanel::top("viewer_top")
        .frame(
            egui::Frame::NONE
                .fill(viewer_bg())
                .inner_margin(egui::Margin::symmetric(10, 4)),
        )
        .show(ctx, |ui| {
            ui.spacing_mut().button_padding = Vec2::new(8.0, 2.5);
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
            ui.horizontal(|ui| {
                if ui.button("Close").clicked() {
                    close_clicked = true;
                }
                ui.add_space(4.0);
                // Bound the heading so a long title/chapter can never push the
                // zoom controls out of the window.
                let head = if chapter_name.is_empty() {
                    title.clone()
                } else {
                    format!("{title} · {chapter_name}")
                };
                let head_w = (ui.available_width() - 360.0).max(80.0);
                ui.add_sized(
                    [head_w, 18.0],
                    egui::Label::new(RichText::new(head).size(12.5).color(text())).truncate(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(muted(format!(
                        "{}/{} · ch {}/{} · {}{}",
                        index + 1,
                        count.max(1),
                        pos + 1,
                        pos_count.max(1),
                        if local { "offline" } else { "online" },
                        if loading {
                            " · loading"
                        } else if error.is_some() {
                            " · error"
                        } else {
                            ""
                        }
                    )));
                    if ui.button("Reset").clicked() {
                        app.set_reader_zoom(100.0);
                    }
                    if ui.button("+").clicked() {
                        app.set_reader_zoom((zoom_pct + 10.0).min(1000.0));
                    }
                    if ui.button("-").clicked() {
                        app.set_reader_zoom((zoom_pct - 10.0).max(5.0));
                    }
                    let mut pct = zoom_pct;
                    if ui
                        .add(
                            egui::DragValue::new(&mut pct)
                                .range(5.0..=1000.0)
                                .speed(1.0)
                                .suffix("%"),
                        )
                        .changed()
                    {
                        app.set_reader_zoom(pct);
                    }
                    let fit_label = if fit_width { "Fit width" } else { "Fit page" };
                    if ui.button(fit_label).clicked() {
                        app.set_reader_fit_width(!fit_width);
                    }
                });
            });
        });
    if close_clicked {
        app.close_viewer();
        return;
    }

    let active_pages = !loading && error.is_none() && count > 0;
    let mut goto_hover_rect: Option<Rect> = None;
    let mut chapter_retry_clicked = false;
    let bottom = egui::TopBottomPanel::bottom("viewer_bottom")
        .frame(
            egui::Frame::NONE
                .fill(viewer_bg())
                .inner_margin(egui::Margin::symmetric(10, 4)),
        )
        .show(ctx, |ui| {
            ui.spacing_mut().button_padding = Vec2::new(8.0, 2.5);
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(active_pages, egui::Button::new("Prev"))
                    .clicked()
                {
                    app.viewer_prev_page();
                }
                if ui
                    .add_enabled(active_pages, egui::Button::new("Next"))
                    .clicked()
                {
                    app.viewer_next_page();
                }
                ui.add_space(6.0);
                ui.label(muted("Page"));
                let goto = ui.add_enabled(
                    active_pages,
                    egui::TextEdit::singleline(&mut app.goto_page)
                        .hint_text("#")
                        .desired_width(48.0),
                )
                .on_hover_text("Type a page and press Enter · wheel up: next page · wheel down: previous page");
                goto_hover_rect = Some(goto.rect);
                let submit = active_pages
                    && (goto.has_focus() || goto.lost_focus())
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui
                    .add_enabled(active_pages, egui::Button::new(RichText::new("Go").size(11.5)))
                    .clicked()
                    || submit
                {
                    app.goto_page();
                }
                ui.label(muted(format!("of {}", count.max(1))));
                ui.add_space(6.0);
                if ui
                    .add_enabled(active_pages, egui::Button::new("Save page"))
                    .clicked()
                {
                    app.save_current_page();
                }
                if error.is_some() {
                    if ui.button("Retry").clicked() {
                        chapter_retry_clicked = true;
                    }
                }
                // Right side: compact chapter status, jump-rail shortcut and
                // chapter name. The page scrubber is opened from the page
                // itself (middle click), never from this indicator.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let ind_text = format!("Ch {}/{}", pos + 1, pos_count.max(1));
                    ui.label(RichText::new(ind_text).size(11.5).strong().color(accent()))
                        .on_hover_text("Chapter position · scroll over the Page # field to turn pages");
                    let now = ctx.input(|i| i.time);
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Chapters").size(11.0))
                                .small(),
                        )
                        .on_hover_text(
                            "Jump to any chapter — or move the mouse to the bottom edge",
                        )
                        .clicked()
                    {
                        app.chapter_rail.show(now);
                    }
                    let avail = ui.available_width().max(0.0);
                    if avail > 70.0 && !full_chapter_name.is_empty() {
                        ui.add_sized(
                            [(avail - 4.0).min(340.0), 18.0],
                            egui::Label::new(
                                RichText::new(truncate(&full_chapter_name, 58))
                                    .size(11.0)
                                    .color(muted_c()),
                            )
                            .truncate(),
                        )
                        .on_hover_text(full_chapter_name.clone());
                    }
                });
            });
        });
    let bottom_bar_top = bottom.response.rect.top();
    // Wheel over the Page # field turns pages: wheel up = next page, wheel
    // down = previous page (crossing a chapter boundary advances/returns to
    // the neighbouring chapter through the normal page-turn methods).
    if let Some(field) = goto_hover_rect {
        let hovered = ctx
            .input(|i| i.pointer.hover_pos())
            .map(|p| field.expand2(Vec2::new(18.0, 5.0)).contains(p))
            .unwrap_or(false);
        if hovered && active_pages {
            let scroll = ctx.input(|i| i.raw_scroll_delta.y);
            if !ctx.input(|i| i.modifiers.ctrl) {
                match crate::app::wheel_page_action(scroll) {
                    Some(crate::app::WheelPageAction::Next) => {
                        app.viewer_next_page();
                        ctx.request_repaint();
                    }
                    Some(crate::app::WheelPageAction::Previous) => {
                        app.viewer_prev_page();
                        ctx.request_repaint();
                    }
                    None => {}
                }
            }
        }
    }
    // Prev/Next at a chapter boundary or wheel chapter turns can replace the
    // viewer mid-frame. Finish this frame cleanly and draw the new state next.
    let still_same = app
        .viewer
        .as_ref()
        .map(|v| v.pos == pos && v.loading == loading && v.error.is_some() == error.is_some())
        .unwrap_or(false);
    if !still_same {
        ctx.request_repaint();
        return;
    }
    index = app.viewer.as_ref().map(|v| v.index).unwrap_or(index);

    // ---------------------------------------------------------- reader overlays
    let area = ctx.available_rect();
    let pointer = ctx.input(|i| i.pointer.hover_pos());
    let mut scrub_dragging = false;
    let mut pointer_on_overlay = false;
    let mut scrub_active = false;
    // The scrubber is never opened from a hovered label: it floats above the
    // bottom bar only after an explicit middle-click on the manga page.
    let scrub_anchor = Rect::from_center_size(
        egui::pos2(area.center().x, bottom_bar_top - 1.0),
        Vec2::new(560.0, 1.0),
    );
    if active_pages {
        let out = crate::reader::page_scrubber_overlay(
            ctx,
            egui::Id::new("kalak.page_scrubber"),
            &mut app.page_scrubber,
            scrub_anchor,
            count,
            index,
        );
        if let Some(page) = out.target_page {
            app.viewer_set_page(page);
        }
        scrub_dragging = out.dragging;
        scrub_active = out.open || out.dragging;
        if out.open {
            let popup = crate::reader::scrubber_popup_rect(scrub_anchor, ctx.screen_rect());
            if pointer.is_some_and(|p| popup.expand2(Vec2::new(5.0, 5.0)).contains(p)) {
                pointer_on_overlay = true;
            }
        }
    } else {
        app.page_scrubber.close();
    }
    if scrub_active {
        app.chapter_rail.hide();
    }
    let mut rail_out = crate::reader::ChapterRailOutput::default();
    if !scrub_active && pos_count > 1 {
        let items: Vec<crate::reader::ChapterRailItem<'_>> = rail_labels
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let (page, pages) = rail_progress.get(i).copied().unwrap_or((0, 0));
                if pages > 0 {
                    crate::reader::ChapterRailItem::with_progress(label, page, pages)
                } else {
                    crate::reader::ChapterRailItem::new(label)
                }
            })
            .collect();
        let live_index = app.viewer.as_ref().map(|v| v.index).unwrap_or(index);
        rail_out = crate::reader::chapter_rail(
            ctx,
            egui::Id::new("kalak.chapter_rail"),
            &mut app.chapter_rail,
            area,
            bottom_bar_top,
            &items,
            pos,
        );
        if rail_out.visible || rail_out.dragging {
            if let Some(rr) =
                crate::reader::chapter_rail_rect(area, bottom_bar_top, pos_count)
            {
                if pointer.is_some_and(|p| rr.expand2(Vec2::new(6.0, 4.0)).contains(p)) {
                    pointer_on_overlay = true;
                }
            }
        }
        let _ = live_index;
    }
    let pending_jump = rail_out.committed;
    let blocked = scrub_dragging || rail_out.dragging || pointer_on_overlay;

    index = app.viewer.as_ref().map(|v| v.index).unwrap_or(index);
    let current = app
        .viewer
        .as_ref()
        .and_then(|v| v.pages.get(v.index).cloned());
    let previous_page = app
        .viewer
        .as_ref()
        .filter(|v| v.index > 0)
        .and_then(|v| v.pages.get(v.index - 1).cloned());
    let next_pages: Vec<crate::app::PageSrc> = app
        .viewer
        .as_ref()
        .map(|v| {
            (1..=2)
                .filter_map(|o| v.pages.get(v.index + o).cloned())
                .collect()
        })
        .unwrap_or_default();
    // Request the visible page FIRST, then prefetch neighbours. The old order
    // queued the next pages ahead of the current one, making turns feel slow.
    let mut current_tex = None;
    let mut page_state = None;
    if active_pages {
        if let Some(src) = &current {
            current_tex = app.page_tex(src);
            if current_tex.is_none() {
                page_state = app.page_status(src);
            }
            if let Some(prev) = &previous_page {
                let _ = app.page_tex(prev);
            }
            for p in &next_pages {
                let _ = app.page_tex(p);
            }
        }
    }

    let mut retry_page_src: Option<crate::app::PageSrc> = None;
    let mut retry_chapter_clicked = false;
    let mut area = Rect::NOTHING;
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(viewer_bg()))
        .show(ctx, |ui| {
            area = ui.available_rect_before_wrap();
            let resp = ui.allocate_rect(area, Sense::click_and_drag());
            let time = ui.input(|i| i.time);

            if loading {
                crate::reader::paint_loading(
                    ui.painter(),
                    area,
                    time,
                    None,
                    "Loading chapter",
                    &format!(
                        "{} · resolving page list…",
                        if chapter_name.is_empty() {
                            title.as_str()
                        } else {
                            chapter_name.as_str()
                        }
                    ),
                );
                return;
            }
            if let Some(err) = &error {
                paint_reader_error(
                    ui.painter(),
                    area,
                    "This chapter could not be opened",
                    err,
                    "Click anywhere to retry",
                );
                if resp.clicked() {
                    retry_chapter_clicked = true;
                }
                return;
            }
            let Some(src) = current.clone() else {
                paint_reader_error(
                    ui.painter(),
                    area,
                    "No pages found",
                    "This chapter returned an empty page list.",
                    "Click anywhere to retry",
                );
                if resp.clicked() {
                    retry_chapter_clicked = true;
                }
                return;
            };
            let Some(tex) = current_tex.as_ref() else {
                match &page_state {
                    Some(crate::images::ImageStatus::Failed(reason)) => {
                        paint_reader_error(
                            ui.painter(),
                            area,
                            &format!("Page {} could not be loaded", index + 1),
                            reason,
                            "Click anywhere to retry this page",
                        );
                        if resp.clicked() {
                            retry_page_src = Some(src.clone());
                        }
                    }
                    Some(crate::images::ImageStatus::Loading(info)) => {
                        crate::reader::paint_loading(
                            ui.painter(),
                            area,
                            time,
                            info.fraction(),
                            &format!("Loading page {} of {}", index + 1, count),
                            &loading_detail(info),
                        );
                    }
                    None => {
                        crate::reader::paint_loading(
                            ui.painter(),
                            area,
                            time,
                            None,
                            &format!("Loading page {} of {}", index + 1, count),
                            "Preparing request…",
                        );
                    }
                }
                return;
            };

            let img = tex.size_vec2();
            if img.x < 2.0 || img.y < 2.0 {
                return;
            }

            let (fit_width, mut zoom, mut offset) = app
                .viewer
                .as_ref()
                .map(|v| (v.fit_width, v.zoom, v.offset))
                .unwrap_or((true, 1.0, Vec2::ZERO));

            // --- stable page scale
            //
            // `zoom` is a multiplier over a scale that is computed ONCE per
            // chapter and viewport. Re-fitting every page made pages with a
            // different resolution change size while reading; this keeps them
            // at the same pixels-per-pixel until the user zooms or resizes.
            let view = area.size();
            let (mut base, prev_view, prev_fit) = app
                .viewer
                .as_ref()
                .map(|v| (v.base_scale, v.base_view, v.base_fit))
                .unwrap_or((0.0, Vec2::ZERO, fit_width));
            if base <= 0.0 || prev_view.x <= 0.0 || prev_fit != fit_width {
                base = if fit_width {
                    area.width() / img.x
                } else {
                    (area.width() / img.x).min(area.height() / img.y)
                };
            } else if (view.x - prev_view.x).abs() > 0.5 || (view.y - prev_view.y).abs() > 0.5 {
                // Scale with the window instead of re-fitting to one page.
                let ratio = if fit_width {
                    view.x / prev_view.x
                } else {
                    (view.x / prev_view.x).min(view.y / prev_view.y)
                };
                base *= ratio;
            }
            let old_scale = base * zoom;

            // --- input (never while an overlay owns the pointer)
            let mut zoom_factor = 1.0f32;
            if !blocked && resp.hovered() {
                let (scroll, pinch) = ui.input(|i| (i.raw_scroll_delta.y, i.zoom_delta()));
                if scroll.abs() > 0.0 {
                    zoom_factor *= (scroll * 0.0025).exp();
                }
                if (pinch - 1.0).abs() > 1e-4 {
                    zoom_factor *= pinch;
                }
            }
            if !blocked {
                if let Some(mt) = ctx.multi_touch() {
                    zoom_factor *= mt.zoom_delta;
                    offset += mt.translation_delta;
                }
            }
            if !blocked && resp.dragged() {
                offset += resp.drag_delta();
            }
            // Page-turn zones: the left/right third. A fast left/right click
            // pair is two page turns, not a double-click zoom.
            let third = area.width() / 3.0;
            let in_turn_zone = |p: egui::Pos2| {
                p.x < area.left() + third || p.x > area.right() - third
            };
            if !blocked && resp.double_clicked() && app.store.cfg.reader_double_click_zoom {
                if let Some(pos) = resp.interact_pointer_pos() {
                    if !in_turn_zone(pos) {
                        zoom = if zoom > 1.35 { 1.0 } else { 2.5 };
                        offset = Vec2::ZERO;
                    }
                }
            }

            zoom = (zoom * zoom_factor).clamp(0.05, 10.0);
            let new_scale = base * zoom;

            if (zoom_factor - 1.0).abs() > 1e-4 {
                if let Some(ptr) = resp.hover_pos() {
                    let centre = area.center().to_vec2();
                    let before = (ptr.to_vec2() - centre - offset) / old_scale;
                    offset = ptr.to_vec2() - centre - before * new_scale;
                }
            }

            let size = img * new_scale;
            let max_x = ((size.x - area.width()) * 0.5).max(0.0);
            let max_y = ((size.y - area.height()) * 0.5).max(0.0);
            offset.x = offset.x.clamp(-max_x, max_x);
            offset.y = offset.y.clamp(-max_y, max_y);

            let rect = Rect::from_center_size(area.center() + offset, size);
            ui.painter().image(
                tex.id(),
                rect,
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );

            if let Some(v) = app.viewer.as_mut() {
                v.fit_width = fit_width;
                v.zoom = zoom;
                v.offset = offset;
                v.base_scale = base;
                v.base_view = view;
                v.base_fit = fit_width;
            }
            // Keep the reader zoom between pages/chapters and across restarts.
            app.remember_zoom(zoom);
            app.remember_fit_width(fit_width);

            // Keyboard paging is disabled while typing in the page box or while
            // dragging an overlay; click paging is disabled when an overlay owns
            // the pointer.
            let typing = ctx.wants_keyboard_input();
            let (prev, next) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::ArrowUp),
                    i.key_pressed(egui::Key::ArrowRight)
                        || i.key_pressed(egui::Key::Space)
                        || i.key_pressed(egui::Key::ArrowDown),
                )
            });
            let allow_keys = !typing && !scrub_dragging && !rail_out.dragging;
            let click_turn = if blocked {
                None
            } else {
                resp.clicked().then(|| resp.interact_pointer_pos()).flatten()
            };
            // Middle section of the page = the page scrubber. It opens only on
            // this explicit click, never from hovering a label, and the
            // overlay fades itself out after two idle seconds.
            if !blocked && resp.clicked() {
                if let Some(p) = resp.interact_pointer_pos() {
                    if p.x >= area.left() + third && p.x <= area.right() - third {
                        app.toggle_page_scrubber(time);
                        ctx.request_repaint();
                    }
                }
            }
            if (allow_keys && prev) || click_turn.map(|p| p.x < area.left() + third).unwrap_or(false) {
                app.viewer_prev_page();
            } else if (allow_keys && next)
                || click_turn.map(|p| p.x > area.right() - third).unwrap_or(false)
            {
                app.viewer_next_page();
            }
        });
    let _ = area;

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.close_viewer();
        return;
    }
    if let Some(src) = retry_page_src {
        app.retry_page(&src);
    }
    if retry_chapter_clicked || chapter_retry_clicked {
        app.retry_viewer_chapter();
    }
    if let Some(next_ch) = pending_jump {
        app.jump_to_chapter(next_ch);
    }
}

// ----------------------------------------------------------------------- widgets

pub fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn titlecase(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn short_pkg(pkg: &str) -> String {
    pkg.rsplit('.').next().unwrap_or(pkg).to_string()
}

fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn toasts(app: &Kalak, ctx: &egui::Context) {
    if app.toasts.is_empty() {
        return;
    }
    let now = ctx.input(|i| i.time);
    let mut y = ctx.screen_rect().bottom() - 16.0;
    for t in app.toasts.iter().rev().take(4) {
        let age = (now - t.born) as f32;
        let alpha = (1.0 - (age / 5.0)).clamp(0.0, 1.0);
        if alpha <= 0.01 {
            continue;
        }
        let color = if t.error { accent() } else { ok() };
        let galley = ctx.fonts(|f| {
            f.layout_no_wrap(
                t.text.clone(),
                egui::FontId::proportional(12.5),
                Color32::from_rgba_unmultiplied(
                    color.r(),
                    color.g(),
                    color.b(),
                    (alpha * 255.0) as u8,
                ),
            )
        });
        let pad = Vec2::new(11.0, 7.0);
        let size = galley.size() + pad * 2.0;
        let rect = Rect::from_min_size(
            egui::pos2(ctx.screen_rect().right() - size.x - 14.0, y - size.y),
            size,
        );
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::new(("toast", t.born as i64, &t.text)),
        ));
        painter.rect_filled(
            rect,
            CornerRadius::same(8),
            Color32::from_rgba_unmultiplied(24, 24, 30, (alpha * 235.0) as u8),
        );
        painter.galley(rect.min + pad, galley, color);
        y = rect.top() - 6.0;
    }
}

// -- offline detail ----------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OfflineRowLayout {
    Wide,
    Narrow,
    Tiny,
}

/// Deterministic offline row geometry from width alone (mirrors
/// `chapter_row_metrics` so `show_rows` and the painted rows always agree).
fn offline_row_metrics(width: f32) -> (OfflineRowLayout, f32) {
    if width >= 640.0 {
        (OfflineRowLayout::Wide, 58.0)
    } else if width >= 190.0 {
        (OfflineRowLayout::Narrow, 58.0)
    } else {
        (OfflineRowLayout::Tiny, 80.0)
    }
}

struct OfflineRow {
    id: i64,
    name: String,
    number: f32,
    page_count: i32,
    url: String,
    local: Option<crate::store::LocalChapter>,
}

impl OfflineRow {
    fn remote(&self) -> crate::store::RemoteChapter {
        crate::store::RemoteChapter {
            id: self.id,
            name: self.name.clone(),
            number: self.number,
            page_count: self.page_count,
            url: self.url.clone(),
        }
    }
}

/// Click result of an offline row. Nothing is cloned unless the click happens.
enum OfflineAction {
    ReadLocal(crate::store::LocalChapter),
    DeleteLocal { chapter_id: i64, name: String },
    DownloadRemote(crate::store::RemoteChapter),
    ReadRemote(crate::store::RemoteChapter),
    MarkPreviousRead(i64),
}

struct OfflineRowView<'a> {
    row: &'a OfflineRow,
    folder_import: bool,
    can_read_remote: bool,
    progress: Option<crate::store::ReadingProgress>,
    marked_read: bool,
    is_latest: bool,
    /// First page of a downloaded .cbz, when available.
    thumb: Option<&'a egui::TextureHandle>,
}

/// Build the offline chapter list once per frame in O(n): remote chapters
/// deduplicated by id and case-folded name, with downloaded files attached to
/// their matching row. Replaces the old O(n^2) scan and per-row clones.
fn offline_rows(entry: &LibraryEntry) -> Vec<OfflineRow> {
    use std::collections::HashMap;
    fn id_of(url: &str, name: &str) -> i64 {
        if url.is_empty() {
            crate::native::hash_id(name)
        } else {
            crate::native::hash_id(url)
        }
    }
    let mut rows: Vec<OfflineRow> = Vec::with_capacity(entry.remote.len() + entry.chapters.len());
    let mut by_id: HashMap<i64, usize> = HashMap::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for c in &entry.remote {
        let id = if c.id != 0 {
            c.id
        } else {
            id_of(&c.url, &c.name)
        };
        let folded = if c.name.is_empty() {
            String::new()
        } else {
            c.name.to_lowercase()
        };
        if by_id.contains_key(&id) || (!folded.is_empty() && by_name.contains_key(&folded)) {
            continue;
        }
        let idx = rows.len();
        rows.push(OfflineRow {
            id,
            name: c.name.clone(),
            number: c.number,
            page_count: c.page_count,
            url: c.url.clone(),
            local: None,
        });
        by_id.insert(id, idx);
        if !folded.is_empty() {
            by_name.insert(folded, idx);
        }
    }
    for l in &entry.chapters {
        let folded = if l.name.is_empty() {
            String::new()
        } else {
            l.name.to_lowercase()
        };
        let found = by_id.get(&l.id).copied().or_else(|| {
            if folded.is_empty() {
                None
            } else {
                by_name.get(&folded).copied()
            }
        });
        if let Some(idx) = found {
            rows[idx].local = Some(l.clone());
            if rows[idx].number == 0.0 {
                rows[idx].number = l.number;
            }
        } else {
            let idx = rows.len();
            rows.push(OfflineRow {
                id: l.id,
                name: l.name.clone(),
                number: l.number,
                page_count: l.pages as i32,
                url: String::new(),
                local: Some(l.clone()),
            });
            by_id.insert(l.id, idx);
            if !folded.is_empty() {
                by_name.insert(folded, idx);
            }
        }
    }
    rows.sort_by(|a, b| {
        b.number
            .partial_cmp(&a.number)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    rows
}

fn offline_context_menu(
    response: &egui::Response,
    row: &OfflineRow,
    action: &mut Option<OfflineAction>,
) {
    response.context_menu(|ui| {
        ui.label(
            RichText::new(truncate(&row.name, 46))
                .size(11.5)
                .color(accent()),
        );
        ui.separator();
        if ui
            .button("Mark previous chapters as read")
            .on_hover_text("Gray out every chapter before this one")
            .clicked()
        {
            *action = Some(OfflineAction::MarkPreviousRead(row.id));
            ui.close_menu();
        }
    });
}

fn offline_action_widgets(
    ui: &mut egui::Ui,
    view: &OfflineRowView<'_>,
    read: bool,
    show_meta: bool,
    action: &mut Option<OfflineAction>,
    track_left: &mut f32,
) {
    let row = view.row;
    if let Some(local) = row.local.as_ref() {
        if !view.folder_import {
            let menu = egui::menu::menu_custom_button(
                ui,
                row_button_widget("More", false, read),
                |ui| {
                    if ui.button("Delete downloaded chapter…").clicked() {
                        *action = Some(OfflineAction::DeleteLocal {
                            chapter_id: local.id,
                            name: local.name.clone(),
                        });
                        ui.close_menu();
                    }
                },
            );
            *track_left = (*track_left).min(menu.response.rect.left());
            offline_context_menu(&menu.response, row, action);
        }
        let rd = ui.add(row_button_widget("Read", !read, read));
        *track_left = (*track_left).min(rd.rect.left());
        offline_context_menu(&rd, row, action);
        if rd.clicked() {
            *action = Some(OfflineAction::ReadLocal(local.clone()));
        }
        if show_meta {
            let resp = ui.label(
                RichText::new("offline")
                    .size(10.5)
                    .color(row_meta_color(true, read)),
            );
            *track_left = (*track_left).min(resp.rect.left());
        }
    } else {
        let dl = ui.add(row_button_widget("Download", false, read));
        *track_left = (*track_left).min(dl.rect.left());
        offline_context_menu(&dl, row, action);
        if dl.clicked() {
            *action = Some(OfflineAction::DownloadRemote(row.remote()));
        }
        if view.can_read_remote {
            let rd = ui.add(row_button_widget("Read", !read, read));
            *track_left = (*track_left).min(rd.rect.left());
            offline_context_menu(&rd, row, action);
            if rd.clicked() {
                *action = Some(OfflineAction::ReadRemote(row.remote()));
            }
        }
        if show_meta && row.page_count > 0 {
            let resp = ui.label(
                RichText::new(format!("{}p", row.page_count))
                    .size(10.5)
                    .color(row_meta_color(false, read)),
            );
            *track_left = (*track_left).min(resp.rect.left());
        }
    }
}

/// Offline chapter card: CBZ thumbnail / chapter number, title + last-page
/// pill, and the original Read / Download / More (delete download) actions.
/// Opened chapters use the same gray-out and latest-read accent as online rows.
fn offline_chapter_row(ui: &mut egui::Ui, view: &OfflineRowView<'_>) -> Option<OfflineAction> {
    let width = ui.available_width().max(1.0);
    let (layout, height) = offline_row_metrics(width);
    let row = view.row;
    let read = view.progress.is_some() || view.marked_read;
    let mut action: Option<OfflineAction> = None;

    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let surface = ui.interact(
        rect,
        ui.id().with(("offline-chapter-surface", row.id)),
        Sense::click(),
    );
    let hovered = surface.hovered();
    offline_context_menu(&surface, row, &mut action);
    let painter = ui.painter().clone();
    paint_row_surface(&painter, rect, read, hovered, view.is_latest, height, 7);

    let paint_thumb = |ui: &egui::Ui, thumb_rect: Rect| match view.thumb {
        Some(t) => {
            egui::Image::new(egui::load::SizedTexture::new(t.id(), thumb_rect.size()))
                .corner_radius(CornerRadius::same(4))
                .fit_to_exact_size(thumb_rect.size())
                .paint_at(ui, thumb_rect);
        }
        None => {
            let box_fill = if read {
                mix_color(card_hover(), bg(), 0.45)
            } else {
                card_hover()
            };
            ui.painter()
                .rect_filled(thumb_rect, CornerRadius::same(4), box_fill);
            ui.painter().text(
                thumb_rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("{}", row.number),
                egui::FontId::proportional(11.0),
                if read {
                    mix_color(muted_c(), card(), 0.30)
                } else {
                    muted_c()
                },
            );
        }
    };

    match layout {
        OfflineRowLayout::Wide => {
            let thumb_rect = Rect::from_min_size(
                egui::pos2(rect.left() + 9.0, rect.center().y - 22.0),
                Vec2::new(34.0, 44.0),
            );
            paint_thumb(ui, thumb_rect);
            let content = Rect::from_min_max(
                egui::pos2(thumb_rect.right() + 10.0, rect.top() + 5.0),
                egui::pos2(
                    (rect.right() - 9.0).max(thumb_rect.right() + 12.0),
                    rect.bottom() - 5.0,
                ),
            );
            let mut group_left = content.right();
            {
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(content)
                        .layout(Layout::right_to_left(Align::Center))
                        .id_salt(("offline-chapter-actions", row.id)),
                );
                child.spacing_mut().button_padding = Vec2::new(8.0, 2.0);
                child.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
                offline_action_widgets(
                    &mut child,
                    view,
                    read,
                    true,
                    &mut action,
                    &mut group_left,
                );
            }
            let title_right = (group_left - 10.0)
                .max(content.left() + 24.0)
                .min(content.right());
            let title_rect = Rect::from_min_max(
                egui::pos2(content.left(), content.top()),
                egui::pos2(title_right, content.bottom()),
            );
            paint_chapter_heading(
                ui,
                &painter,
                title_rect,
                &row.name,
                None,
                read,
                view.progress,
            );
        }
        OfflineRowLayout::Narrow => {
            let thumb_rect = Rect::from_min_size(
                egui::pos2(rect.left() + 9.0, rect.center().y - 22.0),
                Vec2::new(34.0, 44.0),
            );
            paint_thumb(ui, thumb_rect);
            let content = Rect::from_min_max(
                egui::pos2(thumb_rect.right() + 10.0, rect.top() + 6.0),
                egui::pos2(
                    (rect.right() - 9.0).max(thumb_rect.right() + 12.0),
                    rect.bottom() - 6.0,
                ),
            );
            let line1 = Rect::from_min_max(
                content.min,
                egui::pos2(content.right(), content.top() + 20.0),
            );
            paint_chapter_heading(
                ui,
                &painter,
                line1,
                &row.name,
                None,
                read,
                view.progress,
            );
            let actions = Rect::from_min_size(
                egui::pos2(content.left(), line1.bottom() + 4.0),
                Vec2::new(content.width(), 22.0),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(actions)
                    .layout(Layout::right_to_left(Align::Center))
                    .id_salt(("offline-chapter-actions", row.id)),
            );
            child.spacing_mut().button_padding = Vec2::new(7.0, 2.0);
            child.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
            let mut unused = 0.0;
            offline_action_widgets(
                &mut child,
                view,
                read,
                content.width() >= 210.0,
                &mut action,
                &mut unused,
            );
        }
        OfflineRowLayout::Tiny => {
            let content = Rect::from_min_max(
                egui::pos2(rect.left() + 10.0, rect.top() + 5.0),
                egui::pos2(
                    (rect.right() - 10.0).max(rect.left() + 12.0),
                    rect.bottom() - 3.0,
                ),
            );
            let line1 = Rect::from_min_max(
                content.min,
                egui::pos2(content.right(), content.top() + 20.0),
            );
            paint_chapter_heading(
                ui,
                &painter,
                line1,
                &row.name,
                None,
                read,
                view.progress,
            );
            let line2 = Rect::from_min_size(
                egui::pos2(content.left(), line1.bottom() + 4.0),
                Vec2::new(content.width(), 22.0),
            );
            {
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(line2)
                        .layout(Layout::right_to_left(Align::Center))
                        .id_salt(("offline-chapter-actions", row.id)),
                );
                child.spacing_mut().button_padding = Vec2::new(6.0, 2.0);
                child.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                let mut unused = 0.0;
                offline_action_widgets(&mut child, view, read, false, &mut action, &mut unused);
            }
            let line3 = Rect::from_min_size(
                egui::pos2(content.left(), line2.bottom() + 4.0),
                Vec2::new(content.width(), 22.0),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(line3)
                    .layout(Layout::right_to_left(Align::Center))
                    .id_salt(("offline-chapter-actions-meta", row.id)),
            );
            child.spacing_mut().button_padding = Vec2::new(6.0, 2.0);
            child.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
            if let Some(meta) = row_meta_text(row.page_count, row.local.is_some()) {
                let _ = child.label(
                    RichText::new(meta)
                        .size(10.5)
                        .color(row_meta_color(row.local.is_some(), read)),
                );
            }
        }
    }
    action
}

/// Bounded offline overview: cover + author/meta/actions/download range in a
/// fixed height budget with internal scrolling, so the chapter list below is
/// never pushed off short or narrow windows.
fn offline_overview_panel(
    app: &mut Kalak,
    ui: &mut egui::Ui,
    entry: &LibraryEntry,
    key: &str,
    plan: OverviewPlan,
) {
    let width = ui.available_width();
    let height = plan.height.max(1.0);
    let compact = plan.mode == OverviewMode::Compact;
    let cover_h = if compact {
        (height - 12.0).clamp(32.0, 112.0)
    } else {
        176.0
    };
    let cover_w = if compact {
        (cover_h * 0.72).max(24.0)
    } else {
        124.0
    };
    ui.allocate_ui_with_layout(
        Vec2::new(width, height),
        Layout::top_down(Align::Min),
        |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("offline-overview", key))
                .max_height(height)
                .min_scrolled_height(0.0)
                .min_scrolled_width(0.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.set_width(ui.available_width());
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| {
                            ui.set_width(cover_w);
                            let tex = app.thumb(key, entry.manga_id, &entry.thumb_url);
                            let (rect, _) = ui.allocate_exact_size(
                                Vec2::new(cover_w, cover_h),
                                Sense::hover(),
                            );
                            match tex {
                                Some(t) => {
                                    egui::Image::new(egui::load::SizedTexture::new(
                                        t.id(),
                                        rect.size(),
                                    ))
                                    .corner_radius(CornerRadius::same(if compact { 6 } else { 8 }))
                                    .fit_to_exact_size(rect.size())
                                    .paint_at(ui, rect);
                                }
                                None => {
                                    paint_cover_state(ui, app, rect, key, &entry.thumb_url);
                                }
                            }
                        });
                        ui.add_space(if compact { 2.0 } else { 6.0 });
                        ui.vertical(|ui| {
                            let right_w = ui.available_width().max(80.0);
                            ui.set_max_width(right_w);
                            if !entry.author.is_empty() {
                                ui.label(
                                    RichText::new(truncate(
                                        &entry.author,
                                        if compact { 64 } else { 80 },
                                    ))
                                    .size(if compact { 11.5 } else { 12.5 })
                                    .color(muted_c()),
                                );
                            }
                            let mut meta = format!(
                                "{} chapters known · {} downloaded",
                                entry.remote.len(),
                                entry.chapters.len()
                            );
                            if entry.favorite {
                                meta.push_str(" · favorite");
                            }
                            if !entry.source_name.is_empty() {
                                meta = format!("{} · {meta}", entry.source_name);
                            }
                            ui.label(RichText::new(truncate(&meta, 96)).size(11.0).color(muted_c()));

                            ui.add_space(if compact { 2.0 } else { 4.0 });
                            ui.scope(|ui| {
                                ui.spacing_mut().button_padding =
                                    Vec2::new(if compact { 7.0 } else { 9.0 }, 3.0);
                                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                                ui.horizontal_wrapped(|ui| {
                                    if !entry.imported && ui.button("Refresh chapters").clicked() {
                                        app.refresh_offline();
                                    }
                                    if !entry.chapters.is_empty() && ui.button("Read").clicked() {
                                        let ch = entry.chapters[0].clone();
                                        app.read_local_chapter(entry, &ch);
                                    }
                                    let groups = app.store.cfg.groups.clone();
                                    let assigned = entry.groups.clone();
                                    ui.menu_button("Groups", |ui| {
                                        if groups.is_empty() {
                                            ui.label(muted("no groups yet"));
                                        }
                                        for g in &groups {
                                            let mut on = assigned.iter().any(|x| x == g);
                                            if ui.checkbox(&mut on, g).changed() {
                                                app.toggle_entry_group(&entry.key, g);
                                            }
                                        }
                                        ui.separator();
                                        if ui.button("New group…").clicked() {
                                            app.show_new_group = true;
                                            app.tab = Tab::Library;
                                            app.offline_open = None;
                                        }
                                    });
                                    if ui.button("Delete manga…").clicked() {
                                        app.ask_remove_manga(entry.key.clone());
                                    }
                                    if app.offline_loading {
                                        ui.spinner();
                                    }
                                });
                            });

                            if !entry.imported {
                                ui.add_space(2.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                                    ui.label(RichText::new("Download range").size(12.0).color(text()));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut app.range_from)
                                            .hint_text("from")
                                            .desired_width(52.0),
                                    );
                                    ui.label(muted("–"));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut app.range_to)
                                            .hint_text("to")
                                            .desired_width(52.0),
                                    );
                                    if ui.button("Download range").clicked() {
                                        app.download_range(key);
                                    }
                                    if ui.small_button("Latest 10").clicked() {
                                        let nums: Vec<f32> =
                                            entry.remote.iter().map(|c| c.number).collect();
                                        if let Some((lo, hi)) = latest_ten_range(&nums) {
                                            app.range_from = format!("{lo}");
                                            app.range_to = format!("{hi}");
                                        }
                                    }
                                });
                            }

                            if !entry.genres.is_empty() {
                                ui.add_space(if compact { 1.0 } else { 2.0 });
                                ui.scope(|ui| {
                                    ui.spacing_mut().button_padding = Vec2::new(8.0, 2.0);
                                    egui::ScrollArea::vertical()
                                        .id_salt(("offline-tags", key))
                                        .max_height(if compact { 24.0 } else { 50.0 })
                                        .min_scrolled_height(0.0)
                                        .min_scrolled_width(0.0)
                                        .auto_shrink([false, true])
                                        .show(ui, |ui| {
                                            ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                                            ui.horizontal_wrapped(|ui| {
                                                for g in entry.genres.iter().take(14) {
                                                    let _ = tag_chip(
                                                        ui,
                                                        &crate::tags::display_tag(g),
                                                        false,
                                                    );
                                                }
                                                if entry.genres.len() > 14 {
                                                    ui.label(muted(format!(
                                                        "+{} more",
                                                        entry.genres.len() - 14
                                                    )));
                                                }
                                            });
                                        });
                                });
                            }
                        });
                    });
                });
        },
    );
}

/// Detail view for a saved manga: works entirely from the stored snapshot, so
/// it opens instantly and offline. The snapshot is filled when the manga is
/// favorited/downloaded and refreshed automatically when it is stale.
fn offline_detail(app: &mut Kalak, ui: &mut egui::Ui) {
    let Some(key) = app.offline_open.clone() else {
        return;
    };
    let Some(entry) = app.store.library.get(&key).cloned() else {
        app.offline_open = None;
        return;
    };

    ui.horizontal(|ui| {
        if ui.button("Back").clicked() {
            app.offline_open = None;
            return;
        }
        ui.add_space(4.0);
        let title_w = (ui.available_width() - 2.0).max(0.0);
        if title_w > 4.0 {
            ui.add_sized(
                [title_w, 24.0],
                egui::Label::new(heading(&entry.title, 18.0)).truncate(),
            )
            .on_hover_ui(|ui| {
                ui.set_max_width(360.0);
                ui.label(RichText::new(&entry.title).size(12.5).color(text()));
            });
        }
    });
    if app.offline_open.is_none() {
        return;
    }

    ui.spacing_mut().item_spacing.y = 0.0;
    ui.add_space(4.0);
    let pref_id = ui.make_persistent_id(("offline-overview-pref", &key));
    let pref = match ui.data_mut(|d| *d.get_temp_mut_or(pref_id, 0u8)) {
        1 => OverviewPref::Open,
        2 => OverviewPref::Collapsed,
        _ => OverviewPref::Auto,
    };
    let plan = plan_detail(ui.available_width(), ui.available_height(), pref);
    if let Some(overview) = plan.overview {
        offline_overview_panel(app, ui, &entry, &key, overview);
        ui.add_space(OVERVIEW_GAP);
    }

    let rows = offline_rows(&entry);
    let has_rows = !rows.is_empty();
    let progress_prefix = format!("{}|chapter:", key.trim());
    let mut latest_progress_key: Option<String> = None;
    let mut latest_seen = i64::MIN;
    for (k, p) in &app.store.progress {
        if k.starts_with(&progress_prefix) {
            if p.updated_at >= latest_seen {
                latest_seen = p.updated_at;
                latest_progress_key = Some(k.clone());
            }
        }
    }
    // Count visible rows only; a chapter may have progress and/or a manual
    // mark under its remote id and under a different local download id.
    let read_saved = rows
        .iter()
        .filter(|row| {
            let remote_key = crate::store::chapter_progress_key(&key, &row.id.to_string());
            let local_key = row.local.as_ref().filter(|l| l.id != row.id).map(|l| {
                crate::store::chapter_progress_key(&key, &l.id.to_string())
            });
            let has_progress = app.store.progress.contains_key(&remote_key)
                || local_key
                    .as_ref()
                    .is_some_and(|k| app.store.progress.contains_key(k));
            let has_mark = app.store.is_chapter_marked_read(&remote_key)
                || local_key
                    .as_ref()
                    .is_some_and(|k| app.store.is_chapter_marked_read(k));
            has_progress || has_mark
        })
        .count();
    let manual_marks = app.store.manual_read_count(&key);

    let mut toggle_overview = false;
    let mut toggle_order = false;
    let mut reset_marks = false;
    let reversed = app.store.cfg.chapters_reversed;
    let overview_shown = plan.overview.is_some();
    let offline_loading = app.offline_loading;
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), CHAPTERS_HEADER_H),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_height(CHAPTERS_HEADER_H);
            ui.label(heading("Chapters", 14.5));
            let narrow = ui.available_width() < 420.0;
            if narrow {
                ui.label(muted(format!("{} ch", rows.len())));
            } else {
                ui.label(muted(format!("{} chapters", rows.len())));
            }
            if read_saved > 0 && (!narrow || ui.available_width() > 130.0) {
                ui.label(muted(format!("· {read_saved} read")));
            }
            if offline_loading {
                ui.spinner();
                if !narrow {
                    ui.label(muted("fetching the latest chapter list…"));
                }
            } else if !has_rows {
                ui.label(muted("no chapters saved yet"));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if manual_marks > 0
                    && ui
                        .small_button("Reset grayed chapters")
                        .on_hover_text(
                            "Clear chapters grayed with the context menu; saved reading positions stay",
                        )
                        .clicked()
                {
                    reset_marks = true;
                }
                let order_label = if reversed {
                    "Reset order"
                } else {
                    "First chapter first"
                };
                if ui
                    .small_button(order_label)
                    .on_hover_text(if reversed {
                        "Restore the normal chapter order"
                    } else {
                        "Flip the list so the first chapter is at the top"
                    })
                    .clicked()
                {
                    toggle_order = true;
                }
                let label = if overview_shown {
                    "Hide overview"
                } else {
                    "Show overview"
                };
                if ui.small_button(label).clicked() {
                    toggle_overview = true;
                }
            });
        },
    );
    if toggle_overview {
        let next: u8 = if overview_shown { 2 } else { 1 };
        ui.data_mut(|d| d.insert_temp(pref_id, next));
    }
    if toggle_order {
        app.set_chapters_reversed(!reversed);
    }
    if reset_marks {
        app.reset_read_marks(&key);
    }

    let list_w = ui.available_width();
    let list_h = ui.available_height().max(0.0);
    if list_h <= 1.0 {
        return;
    }
    if !has_rows {
        ui.allocate_ui_with_layout(
            Vec2::new(list_w, list_h),
            Layout::top_down(Align::Center),
            |ui| {
                ui.add_space((list_h * 0.18).min(36.0));
                if offline_loading {
                    ui.spinner();
                    ui.add_space(6.0);
                    ui.label(muted("Loading chapters…"));
                } else {
                    ui.label(RichText::new("No chapters saved yet").size(13.0).color(text()));
                    ui.add_space(4.0);
                    ui.label(muted(
                        "Press Refresh chapters to fetch the list from the site, or download chapters from Browse.",
                    ));
                }
            },
        );
        return;
    }

    let row_h = offline_row_metrics(list_w).1;
    let action = ui
        .allocate_ui_with_layout(
            Vec2::new(list_w, list_h),
            Layout::top_down(Align::Min),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(0.0, CHAPTER_ROW_GAP);
                ui.set_clip_rect(ui.clip_rect().intersect(ui.max_rect()));
                let latest = latest_progress_key.as_deref();
                let count = rows.len();
                egui::ScrollArea::vertical()
                    .id_salt(("offline-chapters", reversed))
                    .auto_shrink([false, false])
                    .max_height(list_h)
                    .min_scrolled_height(0.0)
                    .min_scrolled_width(0.0)
                    .show_rows(ui, row_h, rows.len(), |ui, range| {
                        let mut clicked: Option<OfflineAction> = None;
                        for i in range {
                            let row = &rows[if reversed { count - 1 - i } else { i }];
                            // Progress can be saved under the remote id (online
                            // read) or the local download id (offline read).
                            let mut progress_key =
                                crate::store::chapter_progress_key(&key, &row.id.to_string());
                            let mut progress = app.store.reading_progress(&progress_key);
                            if let Some(local) = row.local.as_ref() {
                                if local.id != row.id {
                                    let local_key = crate::store::chapter_progress_key(
                                        &key,
                                        &local.id.to_string(),
                                    );
                                    if let Some(saved) = app.store.reading_progress(&local_key) {
                                        // A chapter may have positions under both its
                                        // online and download ids. Show whichever was
                                        // saved most recently, not whichever key was
                                        // checked first.
                                        let newer = progress
                                            .map(|p| saved.updated_at > p.updated_at)
                                            .unwrap_or(true);
                                        if newer {
                                            progress_key = local_key;
                                            progress = Some(saved);
                                        }
                                    }
                                }
                            }
                            // A downloaded .cbz shows its first page as thumbnail.
                            let thumb =
                                row.local.as_ref().filter(|l| l.is_cbz).and_then(|l| {
                                    app.page_tex(&crate::app::PageSrc::Cbz {
                                        path: l.abs_path(),
                                        index: 0,
                                    })
                                });
                            let marked_read = app
                                .store
                                .is_chapter_marked_read(&crate::store::chapter_progress_key(
                                    &key,
                                    &row.id.to_string(),
                                ))
                                || row.local.as_ref().is_some_and(|local| {
                                    local.id != row.id
                                        && app.store.is_chapter_marked_read(
                                            &crate::store::chapter_progress_key(
                                                &key,
                                                &local.id.to_string(),
                                            ),
                                        )
                                });
                            let view = OfflineRowView {
                                row,
                                folder_import: entry.folder_import,
                                can_read_remote: !entry.imported && !row.url.is_empty(),
                                progress,
                                marked_read,
                                is_latest: progress.is_some()
                                    && latest == Some(progress_key.as_str()),
                                thumb: thumb.as_ref(),
                            };
                            let row_action = offline_chapter_row(ui, &view);
                            if clicked.is_none() {
                                clicked = row_action;
                            }
                        }
                        clicked
                    })
                    .inner
            },
        )
        .inner;

    if let Some(action) = action {
        match action {
            OfflineAction::ReadLocal(ch) => app.read_local_chapter(&entry, &ch),
            OfflineAction::DeleteLocal { chapter_id, name } => {
                app.ask_delete_download(key.clone(), chapter_id, name)
            }
            OfflineAction::DownloadRemote(remote) => app.download_remote_chapter(&entry, &remote),
            OfflineAction::ReadRemote(remote) => app.read_remote_from_entry(&entry, &remote),
            OfflineAction::MarkPreviousRead(target_id) => {
                let entries: Vec<(i64, f32)> =
                    rows.iter().map(|r| (r.id, r.number)).collect();
                app.mark_previous_read(&key, target_id, &entries);
            }
        }
    }
}

#[cfg(test)]
mod detail_layout_tests {
    use super::*;

    fn sample_chapter(id: i64) -> Chapter {
        Chapter {
            id,
            name: format!(
                "Chapter {id}: A Very Long Chapter Title That Would Otherwise Push The Page Badge Out Of The Row"
            ),
            chapter_number: id as f32,
            page_count: 21,
            scanlator: Some("Scanlation Group With A Long Name".to_string()),
            source_order: 0,
            is_read: false,
            url: String::new(),
        }
    }

    fn sample_progress(page: usize, pages: usize) -> crate::store::ReadingProgress {
        crate::store::ReadingProgress {
            page,
            pages,
            updated_at: 1,
        }
    }

    /// Run one closure against a real headless egui context with the default
    /// fonts, so row painting/layout is exercised rather than just arithmetic.
    fn run_ui<R>(f: impl FnOnce(&mut egui::Ui) -> R) -> R {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                Vec2::new(1400.0, 900.0),
            )),
            ..Default::default()
        };
        let mut out: Option<R> = None;
        let mut f = Some(f);
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if let Some(f) = f.take() {
                    out = Some(f(ui));
                }
            });
        });
        out.expect("headless egui closure did not run")
    }

    #[test]
    fn detail_plan_never_allocates_below_the_window() {
        // Logical window sizes from tiny to 4K. Heights below the app minimum
        // are included on purpose: even an OS-forced short window must keep
        // the chapter list reachable.
        let windows: [(f32, f32); 14] = [
            (320.0, 240.0),
            (480.0, 320.0),
            (640.0, 360.0),
            (800.0, 480.0),
            (820.0, 560.0),
            (1024.0, 600.0),
            (1280.0, 720.0),
            (1366.0, 768.0),
            (1920.0, 1080.0),
            (2560.0, 1440.0),
            (3840.0, 2160.0),
            (700.0, 300.0),
            (500.0, 700.0),
            (2560.0, 360.0),
        ];
        for (w, h) in windows {
            for pref in [
                OverviewPref::Auto,
                OverviewPref::Open,
                OverviewPref::Collapsed,
            ] {
                // Content area after the panel margin, top bar and detail header.
                let avail_w = (w - 28.0).max(1.0);
                let avail_h = (h - 38.0 - 28.0 - 34.0).max(0.0);
                let plan = plan_detail(avail_w, avail_h, pref);
                let used = plan.overview.map_or(0.0, |o| o.height + OVERVIEW_GAP)
                    + CHAPTERS_HEADER_H
                    + plan.list_height;
                assert!(
                    (used - avail_h).abs() <= 0.01,
                    "window {w}x{h} {pref:?}: used {used} != available {avail_h}"
                );
                assert!(plan.list_height >= 0.0);
                if let Some(o) = plan.overview {
                    assert!(
                        o.height >= 24.0
                            && o.height <= OVERVIEW_NORMAL_H.max(OVERVIEW_COMPACT_MAX_H),
                        "window {w}x{h} {pref:?}: overview height {}",
                        o.height
                    );
                }
                if pref != OverviewPref::Open
                    && avail_h >= CHAPTERS_HEADER_H + CHAPTERS_LIST_MIN
                {
                    assert!(
                        plan.list_height >= CHAPTERS_LIST_MIN - 0.01,
                        "window {w}x{h} {pref:?}: list {} below minimum",
                        plan.list_height
                    );
                }
                if pref == OverviewPref::Collapsed {
                    assert!(plan.overview.is_none());
                }
            }
        }
    }

    #[test]
    fn detail_plan_modes_follow_width_and_height() {
        // Roomy desktop window: full overview, list gets the rest.
        let p = plan_detail(1172.0, 666.0, OverviewPref::Auto);
        let ov = p.overview.expect("roomy overview");
        assert_eq!(ov.mode, OverviewMode::Normal);
        assert!((ov.height - OVERVIEW_NORMAL_H).abs() < 0.01);
        assert!(p.list_height > 400.0);

        // Default minimum window 820x560 still gets the normal overview and a
        // chapter list with several visible rows.
        let p = plan_detail(792.0, 460.0, OverviewPref::Auto);
        let ov = p.overview.expect("default-window overview");
        assert_eq!(ov.mode, OverviewMode::Normal);
        assert!(p.list_height >= CHAPTERS_LIST_MIN);

        // Narrow but tall: compact cover, plenty of room for chapters.
        let p = plan_detail(572.0, 760.0, OverviewPref::Auto);
        let ov = p.overview.expect("narrow overview");
        assert_eq!(ov.mode, OverviewMode::Compact);
        assert!((ov.height - OVERVIEW_COMPACT_MAX_H).abs() < 0.01);
        assert!(p.list_height > 600.0);

        // Wide but short: overview shrinks to the leftover space, list floor held.
        let p = plan_detail(1172.0, 300.0, OverviewPref::Auto);
        let ov = p.overview.expect("wide-short overview");
        assert_eq!(ov.mode, OverviewMode::Compact);
        assert!(ov.height >= OVERVIEW_MIN_H && ov.height < OVERVIEW_COMPACT_MAX_H);
        assert!(p.list_height >= CHAPTERS_LIST_MIN - 0.01);

        // Very short: overview yields entirely to the chapter list.
        let p = plan_detail(1172.0, 200.0, OverviewPref::Auto);
        assert!(p.overview.is_none());
        assert!((p.list_height - (200.0 - CHAPTERS_HEADER_H)).abs() < 0.01);
    }

    #[test]
    fn detail_plan_explicit_open_and_collapsed_preferences() {
        // Auto hides the overview at 200px; an explicit "Show overview" still
        // gives it a slim 44px strip while keeping a usable list.
        assert!(plan_detail(792.0, 200.0, OverviewPref::Auto)
            .overview
            .is_none());
        let p = plan_detail(792.0, 200.0, OverviewPref::Open);
        let ov = p.overview.expect("explicitly opened strip");
        assert_eq!(ov.mode, OverviewMode::Compact);
        assert!((ov.height - OVERVIEW_MIN_H).abs() < 0.01);
        assert!(p.list_height >= 110.0);

        // Even at 150px there is not enough room for any overview.
        assert!(plan_detail(792.0, 150.0, OverviewPref::Open)
            .overview
            .is_none());

        // Pinned closed: the list takes the full height at any size.
        let p = plan_detail(1172.0, 666.0, OverviewPref::Collapsed);
        assert!(p.overview.is_none());
        assert!((p.list_height - (666.0 - CHAPTERS_HEADER_H)).abs() < 0.01);
    }

    #[test]
    fn row_metrics_are_deterministic_and_match_breakpoints() {
        let wide = chapter_row_metrics(560.0);
        assert_eq!(wide.layout, ChapterRowLayout::Wide);
        assert_eq!(wide.height, 34.0);
        let narrow = chapter_row_metrics(559.0);
        assert_eq!(narrow.layout, ChapterRowLayout::Narrow);
        assert_eq!(narrow.height, 56.0);
        // Any realistic detail width resolves to a constant-height row.
        for w in [792.0, 700.0, 560.0, 420.0, 320.0, 190.0] {
            assert!(chapter_row_metrics(w).height <= 56.0);
        }
        let tiny = chapter_row_metrics(189.0);
        assert_eq!(tiny.layout, ChapterRowLayout::Tiny);
        assert_eq!(tiny.height, 80.0);

        assert_eq!(offline_row_metrics(640.0).0, OfflineRowLayout::Wide);
        assert_eq!(offline_row_metrics(639.0).0, OfflineRowLayout::Narrow);
        assert_eq!(offline_row_metrics(189.0).0, OfflineRowLayout::Tiny);
        assert_eq!(offline_row_metrics(792.0).1, 58.0);
    }

    #[test]
    fn egui_allocations_follow_the_plan_budget_exactly() {
        // Exercise the real egui containers used by `detail`: a bounded outer
        // ScrollArea for the overview, the gap, and the fixed chapters toolbar.
        // Whatever `plan_detail` reserves must be exactly what gets consumed,
        // otherwise the chapter list would get less than its guaranteed floor.
        let (initial, used_overview, used_gap, used_header, remaining) = run_ui(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let initial = ui.available_height();
            let plan = plan_detail(900.0, 420.0, OverviewPref::Auto);
            let ov = plan.overview.expect("normal overview");
            let start = ui.cursor().top();
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), ov.height),
                Layout::top_down(Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("plan-budget-overview-test")
                        .max_height(ov.height)
                        .min_scrolled_height(0.0)
                        .min_scrolled_width(0.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            // Plenty of overflowing content: the surface must
                            // still occupy exactly its budget.
                            for i in 0..40 {
                                ui.label(format!("metadata line {i}"));
                            }
                        });
                },
            );
            let after_overview = ui.cursor().top();
            ui.add_space(OVERVIEW_GAP);
            let after_gap = ui.cursor().top();
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), CHAPTERS_HEADER_H),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_height(CHAPTERS_HEADER_H);
                    ui.label(heading("Chapters", 14.5));
                },
            );
            let after_header = ui.cursor().top();
            (
                initial,
                after_overview - start,
                after_gap - start,
                after_header - start,
                ui.available_height(),
            )
        });
        let expected_overview = plan_detail(900.0, 420.0, OverviewPref::Auto)
            .overview
            .map_or(0.0, |o| o.height);
        assert!((used_overview - expected_overview).abs() <= 0.6, "overview used {used_overview}, expected {expected_overview}");
        assert!((used_gap - (expected_overview + OVERVIEW_GAP)).abs() <= 0.6);
        assert!((used_header - (expected_overview + OVERVIEW_GAP + CHAPTERS_HEADER_H)).abs() <= 0.6, "through toolbar {used_header}");
        // Everything allocated at the top level is accounted for in the
        // plan's arithmetic, so the list receives exactly the remainder.
        let planned_list = plan_detail(900.0, 420.0, OverviewPref::Auto).list_height;
        assert!((initial - used_header - remaining).abs() <= 0.01);
        assert!(planned_list >= CHAPTERS_LIST_MIN);
    }

    #[test]
    fn progress_pill_is_one_based_and_marks_completion() {
        let (in_progress, completed, single) = run_ui(|ui| {
            let a = progress_pill(ui, sample_progress(11, 21));
            let b = progress_pill(ui, sample_progress(20, 21));
            let c = progress_pill(ui, sample_progress(0, 0));
            (
                (a.galley.text().to_string(), a.width, a.ink),
                (b.galley.text().to_string(), b.width, b.ink),
                (c.galley.text().to_string(), c.width, c.ink),
            )
        });
        assert_eq!(in_progress.0, "p. 12/21");
        assert!(in_progress.1 > 20.0);
        assert_eq!(in_progress.2, accent());
        // Last page reached: keep showing it, add a stronger "Read" cue.
        assert_eq!(completed.0, "Read · p. 21/21");
        assert!(completed.1 > in_progress.1);
        assert_eq!(completed.2, ok());
        assert_eq!(single.0, "p. 1");
    }

    #[test]
    fn online_rows_paint_exactly_their_virtualized_height() {
        let ch = sample_chapter(7);
        let unread = ChapterRowView {
            chapter: &ch,
            downloaded: false,
            progress: None,
            marked_read: false,
            is_latest: false,
        };
        let partial = ChapterRowView {
            chapter: &ch,
            downloaded: true,
            progress: Some(sample_progress(11, 21)),
            marked_read: false,
            is_latest: true,
        };
        let completed = ChapterRowView {
            chapter: &ch,
            downloaded: false,
            progress: Some(sample_progress(20, 21)),
            marked_read: false,
            is_latest: false,
        };
        let marked = ChapterRowView {
            chapter: &ch,
            downloaded: false,
            progress: None,
            marked_read: true,
            is_latest: false,
        };
        // Also covers the old 28px pitch bug: narrow rows are taller (56/80)
        // and must report exactly the height `show_rows` is given.
        for width in [1200.0, 792.0, 640.0, 559.0, 420.0, 300.0, 190.0, 160.0] {
            let expected = chapter_row_metrics(width).height;
            for view in [&unread, &partial, &completed, &marked] {
                let rect = run_ui(|ui| {
                    let resp = ui.scope(|ui| {
                        ui.set_width(width);
                        assert!(chapter_row(ui, view).is_none());
                    });
                    resp.response.rect
                });
                assert!(
                    (rect.height() - expected).abs() <= 0.6,
                    "width {width}: row painted {} vs virtualized {expected}",
                    rect.height()
                );
                assert!(
                    (rect.width() - width).abs() <= 1.0,
                    "width {width}: row painted width {}",
                    rect.width()
                );
            }
        }
    }

    #[test]
    fn offline_rows_paint_exactly_their_virtualized_height() {
        let row = OfflineRow {
            id: 42,
            name: "Chapter 42: Offline Title That Is Long Enough To Need Elision In Narrow Rows"
                .to_string(),
            number: 42.0,
            page_count: 21,
            url: String::new(),
            local: Some(crate::store::LocalChapter {
                id: 42,
                name: "Chapter 42".to_string(),
                number: 42.0,
                path: String::new(),
                is_cbz: false,
                pages: 21,
            }),
        };
        let unread = OfflineRowView {
            row: &row,
            folder_import: false,
            can_read_remote: false,
            progress: None,
            marked_read: false,
            is_latest: false,
            thumb: None,
        };
        let read = OfflineRowView {
            row: &row,
            folder_import: false,
            can_read_remote: false,
            progress: Some(sample_progress(20, 21)),
            marked_read: false,
            is_latest: true,
            thumb: None,
        };
        let marked = OfflineRowView {
            row: &row,
            folder_import: false,
            can_read_remote: false,
            progress: None,
            marked_read: true,
            is_latest: false,
            thumb: None,
        };
        for width in [1200.0, 792.0, 640.0, 480.0, 300.0, 190.0, 160.0] {
            let expected = offline_row_metrics(width).1;
            for view in [&unread, &read, &marked] {
                let rect = run_ui(|ui| {
                    let resp = ui.scope(|ui| {
                        ui.set_width(width);
                        assert!(offline_chapter_row(ui, view).is_none());
                    });
                    resp.response.rect
                });
                assert!(
                    (rect.height() - expected).abs() <= 0.6,
                    "offline width {width}: row painted {} vs virtualized {expected}",
                    rect.height()
                );
                assert!(
                    (rect.width() - width).abs() <= 1.0,
                    "offline width {width}: row painted width {}",
                    rect.width()
                );
            }
        }
    }

    #[test]
    fn latest_ten_range_uses_finite_chapter_numbers() {
        let nums: Vec<f32> = (1..=25).map(|n| n as f32).collect();
        assert_eq!(latest_ten_range(&nums), Some((16.0, 25.0)));
        assert_eq!(latest_ten_range(&[3.0, 1.5, 2.0]), Some((1.5, 3.0)));
        // Gaps must not shrink the selection to only the chapters inside a
        // numeric window: the newest ten entries are 7..15 and 100.
        let mut gap: Vec<f32> = (1..=15).map(|n| n as f32).collect();
        gap.push(100.0);
        assert_eq!(latest_ten_range(&gap), Some((7.0, 100.0)));
        // Order in the source list is irrelevant.
        assert_eq!(latest_ten_range(&[25.0, 1.0, 16.0, 2.0]), Some((1.0, 25.0)));
        assert_eq!(latest_ten_range(&[f32::NAN, f32::INFINITY]), None);
        assert_eq!(latest_ten_range(&[]), None);
    }
}
