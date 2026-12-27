//! Theming.
//!
//! Every colour the UI paints comes from a `Theme`. The built-in theme is
//! immutable; users can fork it into named themes that live in
//! `state/themes.json`, switch between them, and delete them.
//!
//! The active theme is published through a thread-local so drawing code can
//! read it without threading a parameter through every helper.

use egui::Color32;
use serde::{Deserialize, Serialize};
use std::cell::Cell;

pub const DEFAULT_THEME_NAME: &str = "kalak dark";

/// Number of editable colour slots.
pub const SLOTS: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Theme {
    pub bg: Color32,
    pub panel: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub viewer_bg: Color32,
}

impl Default for Theme {
    fn default() -> Self {
        Self::builtin()
    }
}

impl Theme {
    /// The immutable default: near-black surfaces, warm red accent.
    pub fn builtin() -> Self {
        Self {
            bg: Color32::from_rgb(14, 14, 18),
            panel: Color32::from_rgb(21, 21, 27),
            card: Color32::from_rgb(30, 30, 39),
            card_hover: Color32::from_rgb(40, 40, 52),
            text: Color32::from_rgb(232, 232, 240),
            muted: Color32::from_rgb(150, 150, 166),
            accent: Color32::from_rgb(255, 92, 69),
            ok: Color32::from_rgb(96, 200, 140),
            warn: Color32::from_rgb(255, 186, 96),
            viewer_bg: Color32::from_rgb(5, 5, 7),
        }
    }

    /// (label, colour) pairs, in the order used by the editor and the file.
    pub fn slots(&self) -> [(&'static str, Color32); SLOTS] {
        [
            ("Background", self.bg),
            ("Panel", self.panel),
            ("Card", self.card),
            ("Card hover", self.card_hover),
            ("Text", self.text),
            ("Muted text", self.muted),
            ("Accent", self.accent),
            ("Success", self.ok),
            ("Warning", self.warn),
            ("Reader background", self.viewer_bg),
        ]
    }

    pub fn with_slot(&mut self, index: usize, colour: Color32) {
        match index {
            0 => self.bg = colour,
            1 => self.panel = colour,
            2 => self.card = colour,
            3 => self.card_hover = colour,
            4 => self.text = colour,
            5 => self.muted = colour,
            6 => self.accent = colour,
            7 => self.ok = colour,
            8 => self.warn = colour,
            9 => self.viewer_bg = colour,
            _ => {}
        }
    }

    pub fn colours(&self) -> [[u8; 4]; SLOTS] {
        let mut out = [[0u8; 4]; SLOTS];
        for (i, (_, c)) in self.slots().iter().enumerate() {
            out[i] = [c.r(), c.g(), c.b(), c.a()];
        }
        out
    }

    pub fn from_colours(colours: &[[u8; 4]]) -> Self {
        let mut t = Theme::builtin();
        for i in 0..SLOTS.min(colours.len()) {
            let c = colours[i];
            t.with_slot(i, Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]));
        }
        t
    }
}

/// A saved theme.
#[derive(Clone, Serialize, Deserialize)]
pub struct ThemeDef {
    pub name: String,
    pub colours: Vec<[u8; 4]>,
}

impl ThemeDef {
    pub fn from_theme(name: &str, theme: &Theme) -> Self {
        Self {
            name: name.to_string(),
            colours: theme.colours().to_vec(),
        }
    }

    pub fn to_theme(&self) -> Theme {
        Theme::from_colours(&self.colours)
    }
}

/// Everything persisted in `state/themes.json`.
#[derive(Clone, Serialize, Deserialize)]
pub struct ThemeFile {
    /// Name of the active theme, or `kalak dark` for the built-in one.
    pub active: String,
    pub themes: Vec<ThemeDef>,
}

impl Default for ThemeFile {
    fn default() -> Self {
        Self {
            active: DEFAULT_THEME_NAME.to_string(),
            themes: Vec::new(),
        }
    }
}

impl ThemeFile {
    pub fn theme_named(&self, name: &str) -> Option<Theme> {
        if name == DEFAULT_THEME_NAME {
            return Some(Theme::builtin());
        }
        self.themes
            .iter()
            .find(|t| t.name == name)
            .map(|t| t.to_theme())
    }

    pub fn active_theme(&self) -> Theme {
        self.theme_named(&self.active).unwrap_or_else(Theme::builtin)
    }

    pub fn upsert(&mut self, def: ThemeDef) {
        if let Some(existing) = self.themes.iter_mut().find(|t| t.name == def.name) {
            *existing = def;
        } else {
            self.themes.push(def);
        }
    }

    /// All selectable theme names, built-in first.
    pub fn names(&self) -> Vec<String> {
        let mut v = vec![DEFAULT_THEME_NAME.to_string()];
        v.extend(self.themes.iter().map(|t| t.name.clone()));
        v
    }

    pub fn delete(&mut self, name: &str) {
        self.themes.retain(|t| t.name != name);
        if self.active == name {
            self.active = DEFAULT_THEME_NAME.to_string();
        }
    }
}

thread_local! {
    static ACTIVE: Cell<Theme> = const { Cell::new(Theme {
        bg: Color32::from_rgb(14, 14, 18),
        panel: Color32::from_rgb(21, 21, 27),
        card: Color32::from_rgb(30, 30, 39),
        card_hover: Color32::from_rgb(40, 40, 52),
        text: Color32::from_rgb(232, 232, 240),
        muted: Color32::from_rgb(150, 150, 166),
        accent: Color32::from_rgb(255, 92, 69),
        ok: Color32::from_rgb(96, 200, 140),
        warn: Color32::from_rgb(255, 186, 96),
        viewer_bg: Color32::from_rgb(5, 5, 7),
    }) };
}

/// Publish the theme for this frame.
pub fn set_active(theme: Theme) {
    ACTIVE.with(|c| c.set(theme));
}

pub fn active() -> Theme {
    ACTIVE.with(|c| c.get())
}

/// Apply a theme to egui's own widgets.
pub fn apply_to_ctx(ctx: &egui::Context, t: &Theme) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = t.bg;
    v.window_fill = t.panel;
    v.extreme_bg_color = darken(t.viewer_bg, 4);
    v.faint_bg_color = t.card;
    v.override_text_color = Some(t.text);
    v.hyperlink_color = t.accent;
    v.selection.bg_fill = mix(t.accent, t.bg, 0.35);
    v.selection.stroke.color = t.accent;
    v.widgets.noninteractive.bg_fill = t.card;
    v.widgets.noninteractive.fg_stroke.color = t.text;
    v.widgets.inactive.weak_bg_fill = t.card;
    v.widgets.inactive.bg_fill = t.card;
    v.widgets.inactive.fg_stroke.color = t.text;
    v.widgets.hovered.bg_fill = t.card_hover;
    v.widgets.hovered.weak_bg_fill = t.card_hover;
    v.widgets.hovered.fg_stroke.color = t.text;
    v.widgets.active.bg_fill = t.accent;
    v.widgets.active.weak_bg_fill = t.accent;
    v.widgets.inactive.corner_radius = egui::CornerRadius::same(7);
    v.widgets.hovered.corner_radius = egui::CornerRadius::same(7);
    v.widgets.active.corner_radius = egui::CornerRadius::same(7);
    v.window_corner_radius = egui::CornerRadius::same(10);
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::Vec2::new(8.0, 6.0);
    style.spacing.button_padding = egui::Vec2::new(10.0, 5.0);
    ctx.set_style(style);
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

fn darken(c: Color32, amount: u8) -> Color32 {
    Color32::from_rgb(
        c.r().saturating_sub(amount),
        c.g().saturating_sub(amount),
        c.b().saturating_sub(amount),
    )
}
