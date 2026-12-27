//! Reader experience widgets: loading overlay, page scrubber, chapter jump rail.
//!
//! Everything in this module is self-contained and painted with `egui::Painter`
//! (plus two foreground `egui::Area`s for the interactive overlays), so the
//! viewer in `ui.rs` can call it without owning any extra state beyond
//! [`PageScrubberState`] and [`ChapterRailState`].
//!
//! Colours come from `crate::theme::active()`; nothing here allocates frames
//! or blocks the UI thread.
//!
//! # Integration sketch
//!
//! ```ignore
//! // in Kalak state (both states implement Default)
//! page_scrubber: crate::reader::PageScrubberState,
//! chapter_rail: crate::reader::ChapterRailState,
//!
//! // Opening is EXPLICIT: no hover/trigger auto-open. When the user clicks the
//! // middle of the manga page, call (with egui's current time):
//! app.page_scrubber.show(ctx.input(|i| i.time));
//!
//! // Inside viewer(), once the top/bottom bars have been laid out, call the
//! // overlay every frame while a viewer is active. `trigger` only positions the
//! // popup (a synthetic bottom-centre anchor ~560 px wide works); it is not a
//! // hit target and never opens the popup.
//! if let Some(trigger) = scrubber_anchor_rect {
//!     let out = crate::reader::page_scrubber_overlay(
//!         ctx, egui::Id::new("kalak.page_scrubber"), &mut app.page_scrubber,
//!         trigger, page_count, page_index,
//!     );
//!     if let Some(page) = out.target_page {
//!         app.viewer_set_page(page); // press/click jump, live drag, release commit
//!     }
//!     if out.open || out.dragging {
//!         app.chapter_rail.hide(); // the two overlays never fight over the pointer
//!     }
//! }
//! let items: Vec<crate::reader::ChapterRailItem<'_>> = chapters
//!     .iter()
//!     .enumerate()
//!     .map(|(i, c)| {
//!         if i == pos {
//!             crate::reader::ChapterRailItem::with_progress(&c.name, page_index, page_count)
//!         } else {
//!             crate::reader::ChapterRailItem::new(&c.name)
//!         }
//!     })
//!     .collect();
//! let rail = crate::reader::chapter_rail(
//!     ctx, egui::Id::new("kalak.chapter_rail"), &mut app.chapter_rail,
//!     reader_area, bottom_bar_top, &items, pos,
//! );
//! if let Some(chapter) = rail.committed {
//!     app.jump_to_chapter(chapter);
//! }
//! ```
#![allow(dead_code)]

use crate::theme::{self, Theme};
use egui::{
    pos2, vec2, Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Order, Painter, Pos2, Rect,
    Sense, Shape, Stroke, StrokeKind,
};
use std::borrow::Cow;
use std::f32::consts::{FRAC_PI_2, TAU};

// ---------------------------------------------------------------------------
// Colour and text helpers
// ---------------------------------------------------------------------------

/// Same colour with a new opacity in `0.0..=1.0`.
fn with_alpha(c: Color32, a: f32) -> Color32 {
    let a = if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 };
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (a * 255.0).round() as u8)
}

/// Linear interpolation between two opaque theme colours.
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    let f = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

/// WCAG-style relative luminance of an sRGB colour.
fn luminance(c: Color32) -> f32 {
    let lin = |v: u8| {
        let s = v as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Pick whichever theme ink (normal text or viewer background) reads better on
/// `background`. Keeps bubbles and handle dots legible on custom themes.
fn readable_on(background: Color32, theme: &Theme) -> Color32 {
    if contrast_ratio(theme.text, background) >= contrast_ratio(theme.viewer_bg, background) {
        theme.text
    } else {
        theme.viewer_bg
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    1.0 - (1.0 - t).powi(3)
}

/// Clamp a progress value to `0.0..=1.0`; `None` and non-finite inputs count as
/// "no progress". `+inf` counts as finished.
fn progress_fraction(progress: Option<f32>) -> Option<f32> {
    match progress {
        Some(p) if p.is_nan() => None,
        Some(p) => Some(p.clamp(0.0, 1.0)),
        None => None,
    }
}

/// Collapse control characters so painter labels never spill onto extra lines.
fn single_line(text: &str) -> Cow<'_, str> {
    let trimmed = text.trim();
    if trimmed.chars().any(|c| c.is_control()) {
        Cow::Owned(trimmed.split_whitespace().collect::<Vec<_>>().join(" "))
    } else {
        Cow::Borrowed(trimmed)
    }
}

/// Shorten `text` with a trailing ellipsis until it fits `max_width`.
fn elide(painter: &Painter, text: &str, font: &FontId, color: Color32, max_width: f32) -> String {
    let clean = single_line(text);
    let text = clean.as_ref();
    if text.is_empty() || max_width <= 0.0 || !max_width.is_finite() {
        return String::new();
    }
    let measure = |s: &str| {
        painter
            .layout_no_wrap(s.to_owned(), font.clone(), color)
            .size()
            .x
    };
    if measure(text) <= max_width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    // Longest prefix that still fits together with the ellipsis.
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push('…');
        if measure(&candidate) <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    out
}

/// Round `progress` (`0.0..=1.0`) to a whole percentage. Values are floored so
/// a bar that is not full never reads "100%"; NaN / negatives read "0%".
pub fn format_percent(progress: f32) -> String {
    let fraction = progress_fraction(Some(progress)).unwrap_or(0.0);
    let pct = (fraction * 100.0 + 1e-4).floor().clamp(0.0, 100.0) as i32;
    format!("{pct}%")
}

/// Format the live label used by the chapter rail: `"Chapter 12 · 34 / 180"`.
///
/// `page` is the zero-based page *within* the chapter and `pages` its total
/// length. When `pages == 0` (progress unknown, e.g. a chapter that has not
/// been opened yet) only the label is returned. Out-of-range page indices are
/// clamped, so the result never reads "181 / 180" or "0 / 180".
pub fn format_chapter_progress(label: &str, page: usize, pages: usize) -> String {
    let label = single_line(label);
    let label = label.trim();
    if pages == 0 {
        return if label.is_empty() {
            "Chapter".to_owned()
        } else {
            label.to_owned()
        };
    }
    let current = page.min(pages - 1) + 1;
    if label.is_empty() {
        format!("{current} / {pages}")
    } else {
        format!("{label} · {current} / {pages}")
    }
}

// ---------------------------------------------------------------------------
// Spinner and loading overlay
// ---------------------------------------------------------------------------

/// A point on a circle. Angles are in radians, `0` points right and positive
/// angles rotate clockwise on screen (because y grows downwards).
fn arc_point(center: Pos2, radius: f32, angle: f32) -> Pos2 {
    center + vec2(angle.cos() * radius, angle.sin() * radius)
}

/// Stroke a circular arc with round end caps.
///
/// egui's path stroke has butt ends, so each cap is a filled circle of half the
/// stroke width at the arc's endpoints. The polyline itself is anti-aliased and
/// tessellated finely enough (roughly one segment per 2.2 px of arc).
fn paint_arc(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    start_angle: f32,
    sweep: f32,
    width: f32,
    color: Color32,
) {
    if !(radius > 0.0 && width > 0.0 && sweep.is_finite() && start_angle.is_finite()) {
        return;
    }
    let sweep = sweep.abs().min(TAU);
    let cap_radius = width * 0.5;
    if sweep < 0.012 {
        // A vanishing arc is just the round starting cap.
        if sweep > 0.0 {
            painter.circle_filled(arc_point(center, radius, start_angle), cap_radius, color);
        }
        return;
    }
    if sweep >= TAU - 0.001 {
        painter.circle_stroke(center, radius, Stroke::new(width, color));
        return;
    }
    let arc_len = sweep * radius;
    let segments = ((arc_len / 2.2).ceil() as usize).clamp(4, 192);
    let mut points = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let angle = start_angle + sweep * (i as f32 / segments as f32);
        points.push(arc_point(center, radius, angle));
    }
    painter.add(Shape::line(points, Stroke::new(width, color)));
    painter.circle_filled(arc_point(center, radius, start_angle), cap_radius, color);
    painter.circle_filled(arc_point(center, radius, start_angle + sweep), cap_radius, color);
}

/// Draw the spinner ring without requesting a repaint. `show_percent` lets the
/// large overlay skip its own centre readout (it shows the percentage on the
/// progress bar instead).
fn paint_spinner_ring(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    time: f64,
    progress: Option<f32>,
    color: Color32,
    show_percent: bool,
) {
    if !(radius >= 1.0 && radius.is_finite() && center.x.is_finite() && center.y.is_finite()) {
        return;
    }
    let width = (radius * 0.26).clamp(1.8, 6.0);
    // Faint full ring: gives the spinner a stable silhouette on dark surfaces.
    painter.circle_stroke(center, radius, Stroke::new(width, with_alpha(color, 0.18)));

    match progress_fraction(progress) {
        Some(fraction) => {
            if fraction > 0.0 {
                if fraction >= 0.9995 {
                    painter.circle_stroke(center, radius, Stroke::new(width, color));
                } else {
                    paint_arc(
                        painter,
                        center,
                        radius,
                        -FRAC_PI_2,
                        TAU * fraction,
                        width,
                        color,
                    );
                }
            }
            if show_percent && radius >= 18.0 {
                let font = FontId::proportional((radius * 0.52).clamp(9.0, 20.0));
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    format_percent(fraction),
                    font,
                    color,
                );
            }
        }
        None => {
            // Indeterminate: a long arc rotates steadily and "breathes" a
            // little in length. No number is ever shown in this mode.
            let t = if time.is_finite() { time } else { 0.0 };
            let rotation = (t * 2.35).rem_euclid(TAU as f64) as f32;
            let sweep = (0.68 + 0.09 * (t * 3.2).sin() as f32) * TAU;
            paint_arc(
                painter,
                center,
                radius,
                -FRAC_PI_2 + rotation,
                sweep,
                width,
                color,
            );
        }
    }
}

/// Small spinner for thumbnails, chapter cards and inline busy states.
///
/// * `progress == None` animates an indeterminate rotating arc and shows **no**
///   percentage.
/// * `progress == Some(p)` fills a clockwise arc in proportion to `p` (clamped
///   to `0.0..=1.0`, applied immediately, never eased) and, when the spinner is
///   at least 36 px across, centres the whole percentage inside the ring.
///
/// The caller's `color` is used for the arc; the faint track is the same colour
/// at 18% opacity. A repaint is requested for the next frame, so the spinner
/// keeps spinning without any timer or background task.
pub fn paint_spinner(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    time: f64,
    progress: Option<f32>,
    color: Color32,
) {
    if !(radius >= 1.0 && radius.is_finite()) {
        return;
    }
    painter.ctx().request_repaint();
    paint_spinner_ring(painter, center, radius, time, progress, color, true);
}

/// Compact loading state for small cards: spinner over a short caption.
fn paint_loading_compact(
    painter: &Painter,
    rect: Rect,
    time: f64,
    progress: Option<f32>,
    label: &str,
    t: &Theme,
) {
    let has_label = !label.trim().is_empty();
    let pct = progress_fraction(progress).map(format_percent);
    let has_caption = has_label || pct.is_some();
    let radius = (rect.width().min(rect.height()) * 0.13).clamp(7.0, 15.0);
    let center = pos2(
        rect.center().x,
        rect.center().y - if has_caption { radius * 0.55 + 6.0 } else { 0.0 },
    );
    paint_spinner_ring(painter, center, radius, time, progress, t.accent, false);
    if has_caption {
        let mut line = String::new();
        if has_label {
            line.push_str(label.trim());
        }
        if let Some(p) = pct {
            if !line.is_empty() {
                line.push_str(" · ");
            }
            line.push_str(&p);
        }
        let font = FontId::proportional(11.5);
        let fitted = elide(painter, &line, &font, t.text, rect.width() - 10.0);
        if !fitted.is_empty() {
            painter.text(
                pos2(rect.center().x, center.y + radius + 7.0),
                Align2::CENTER_TOP,
                fitted,
                font,
                t.text,
            );
        }
    }
}

/// Centred loading overlay for a page / chapter / any reader area.
///
/// Paints a dimming scrim over `rect` and a soft, rounded card containing:
///
/// * the spinner ([`paint_spinner`]-style ring with round caps),
/// * a `label` (primary text) and optional `detail` (secondary text),
/// * when `progress` is `Some(p)`: a determinate arc filled to `p`, a
///   horizontal progress bar with a rounded accent fill, and a live whole
///   percentage. `p` is clamped to `0.0..=1.0` and applied on the very frame it
///   changes — there is no easing or cached progress.
/// * when `progress` is `None`: an indeterminate spinning arc and **no**
///   percentage and **no** progress bar, so no fake progress is ever implied.
///
/// `time` is seconds (pass `ctx.input(|i| i.time)`). A repaint is requested so
/// the animation keeps running while the overlay is visible. In a very small
/// area (narrower than the card or shorter than the card needs) the overlay
/// falls back to a compact spinner + caption instead of overflowing.
pub fn paint_loading(
    painter: &Painter,
    rect: Rect,
    time: f64,
    progress: Option<f32>,
    label: &str,
    detail: &str,
) {
    if !(rect.width().is_finite()
        && rect.height().is_finite()
        && rect.width() >= 12.0
        && rect.height() >= 12.0)
    {
        return;
    }
    painter.ctx().request_repaint();
    let t = theme::active();

    // --- scrim: dims the page underneath without hiding it completely.
    painter.rect_filled(rect, CornerRadius::ZERO, with_alpha(t.viewer_bg, 0.62));

    let has_label = !label.trim().is_empty();
    let has_detail = !detail.trim().is_empty();
    // NaN counts as "no progress" (indeterminate), matching paint_spinner.
    let progress_value = progress_fraction(progress);
    let has_progress = progress_value.is_some();

    const PAD_TOP: f32 = 26.0;
    const SPIN_R: f32 = 19.0;
    const GAP_SPIN: f32 = 14.0;
    const LABEL_H: f32 = 21.0;
    const DETAIL_H: f32 = 18.0;
    const GAP_PROGRESS: f32 = 12.0;
    const BAR_ROW_H: f32 = 16.0;
    const PAD_BOTTOM: f32 = 22.0;
    const CARD_W: f32 = 336.0;
    const PAD_X: f32 = 28.0;

    let mut card_h = PAD_TOP + 2.0 * SPIN_R + GAP_SPIN + PAD_BOTTOM;
    if has_label {
        card_h += LABEL_H;
    }
    if has_detail {
        card_h += DETAIL_H;
    }
    if has_progress {
        card_h += GAP_PROGRESS + BAR_ROW_H;
    }
    let max_card_w = rect.width() - 24.0;
    if max_card_w < 236.0 || rect.height() < card_h + 8.0 {
        paint_loading_compact(painter, rect, time, progress, label, &t);
        return;
    }
    let card_w = CARD_W.min(max_card_w);
    let card = Rect::from_center_size(rect.center(), vec2(card_w, card_h));

    // --- soft layered shadow under the card.
    for (dy, grow, a) in [(10.0f32, 6.0f32, 62u8), (4.0, 2.0, 86u8)] {
        let shadow = card.translate(vec2(0.0, dy)).expand(grow);
        painter.rect_filled(
            shadow,
            CornerRadius::same((16.0 + grow) as u8),
            Color32::from_black_alpha(a),
        );
    }
    painter.rect(
        card,
        CornerRadius::same(16),
        with_alpha(t.panel, 0.97),
        Stroke::new(1.0_f32, with_alpha(mix(t.card_hover, t.muted, 0.30), 0.9)),
        StrokeKind::Inside,
    );
    // Thin top highlight for a subtle glass edge.
    painter.rect_filled(
        Rect::from_min_max(
            pos2(card.left() + 22.0, card.top() + 1.0),
            pos2(card.right() - 22.0, card.top() + 2.0),
        ),
        CornerRadius::same(1),
        with_alpha(t.text, 0.07),
    );

    let cx = card.center().x;
    let mut y = card.top() + PAD_TOP;

    // --- spinner.
    paint_spinner_ring(
        painter,
        pos2(cx, y + SPIN_R),
        SPIN_R,
        time,
        progress,
        t.accent,
        false,
    );
    y += 2.0 * SPIN_R + GAP_SPIN;

    // --- primary label.
    if has_label {
        let font = FontId::proportional(14.5);
        let fitted = elide(painter, label, &font, t.text, card_w - 2.0 * PAD_X);
        if !fitted.is_empty() {
            painter.text(pos2(cx, y), Align2::CENTER_TOP, fitted, font, t.text);
        }
        y += LABEL_H;
    }

    // --- secondary detail.
    if has_detail {
        let font = FontId::proportional(11.5);
        let fitted = elide(painter, detail, &font, t.muted, card_w - 2.0 * PAD_X);
        if !fitted.is_empty() {
            painter.text(pos2(cx, y), Align2::CENTER_TOP, fitted, font, t.muted);
        }
        y += DETAIL_H;
    }

    // --- determinate progress bar + live percentage.
    if let Some(fraction) = progress_value {
        y += GAP_PROGRESS;
        let pct_font = FontId::proportional(12.0);
        let pct_text = format_percent(fraction);
        let pct_w = painter
            .layout_no_wrap(pct_text.clone(), pct_font.clone(), t.text)
            .size()
            .x;
        let inner_w = card_w - 2.0 * PAD_X;
        let bar_w = (inner_w - pct_w - 12.0).max(32.0);
        let bar_h = 5.0;
        let bar_top = y + (BAR_ROW_H - bar_h) * 0.5;
        let bar = Rect::from_min_size(pos2(card.left() + PAD_X, bar_top), vec2(bar_w, bar_h));
        painter.rect_filled(bar, CornerRadius::same(3), t.card_hover);
        if fraction > 0.0 {
            let fill_w = (bar_w * fraction).max(bar_h.min(bar_w));
            let fill = Rect::from_min_size(bar.min, vec2(fill_w, bar_h));
            painter.rect_filled(fill, CornerRadius::same(3), t.accent);
            // Tiny glow at the leading edge of the fill.
            painter.circle_filled(
                pos2(fill.left() + fill_w - bar_h * 0.5, bar.center().y),
                4.5,
                with_alpha(t.accent, 0.22),
            );
        }
        painter.text(
            pos2(card.right() - PAD_X, bar.center().y),
            Align2::RIGHT_CENTER,
            pct_text,
            pct_font,
            t.text,
        );
    }
}

// ---------------------------------------------------------------------------
// Shared horizontal index geometry (pages, chapters)
// ---------------------------------------------------------------------------

/// Map an index in `0..count` to its x position along a horizontal lane.
///
/// The first item sits at `lane.left()` and the last at `lane.right()`.
/// Degenerate inputs are handled gracefully: with zero or one items the
/// position is the lane's centre, and `index` is clamped to the valid range.
pub fn index_to_x(lane: Rect, count: usize, index: usize) -> f32 {
    if count <= 1 || lane.width() <= 0.0 {
        return lane.center().x;
    }
    let t = index.min(count - 1) as f32 / (count - 1) as f32;
    lane.left() + lane.width() * t
}

/// Map an x coordinate along a horizontal lane to the nearest item index.
///
/// Returns `None` when there are no items or `x` is not finite. With a single
/// item the answer is always `Some(0)`. Positions left/right of the lane are
/// clamped to the first/last item, which is what lets a drag keep tracking
/// after the pointer leaves the widget.
pub fn x_to_index(lane: Rect, count: usize, x: f32) -> Option<usize> {
    if count == 0 || !x.is_finite() {
        return None;
    }
    if count == 1 {
        return Some(0);
    }
    let width = lane.width();
    if !(width > 0.0) || !width.is_finite() {
        return Some(0);
    }
    let t = ((x - lane.left()) / width).clamp(0.0, 1.0);
    let index = (t * (count - 1) as f32).round() as usize;
    Some(index.min(count - 1))
}

/// Map a zero-based page index to the x position of its thumb along `lane`.
///
/// Alias of [`index_to_x`] with page-oriented naming. Out-of-range pages are
/// clamped, `page_count == 0` returns the lane centre.
pub fn page_to_x(lane: Rect, page_count: usize, page: usize) -> f32 {
    index_to_x(lane, page_count, page)
}

/// Map an x coordinate along `lane` to the nearest zero-based page index.
///
/// Returns `None` for an empty chapter or a non-finite x; clamps outside the
/// lane to the first/last page. Alias of [`x_to_index`].
pub fn x_to_page(lane: Rect, page_count: usize, x: f32) -> Option<usize> {
    x_to_index(lane, page_count, x)
}

/// Normalised `0.0..=1.0` position of `x` along `lane` (clamped).
fn lane_fraction(lane: Rect, x: f32) -> f32 {
    let width = lane.width();
    if !(width > 0.0) || !width.is_finite() || !x.is_finite() {
        return 0.0;
    }
    ((x - lane.left()) / width).clamp(0.0, 1.0)
}

/// Inverse of [`lane_fraction`]: nearest index for a normalised position.
fn fraction_to_index(fraction: f32, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    if count == 1 {
        return Some(0);
    }
    let f = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    Some(((f * (count - 1) as f32).round() as usize).min(count - 1))
}

/// Pick a "nice" tick step (1, 2, 5, 10, 20, 50, ...) so ticks along a lane of
/// `width` px are at least `min_spacing` px apart. Every item is ticked when
/// they fit.
fn tick_stride(count: usize, width: f32, min_spacing: f32) -> usize {
    if count <= 2 || !(width > 0.0) || !(min_spacing > 0.0) {
        return 1;
    }
    let max_steps = ((width / min_spacing).floor() as usize).max(1);
    let intervals = count - 1;
    if intervals <= max_steps {
        return 1;
    }
    // ceil(intervals / max_steps), rounded up to 1, 2, 5 × 10^k.
    let raw = intervals.div_ceil(max_steps).max(1);
    let mut magnitude = 1usize;
    loop {
        for mult in [1usize, 2, 5] {
            let candidate = magnitude.saturating_mul(mult);
            if candidate >= raw {
                return candidate.max(1);
            }
        }
        match magnitude.checked_mul(10) {
            Some(next) => magnitude = next,
            None => return raw,
        }
    }
}

// ---------------------------------------------------------------------------
// Page scrubber
// ---------------------------------------------------------------------------

/// Height of the floating page scrubber popup, in points.
const SCRUBBER_H: f32 = 88.0;
/// Gap between the caller's anchor rect and the popup above it.
const SCRUBBER_GAP: f32 = 10.0;
/// Fade-in duration of the popup after [`PageScrubberState::show`].
const SCRUBBER_FADE: f64 = 0.12;
/// Inactivity after which a shown scrubber starts to fade away (2 seconds
/// without hovering the popup or dragging).
const SCRUBBER_IDLE_HIDE: f64 = 2.0;
/// Duration of the fade-out once the inactivity timeout has elapsed.
const SCRUBBER_FADE_OUT: f64 = 0.35;
/// Vertical centre of the scrubber track inside the popup.
const SCRUBBER_TRACK_Y: f32 = 55.0;
/// Horizontal padding between popup edge and track ends.
const SCRUBBER_TRACK_PAD: f32 = 24.0;
/// Forgiving vertical margin added above/below the 4 px lane for pointer hits.
const SCRUBBER_HIT_MARGIN_Y: f32 = 9.0;
/// Radius of the painted thumb while resting.
const SCRUBBER_THUMB_R: f32 = 7.5;
/// Repaint delay used while a fade is animating (fade-in or fade-out). Kept a
/// little above one 60 Hz frame so egui treats it as a timed wake-up (a delay
/// of exactly zero would be turned into an extra "outstanding" immediate
/// repaint that outlives the fade and would keep the hidden overlay repainting).
const SCRUBBER_ANIM_REPAINT: std::time::Duration = std::time::Duration::from_millis(20);
/// Radius of the painted thumb while being dragged.
const SCRUBBER_THUMB_DRAG_R: f32 = 8.5;
/// Extra forgiveness around the thumb when deciding whether a press grabs it.
const SCRUBBER_THUMB_GRAB_SLOP: f32 = 3.0;

/// Persistent state for the floating page scrubber. Store one in the viewer
/// (or on `Kalak`) and hand it to [`page_scrubber_overlay`] every frame.
///
/// The popup is **never** auto-opened by hovering or pressing a trigger: the
/// caller must explicitly call [`show`](Self::show) (kalak does this when the
/// user clicks the middle of the manga page). Once shown it stays open while
/// the pointer is over the popup or a drag is in progress, and fades itself
/// out after [`SCRUBBER_IDLE_HIDE`] seconds (2 s) without either; once the fade
/// has finished it is closed and only another [`show`](Self::show) brings it
/// back.
#[derive(Clone, Debug)]
pub struct PageScrubberState {
    /// Logical visibility: true from [`show`](Self::show) until the auto-hide
    /// fade has finished (or [`close`](Self::close) is called). Stays `true`
    /// while the popup fades in **and** while it fades out.
    pub open: bool,
    /// True while the primary button is held after a press that started on the
    /// scrubber bar (or its thumb). Once started, the drag follows the pointer
    /// anywhere in the window until the button is released.
    pub dragging: bool,
    /// Zero-based page the thumb/bubble currently previews: the page under the
    /// pointer while hovering the bar, or the dragged page while dragging
    /// (derived from the pointer x, clamped to the first/last page, wherever
    /// the pointer is in the window — vertically off the bar included); `None`
    /// otherwise.
    pub hover_page: Option<usize>,
    /// Timestamp (seconds) the current fade-in started.
    pub opened_at: f64,
    /// Timestamp of the last activity: the explicit [`show`](Self::show),
    /// hovering the popup, pressing or dragging. The inactivity countdown
    /// starts here.
    pub last_seen: f64,
    /// Current visual opacity `0.0..=1.0`: fade-in, steady `1.0`, or fade-out.
    pub opacity: f32,
    /// True while the inactivity fade-out is in progress.
    pub hiding: bool,
    /// Timestamp (seconds) the current fade-out started.
    pub hide_started_at: f64,
    /// Frame stamp (seconds) of the most recent overlay update; informational.
    pub last_tick: f64,
}

impl Default for PageScrubberState {
    fn default() -> Self {
        Self {
            open: false,
            dragging: false,
            hover_page: None,
            opened_at: 0.0,
            last_seen: f64::NEG_INFINITY,
            opacity: 0.0,
            hiding: false,
            hide_started_at: 0.0,
            last_tick: f64::NAN,
        }
    }
}

impl PageScrubberState {
    pub fn new() -> Self {
        Self::default()
    }

    /// True while the popup is logically open (including fade-in/fade-out) or
    /// a drag is in progress.
    pub fn is_open(&self) -> bool {
        self.open || self.dragging
    }

    /// Explicitly open (or re-open) the page scrubber at time `now` (seconds,
    /// e.g. `ctx.input(|i| i.time)`). Call this when the user clicks the middle
    /// of the manga page; nothing in [`page_scrubber_overlay`] opens the popup
    /// implicitly.
    ///
    /// * Hidden → visible: fades in over [`SCRUBBER_FADE`] seconds and resets
    ///   the inactivity timer.
    /// * Already visible: stays at full opacity and simply restarts the
    ///   inactivity timer.
    /// * Fading out: cancels the fade and fades back in from its current
    ///   opacity without a flash.
    ///
    /// Any stale hover highlight / drag is cleared.
    pub fn show(&mut self, now: f64) {
        let now = if now.is_finite() { now } else { 0.0 };
        let resume = if self.open {
            scrubber_visibility(self, now)
        } else {
            0.0
        };
        self.open = true;
        self.hiding = false;
        self.hide_started_at = 0.0;
        self.dragging = false;
        self.hover_page = None;
        self.last_seen = now;
        if resume > 0.0 {
            self.opened_at = scrubber_resume_opened_at(now, resume);
            self.opacity = resume;
        } else {
            self.opened_at = now;
            self.opacity = 0.0;
        }
    }

    /// Immediately close the popup, cancel any drag/fade and forget all timers.
    pub fn close(&mut self) {
        self.dragging = false;
        self.hover_page = None;
        self.open = false;
        self.opacity = 0.0;
        self.hiding = false;
        self.hide_started_at = 0.0;
        self.last_seen = f64::NEG_INFINITY;
    }
}

/// What [`page_scrubber_overlay`] wants the viewer to do this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageScrubberOutput {
    /// Page the reader should show now. `Some(page)` on the frame the scrubber
    /// bar (or its thumb) is pressed (click-to-jump), on every frame while the
    /// drag is held (live scrubbing from the pointer x clamped to the
    /// first/last page, wherever the pointer is in the window), and once more
    /// on release to commit the final dragged page regardless of where the
    /// pointer is released. `None` while merely hovering, while hidden, or
    /// after a drag has ended.
    pub target_page: Option<usize>,
    /// Page previewed by the thumb/bubble: the page under the pointer while
    /// hovering the bar, or the current dragged page (even while the pointer
    /// is vertically off the bar); `None` otherwise. Mirrors
    /// [`PageScrubberState::hover_page`].
    pub hover_page: Option<usize>,
    /// True while the primary button is held on a drag that started on the bar.
    pub dragging: bool,
    /// True while the popup is logically open: `true` during fade-in, steady
    /// display and fade-out, `false` once the fade-out has finished or before
    /// the first [`PageScrubberState::show`].
    pub open: bool,
}

impl PageScrubberOutput {
    /// True if the overlay is currently claiming pointer attention; callers
    /// can use this to suppress page-turn clicks / the chapter rail.
    pub fn is_active(&self) -> bool {
        self.open || self.dragging
    }
}

/// Compute the floating popup rectangle from the caller's anchor rect.
///
/// `trigger_rect` is used **only for positioning**: it need not be a visible
/// widget (kalak passes a synthetic bottom-centre anchor about 560 px wide).
/// The popup is centred over the anchor and at least 420 px wide (wider if the
/// anchor is wider, capped at 620 px), then capped to the screen width. It sits
/// `SCRUBBER_GAP` points above the anchor and is kept inside `screen`. If there
/// is no room above the anchor it is placed below it instead.
pub fn scrubber_popup_rect(trigger_rect: Rect, screen: Rect) -> Rect {
    let max_w = (screen.width() - 16.0).max(0.0);
    let w = trigger_rect.width().clamp(420.0, 620.0).min(max_w);
    let min_left = screen.left() + 8.0;
    let max_left = (screen.right() - 8.0 - w).max(min_left);
    let left = if max_left > min_left {
        (trigger_rect.center().x - w * 0.5).clamp(min_left, max_left)
    } else {
        min_left
    };
    let above = trigger_rect.top() - SCRUBBER_GAP - SCRUBBER_H;
    let below = trigger_rect.bottom() + SCRUBBER_GAP;
    let top = if above >= screen.top() + 8.0 {
        above
    } else if below + SCRUBBER_H <= screen.bottom() - 4.0 {
        below
    } else {
        above.max(screen.top() + 8.0)
    };
    Rect::from_min_size(pos2(left, top), vec2(w, SCRUBBER_H))
}

/// Horizontal lane (the visible track: x extent + 4 px thickness) inside the
/// popup. Everything painted (track, ticks, fill, thumb, bubble caret) and
/// every page↔x conversion uses this one rectangle, so the thumb sits exactly
/// on the page that a click at its centre selects.
fn scrubber_lane(popup: Rect) -> Rect {
    let y = popup.top() + SCRUBBER_TRACK_Y;
    let pad = SCRUBBER_TRACK_PAD.min((popup.width() * 0.12).max(8.0));
    Rect::from_min_max(
        pos2(popup.left() + pad, y - 2.0),
        pos2(popup.right() - pad, y + 2.0),
    )
}

/// Painted vertical centre of the scrubber track.
fn scrubber_track_y(lane: Rect) -> f32 {
    lane.center().y
}

/// The forgiving vertical band of the bar: the visible 4 px lane grown by
/// [`SCRUBBER_HIT_MARGIN_Y`] above and below (22 px tall in total). This covers
/// the painted thumb vertically at rest and while dragged.
fn scrubber_bar_band(lane: Rect) -> Rect {
    Rect::from_min_max(
        pos2(lane.left(), lane.top() - SCRUBBER_HIT_MARGIN_Y),
        pos2(lane.right(), lane.bottom() + SCRUBBER_HIT_MARGIN_Y),
    )
}

/// True when `p` is on the scrubber bar: inside the visible lane (grown
/// vertically by the forgiving margin) or on the thumb centred at `thumb_x`.
///
/// Used for hover previews and for deciding whether a press grabs the bar.
/// Presses anywhere else in the popup (title bubble, page labels, padding)
/// return `false` and therefore do nothing.
fn scrubber_pointer_on_bar(lane: Rect, thumb_x: f32, p: Pos2) -> bool {
    if !p.x.is_finite() || !p.y.is_finite() {
        return false;
    }
    let band = scrubber_bar_band(lane);
    if p.x >= band.left() && p.x <= band.right() && p.y >= band.top() && p.y <= band.bottom() {
        return true;
    }
    // The thumb overhangs the lane ends by its radius; grabbing that overhang
    // must count even though it is outside the lane rectangle.
    let thumb = pos2(thumb_x, scrubber_track_y(lane));
    p.distance(thumb) <= SCRUBBER_THUMB_R + SCRUBBER_THUMB_GRAB_SLOP
}

/// Page under the pointer while hovering the bar or its thumb; `None` when the
/// pointer is off the bar (over the popup's title, labels, padding, or away).
fn scrubber_hover_page(lane: Rect, page_count: usize, thumb_x: f32, p: Pos2) -> Option<usize> {
    if page_count == 0 || !scrubber_pointer_on_bar(lane, thumb_x, p) {
        return None;
    }
    x_to_page(lane, page_count, p.x)
}

/// Page a held drag wants for pointer position `p`.
///
/// A drag is only ever started by a press on the bar or its thumb, but once
/// started the pointer is captured: it may be anywhere in the window, so only
/// `p.x` matters and `p.y` is ignored — moving vertically off the bar (or
/// horizontally past either end, which clamps to the first/last page) keeps
/// scrubbing. `None` only when there are no pages or `p` is not finite.
fn scrubber_drag_page(lane: Rect, page_count: usize, p: Pos2) -> Option<usize> {
    if page_count == 0 || !p.x.is_finite() || !p.y.is_finite() {
        return None;
    }
    x_to_page(lane, page_count, p.x)
}

/// Current visual opacity `0.0..=1.0` of an open scrubber at time `now`.
fn scrubber_visibility(state: &PageScrubberState, now: f64) -> f32 {
    if !state.open {
        return 0.0;
    }
    if state.hiding {
        let elapsed = now - state.hide_started_at;
        if !(elapsed > 0.0) {
            return 1.0;
        }
        let t = (elapsed / SCRUBBER_FADE_OUT).clamp(0.0, 1.0) as f32;
        1.0 - ease_out_cubic(t)
    } else {
        let t = ((now - state.opened_at) / SCRUBBER_FADE).clamp(0.0, 1.0) as f32;
        ease_out_cubic(t)
    }
}

/// Inverse of the fade-in curve: the `opened_at` that makes the fade-in yield
/// `opacity` at time `now`, so a cancelled fade-out resumes from exactly where
/// it was instead of flashing to transparent.
fn scrubber_resume_opened_at(now: f64, opacity: f32) -> f64 {
    let o = opacity.clamp(0.0, 1.0) as f64;
    let t = 1.0 - (1.0 - o).cbrt();
    now - SCRUBBER_FADE * t
}

fn paint_page_scrubber(
    painter: &Painter,
    popup: Rect,
    lane: Rect,
    t: &Theme,
    page_count: usize,
    current: usize,
    hover: Option<usize>,
    dragging: bool,
) {
    let count = page_count;
    if count == 0 {
        return;
    }
    let current = current.min(count - 1);
    let hover = hover.map(|p| p.min(count - 1));

    // --- soft layered shadow.
    for (dy, grow, a) in [(8.0f32, 5.0f32, 52u8), (3.0, 1.5, 76u8)] {
        let shadow = popup.translate(vec2(0.0, dy)).expand(grow);
        painter.rect_filled(
            shadow,
            CornerRadius::same((13.0 + grow) as u8),
            Color32::from_black_alpha(a),
        );
    }
    painter.rect(
        popup,
        CornerRadius::same(13),
        with_alpha(t.panel, 0.975),
        Stroke::new(1.0_f32, with_alpha(mix(t.card_hover, t.muted, 0.45), 0.9)),
        StrokeKind::Inside,
    );
    // Thin top highlight for a polished glass edge.
    painter.rect_filled(
        Rect::from_min_max(
            pos2(popup.left() + 18.0, popup.top() + 1.0),
            pos2(popup.right() - 18.0, popup.top() + 2.0),
        ),
        CornerRadius::same(1),
        with_alpha(t.text, 0.07),
    );

    let y = scrubber_track_y(lane);

    // --- base track.
    let base = Rect::from_min_max(pos2(lane.left(), y - 2.0), pos2(lane.right(), y + 2.0));
    painter.rect_filled(base, CornerRadius::same(2), mix(t.card_hover, t.muted, 0.10));

    // --- tick marks below the track.
    let stride = tick_stride(count, lane.width(), 6.0);
    let tick_color = with_alpha(mix(t.card_hover, t.muted, 0.55), 0.9);
    let draw_tick = |index: usize, major: bool| {
        let x = index_to_x(lane, count, index);
        let half = if major { 5.0 } else { 3.5 };
        painter.line_segment(
            [pos2(x, y + 4.5), pos2(x, y + 4.5 + half)],
            Stroke::new(1.2_f32, tick_color),
        );
    };
    let mut i = 0usize;
    while i < count {
        draw_tick(i, i == 0 || i + 1 == count);
        i = i.saturating_add(stride.max(1));
    }
    if (count - 1) % stride.max(1) != 0 {
        draw_tick(count - 1, true);
    }

    let preview_page = hover.unwrap_or(current);
    let current_x = index_to_x(lane, count, current);
    let focus_x = index_to_x(lane, count, preview_page);
    let thumb_x = if dragging {
        focus_x.clamp(lane.left(), lane.right())
    } else {
        current_x
    };

    // --- accent fill up to the thumb.
    if thumb_x > lane.left() + 0.5 {
        let fill = Rect::from_min_max(pos2(lane.left(), y - 2.0), pos2(thumb_x, y + 2.0));
        painter.rect_filled(fill, CornerRadius::same(2), t.accent);
    }

    let face = readable_on(t.accent, t);
    let face_dim = with_alpha(face, 0.6);

    // --- marker for the page being left behind while the thumb is dragged.
    if dragging && preview_page != current {
        let cc = pos2(current_x, y);
        painter.circle_filled(cc, 6.5, with_alpha(t.accent, 0.22));
        painter.circle_stroke(cc, 5.0, Stroke::new(1.8_f32, with_alpha(t.accent, 0.95)));
    }

    // --- hover highlight at the page under the pointer (without pressing).
    if !dragging {
        if let Some(page) = hover {
            if page != current {
                let hc = pos2(focus_x, y);
                painter.circle_filled(hc, 10.0, with_alpha(t.accent, 0.20));
                painter.circle_filled(hc, 4.6, t.accent);
                painter.circle_stroke(hc, 4.6, Stroke::new(1.2_f32, with_alpha(face, 0.7)));
            }
        }
    }

    // --- draggable thumb.
    let thumb = pos2(thumb_x, y);
    let r = if dragging {
        SCRUBBER_THUMB_DRAG_R
    } else {
        SCRUBBER_THUMB_R
    };
    painter.circle_filled(thumb, r + 6.5, with_alpha(t.accent, 0.14));
    painter.circle_filled(thumb, r, t.accent);
    painter.circle_stroke(thumb, r, Stroke::new(1.4_f32, face_dim));
    painter.circle_filled(thumb, 2.6, face);

    // --- first / last page labels under the track.
    let label_font = FontId::proportional(10.0);
    let label_color = with_alpha(t.muted, 0.95);
    painter.text(
        pos2(lane.left(), y + 16.0),
        Align2::LEFT_TOP,
        "1",
        label_font.clone(),
        label_color,
    );
    if count > 1 {
        painter.text(
            pos2(lane.right(), y + 16.0),
            Align2::RIGHT_TOP,
            format!("{count}"),
            label_font,
            label_color,
        );
    }

    // --- bubble above the focus page (hover preview or dragged page).
    let text = format!("{} / {}", preview_page + 1, count);
    let bubble_font = FontId::proportional(12.0);
    let text_color = face;
    let galley = painter.layout_no_wrap(text, bubble_font, text_color);
    let gs = galley.size();
    let bw = (gs.x + 18.0).max(40.0);
    let bh = 24.0;
    let b_top = popup.top() + 8.0;
    let min_left = popup.left() + 8.0;
    let max_left = (popup.right() - 8.0 - bw).max(min_left);
    let b_left = if max_left > min_left {
        (focus_x - bw * 0.5).clamp(min_left, max_left)
    } else {
        min_left
    };
    let bubble = Rect::from_min_size(pos2(b_left, b_top), vec2(bw, bh));
    let caret_x = focus_x.clamp(bubble.left() + 8.0, bubble.right() - 8.0);
    if bubble.width() >= 16.0 {
        painter.add(Shape::convex_polygon(
            vec![
                pos2(caret_x - 5.0, bubble.bottom() - 0.5),
                pos2(caret_x + 5.0, bubble.bottom() - 0.5),
                pos2(caret_x, bubble.bottom() + 4.5),
            ],
            t.accent,
            Stroke::NONE,
        ));
    }
    painter.rect_filled(bubble, CornerRadius::same(8), t.accent);
    painter.galley(
        pos2(
            bubble.center().x - gs.x * 0.5,
            bubble.center().y - gs.y * 0.5,
        ),
        galley,
        text_color,
    );
}

/// Self-managed page scrubber overlay.
///
/// Call this **once per frame after the bottom bar has been laid out**, passing
/// an anchor rectangle (`trigger_rect`) that positions the popup. It is used
/// only for placement: kalak passes a synthetic bottom-centre rect about 560 px
/// wide (see [`scrubber_popup_rect`]); no real widget is needed. The function
/// creates a foreground `egui::Area` (with `id`) only while the popup is
/// visible, so it floats above the reader without reserving layout space.
///
/// Opening:
///
/// * The overlay **never opens itself** — not from hovering, clicking or
///   dragging `trigger_rect`, the old popup position, or anywhere else. The
///   caller explicitly opens it with [`PageScrubberState::show`] (kalak does
///   this on a middle-click in the middle of the manga page).
/// * With `page_count == 0` (or a popup too narrow to host a bar) the state is
///   closed and nothing is drawn.
///
/// Pointer interaction (only while open):
///
/// * The bar's hit zone is the visible 4 px track grown by a forgiving
///   [`SCRUBBER_HIT_MARGIN_Y`] points above and below, plus the thumb circle
///   (which overhangs the lane ends by its radius). Pressing the popup
///   background, title bubble, page labels or side padding does **nothing**.
/// * Pressing the bar or thumb immediately jumps to the page under that x and
///   returns it as `target_page` (live scrubbing starts at once).
/// * Once a press has started a drag, the pointer is captured: while the
///   button is held the drag tracks the pointer **anywhere in the window**,
///   including vertically off the bar and horizontally past either end. Every
///   frame updates `target_page` and `hover_page` from the pointer x clamped to
///   page `0` / `page_count - 1`, so the thumb, track fill and bubble follow
///   the dragged page even when the pointer is far above or below the bar.
/// * Releasing commits the final dragged page once more as `target_page`,
///   regardless of where the pointer is released (on the bar, off it
///   vertically, or past either end). After release the popup stays open and
///   `hover_page` only previews again if the pointer is on the bar/thumb.
/// * Hovering the bar (and its thumb) while no drag is in progress only
///   previews: `hover_page` is set, the bubble and highlight marker follow the
///   pointer, `target_page` stays `None` and the thumb stays on the current
///   page. Hovering the popup background, or above/below/beside the bar with
///   no drag in progress, never previews.
/// * Hovering anywhere on the popup counts as activity for the inactivity
///   timer; pressing a non-bar area changes nothing else.
///
/// Auto fade / hide:
///
/// * After a [`show`](PageScrubberState::show), if the popup is neither hovered
///   nor being dragged for [`SCRUBBER_IDLE_HIDE`] seconds (2 s), it fades out
///   smoothly over [`SCRUBBER_FADE_OUT`] seconds (0.35 s) and is then marked
///   closed (`open == false`, `opacity == 0`), stops painting and stops
///   requesting repaints. It stays hidden until the caller calls `show` again.
/// * Hovering the popup or bar resets the inactivity timer; every frame of a
///   drag resets it too (and the release frame itself). Returning during the
///   fade-out cancels the fade and fades back in from the current opacity.
/// * `output.open` is `true` during fade-in, steady display and fade-out, and
///   turns `false` on the frame the fade completes. `state.opacity` exposes
///   the current `0.0..=1.0` visual opacity for callers that want it.
///
/// The page coordinate space is zero-based; `current` is clamped. Callers
/// should suppress page-turn clicks and hide the chapter rail while
/// `out.open || out.dragging`.
pub fn page_scrubber_overlay(
    ctx: &egui::Context,
    id: Id,
    state: &mut PageScrubberState,
    trigger_rect: Rect,
    page_count: usize,
    current: usize,
) -> PageScrubberOutput {
    let mut output = PageScrubberOutput::default();
    let (now, mut pointer, mut latest, interact, pressed, down, released) = ctx.input(|i| {
        (
            i.time,
            i.pointer.hover_pos(),
            i.pointer.latest_pos(),
            i.pointer.interact_pos(),
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.primary_released(),
        )
    });
    // Some input paths (accessibility clicks, synthetic/touch taps) deliver a
    // press without a lingering hover position. Fall back to the interaction
    // position so those presses can still land on the scrubber bar.
    if pointer.is_none() {
        pointer = interact;
    }
    if latest.is_none() {
        latest = pointer;
    }
    let screen = ctx.screen_rect();
    let popup = scrubber_popup_rect(trigger_rect, screen);
    let lane = scrubber_lane(popup);

    // Hidden: paint nothing, claim no pointer input and never open from hover,
    // press or trigger interaction. Only `PageScrubberState::show` re-opens it.
    if !state.open {
        state.dragging = false;
        state.hover_page = None;
        state.opacity = 0.0;
        state.hiding = false;
        return output;
    }
    if page_count == 0 || popup.width() < 80.0 || lane.width() < 16.0 || !now.is_finite() {
        state.close();
        return output;
    }
    let current = current.min(page_count - 1);
    let current_x = index_to_x(lane, page_count, current);

    // A fade-out that already ran its full course before this frame: close.
    if state.hiding && now - state.hide_started_at >= SCRUBBER_FADE_OUT {
        state.close();
        return output;
    }
    // Opacity at the start of the frame (also used if the fade is cancelled).
    let mut opacity = scrubber_visibility(state, now);

    let over_popup = pointer.is_some_and(|p| popup.expand2(vec2(0.0, 2.0)).contains(p));

    // --- press: only the scrubber bar (lane + vertical margin) or its thumb.
    if pressed && !state.dragging {
        if let Some(p) = latest.or(pointer) {
            if scrubber_pointer_on_bar(lane, current_x, p) {
                if let Some(page) = x_to_page(lane, page_count, p.x) {
                    state.dragging = true;
                    state.hover_page = Some(page);
                    state.last_seen = now;
                    output.target_page = Some(page);
                }
            }
        }
    }

    if state.dragging {
        // Held: the press captured the pointer, so the drag tracks it anywhere
        // in the window. Only x matters; y is ignored so dragging vertically
        // off the bar keeps scrubbing, and x clamps to the first / last page
        // inside `scrubber_drag_page`.
        if let Some(p) = latest.or(pointer) {
            if let Some(page) = scrubber_drag_page(lane, page_count, p) {
                state.hover_page = Some(page);
            }
        }
        state.last_seen = now;
        if released || !down {
            let final_page = state.hover_page;
            state.dragging = false;
            state.last_seen = now;
            if let Some(page) = final_page {
                output.target_page = Some(page);
            }
            // After release the popup stays open; the preview follows the
            // pointer only if it is actually on the bar.
            state.hover_page =
                pointer.and_then(|p| scrubber_hover_page(lane, page_count, current_x, p));
        } else {
            // Live feedback every held frame, including off the bar vertically.
            output.target_page = state.hover_page;
        }
        output.hover_page = state.hover_page;
    } else {
        // Not pressing: preview only while hovering the bar itself.
        state.hover_page =
            pointer.and_then(|p| scrubber_hover_page(lane, page_count, current_x, p));
        output.hover_page = state.hover_page;
    }

    // --- activity, inactivity timeout, fade-in / fade-out.
    let active = state.dragging || over_popup;
    if active {
        state.last_seen = now;
        if state.hiding {
            // Hovered / used again during fade-out: reverse it smoothly.
            state.hiding = false;
            state.opened_at = scrubber_resume_opened_at(now, opacity);
        }
    } else if !state.hiding && now - state.last_seen >= SCRUBBER_IDLE_HIDE {
        state.hiding = true;
        // The idle countdown started when activity last happened, not when this
        // frame noticed it, so sparse frames still fade on time.
        state.hide_started_at = state.last_seen + SCRUBBER_IDLE_HIDE;
    }
    if state.hiding && now - state.hide_started_at >= SCRUBBER_FADE_OUT {
        state.close();
        return output;
    }
    opacity = scrubber_visibility(state, now);
    state.opacity = opacity;
    state.last_tick = now;

    output.dragging = state.dragging;
    output.open = state.open;

    // --- paint on the foreground layer so the popup floats over the reader.
    let on_bar = pointer.is_some_and(|p| scrubber_pointer_on_bar(lane, current_x, p));
    if state.open && opacity > 0.0 {
        let t = theme::active();
        let hover = state.hover_page;
        let dragging = state.dragging;
        let _ = egui::Area::new(id)
            .order(Order::Foreground)
            .movable(false)
            .interactable(true)
            .fade_in(false)
            .fixed_pos(popup.min)
            .show(ctx, |ui| {
                let _ = ui.allocate_exact_size(popup.size(), Sense::click_and_drag());
                let mut painter = ui.painter().clone();
                painter.set_opacity(opacity);
                paint_page_scrubber(
                    &painter, popup, lane, &t, page_count, current, hover, dragging,
                );
            });
        if state.dragging {
            ctx.set_cursor_icon(CursorIcon::Grabbing);
        } else if on_bar {
            ctx.set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
    }
    // egui only runs another frame when input arrives or a repaint is
    // requested. Keep frames coming while the fade-in or fade-out is running;
    // while steady and idle, wake up exactly when the 2 s inactivity timeout
    // elapses so the fade starts on time with a stationary mouse. Once hidden
    // nothing is requested and the overlay settles.
    if state.open {
        let fading_in = now - state.opened_at < SCRUBBER_FADE;
        if state.hiding || fading_in {
            ctx.request_repaint_after(SCRUBBER_ANIM_REPAINT);
        } else if !state.dragging && !over_popup {
            let remaining = (state.last_seen + SCRUBBER_IDLE_HIDE - now).max(0.0);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining));
        }
    }
    output
}

// ---------------------------------------------------------------------------
// Fast chapter jump rail
// ---------------------------------------------------------------------------

/// Height of the floating chapter rail, in points.
const RAIL_H: f32 = 98.0;
/// Gap between the bottom bar top and the bottom of the rail.
const RAIL_GAP: f32 = 12.0;
/// Show zone: pointer must be within this many points above the bottom bar.
const RAIL_SHOW_ZONE: f32 = 28.0;
/// ...for at least this long, so a fast mouse sweep does not flash the rail.
const RAIL_DWELL: f64 = 0.14;
/// Hide hysteresis: once shown, the rail stays until the pointer is this far
/// above the bottom bar (or leaves the area sideways).
const RAIL_HIDE_ZONE: f32 = 150.0;
/// Time the rail lingers after a drag release before sliding away.
const RAIL_LINGER: f64 = 1.6;
/// Time the rail lingers after being summoned with the mouse wheel.
const RAIL_WHEEL_LINGER: f64 = 1.8;
/// Animation smoothing time constant (seconds).
const RAIL_FADE_TAU: f32 = 0.05;
/// The rail ignores pointer presses until it is at least this visible.
const RAIL_INTERACT_ANIM: f32 = 0.35;
/// Animation values this close to the target snap to it exactly, so "is it
/// still animating?" checks (`anim > 0.0`) always agree with the painter.
const RAIL_ANIM_SNAP: f32 = 0.006;

/// One chapter entry shown on the jump rail.
///
/// `page` / `pages` describe the reading position to preview for this chapter
/// (`page` is zero-based). Pass `pages == 0` when the progress is unknown —
/// the label then shows just the chapter name. For the chapter currently open,
/// supply the live viewer index and page count.
#[derive(Clone, Copy, Debug)]
pub struct ChapterRailItem<'a> {
    pub label: &'a str,
    pub page: usize,
    pub pages: usize,
}

impl<'a> ChapterRailItem<'a> {
    /// A chapter with no known page progress: previews as just `label`.
    pub fn new(label: &'a str) -> Self {
        Self {
            label,
            page: 0,
            pages: 0,
        }
    }

    /// A chapter with known page progress: previews as `"label · page / pages"`
    /// (1-based display).
    pub fn with_progress(label: &'a str, page: usize, pages: usize) -> Self {
        Self { label, page, pages }
    }
}

/// Persistent state for the bottom-edge chapter jump rail. Store one in the
/// viewer (or on `Kalak`); all fields are public so it can live alongside the
/// rest of the viewer state without special accessors.
#[derive(Clone, Debug)]
pub struct ChapterRailState {
    /// Logical visibility: true while the rail is summoned (including while
    /// it is fading in, being dragged, or waiting for its hide timeout).
    pub visible: bool,
    /// True while the handle is held and being dragged.
    pub dragging: bool,
    /// Normalised `0.0..=1.0` position of the pointer along the chapter track
    /// while dragging; `None` otherwise.
    pub drag_pos: Option<f32>,
    /// Last known pointer y coordinate (useful for debugging / tests).
    pub last_pointer_y: f32,
    /// Timestamp (seconds) the rail was last shown from hidden.
    pub shown_at: f64,
    /// Current animation progress: `0.0` hidden, `1.0` fully shown.
    pub anim: f32,
    /// Timestamp of the previous animation tick.
    pub last_tick: f64,
    /// Internal: when the pointer entered the bottom show zone.
    pub hot_since: Option<f64>,
    /// Internal: scheduled auto-hide timestamp (after release / wheel).
    pub hide_at: Option<f64>,
    /// True when summoned programmatically with [`show`](Self::show): moving
    /// the pointer away does not dismiss it (only `hide`, the hide timeout, or
    /// interacting with it does).
    pub pinned: bool,
    /// True after the rail has hidden itself (timeout / pointer away / `hide`)
    /// until the pointer leaves the bottom hot strip. While latched, resting in
    /// the strip does not summon the rail again, so an auto-hidden rail cannot
    /// immediately re-appear under a stationary pointer.
    pub hot_latched: bool,
}

impl Default for ChapterRailState {
    fn default() -> Self {
        Self {
            visible: false,
            dragging: false,
            drag_pos: None,
            last_pointer_y: f32::NAN,
            shown_at: 0.0,
            anim: 0.0,
            last_tick: f64::NAN,
            hot_since: None,
            hide_at: None,
            pinned: false,
            hot_latched: false,
        }
    }
}

impl ChapterRailState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Summon the rail programmatically (e.g. a keyboard shortcut or a UI
    /// button). It animates in and stays open (pinned) until
    /// [`hide`](Self::hide) is called — the pointer moving away does not
    /// dismiss it. Passing the current frame time as `now` keeps `shown_at`
    /// meaningful.
    pub fn show(&mut self, now: f64) {
        if !self.visible {
            self.shown_at = now;
        }
        self.visible = true;
        self.dragging = false;
        self.drag_pos = None;
        self.hot_since = None;
        self.hide_at = None;
        self.pinned = true;
        self.hot_latched = false;
    }

    /// Hide the rail gracefully (it fades/slides out) and cancel any drag.
    pub fn hide(&mut self) {
        self.visible = false;
        self.dragging = false;
        self.drag_pos = None;
        self.hot_since = None;
        self.hide_at = None;
        self.pinned = false;
        self.hot_latched = true;
    }

    /// True while the rail is logically shown or still animating on screen.
    pub fn is_active(&self) -> bool {
        self.visible || self.dragging || self.anim > 0.0
    }
}

/// What [`chapter_rail`] did / wants this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChapterRailOutput {
    /// Set on the frame a chapter is chosen by releasing the drag or clicking
    /// the rail. Only `Some(index)` when `index != current` (choosing the
    /// current chapter is a no-op, so `None`).
    pub committed: Option<usize>,
    /// Chapter currently previewed: the dragged-to chapter while dragging, the
    /// chapter under the pointer while hovering the rail, otherwise `current`.
    /// `None` only when the rail is not on screen.
    pub preview: Option<usize>,
    /// True while the handle is being dragged.
    pub dragging: bool,
    /// True while the rail is on screen (including fade-in / fade-out frames).
    pub visible: bool,
}

/// Compute where the floating chapter rail sits for a reader `area` whose
/// bottom controls start at `bottom_bar_top`.
///
/// The rail is horizontally centred, 200–620 px wide (leaving margins inside
/// `area`), sits `RAIL_GAP` above the bottom bar and is kept inside the top of
/// `area`. Returns `None` for an empty chapter list or an area too small to
/// hold a usable rail.
pub fn chapter_rail_rect(area: Rect, bottom_bar_top: f32, chapter_count: usize) -> Option<Rect> {
    if chapter_count == 0
        || !area.width().is_finite()
        || !area.height().is_finite()
        || area.width() < 232.0
        || area.height() < RAIL_H + 24.0
        || !bottom_bar_top.is_finite()
    {
        return None;
    }
    let w = (area.width() - 48.0).clamp(200.0, 620.0).min(area.width() - 16.0);
    let left = area.center().x - w * 0.5;
    let bottom = (bottom_bar_top - RAIL_GAP).min(area.bottom() - 4.0);
    let top = (bottom - RAIL_H).max(area.top() + 6.0);
    Some(Rect::from_min_size(pos2(left, top), vec2(w, RAIL_H)))
}

/// Horizontal lane (x extent + track thickness) inside the rail.
fn rail_lane(rail: Rect) -> Rect {
    let y = rail.top() + 64.0;
    Rect::from_min_max(
        pos2(rail.left() + 30.0, y - 2.0),
        pos2(rail.right() - 30.0, y + 2.0),
    )
}

fn paint_chapter_rail(
    painter: &Painter,
    rail: Rect,
    lane: Rect,
    t: &Theme,
    chapters: &[ChapterRailItem<'_>],
    current: usize,
    active_idx: usize,
    hover_idx: Option<usize>,
    dragging: bool,
) {
    let count = chapters.len();
    if count == 0 {
        return;
    }
    let current = current.min(count - 1);
    let active_idx = active_idx.min(count - 1);
    let hover_idx = hover_idx.map(|h| h.min(count - 1));

    // --- soft layered shadow.
    for (dy, grow, a) in [(12.0f32, 8.0f32, 56u8), (5.0, 3.0, 92u8)] {
        let shadow = rail.translate(vec2(0.0, dy)).expand(grow);
        painter.rect_filled(
            shadow,
            CornerRadius::same((16.0 + grow) as u8),
            Color32::from_black_alpha(a),
        );
    }
    // --- translucent rounded glass panel.
    painter.rect(
        rail,
        CornerRadius::same(16),
        with_alpha(t.panel, 0.94),
        Stroke::new(1.0_f32, with_alpha(mix(t.card_hover, t.muted, 0.42), 0.9)),
        StrokeKind::Inside,
    );
    painter.rect_filled(
        Rect::from_min_max(
            pos2(rail.left() + 18.0, rail.top() + 1.0),
            pos2(rail.right() - 18.0, rail.top() + 2.0),
        ),
        CornerRadius::same(1),
        with_alpha(t.text, 0.07),
    );

    // --- top row: live preview label + contextual hint.
    let active_item = &chapters[active_idx];
    let label = format_chapter_progress(active_item.label, active_item.page, active_item.pages);
    let show_hint = rail.width() >= 350.0;
    let label_max = rail.width() - 40.0 - if show_hint { 134.0 } else { 0.0 };
    let label_font = FontId::proportional(14.5);
    let fitted = elide(painter, &label, &label_font, t.text, label_max.max(24.0));
    if !fitted.is_empty() {
        painter.text(
            pos2(rail.left() + 20.0, rail.top() + 15.0),
            Align2::LEFT_TOP,
            fitted,
            label_font,
            t.text,
        );
    }
    if show_hint {
        let hint = if dragging {
            "Release to jump"
        } else if hover_idx.is_some() {
            "Click to jump"
        } else {
            "Drag to jump chapters"
        };
        painter.text(
            pos2(rail.right() - 20.0, rail.top() + 19.0),
            Align2::RIGHT_TOP,
            hint,
            FontId::proportional(10.5),
            with_alpha(t.muted, 0.95),
        );
    }

    let y = lane.center().y;

    // --- base track.
    let base = Rect::from_min_max(pos2(lane.left(), y - 2.0), pos2(lane.right(), y + 2.0));
    painter.rect_filled(base, CornerRadius::same(2), mix(t.card_hover, t.muted, 0.10));

    // --- chapter tick marks (subsampled to a nice stride when chapters are dense).
    let stride = tick_stride(count, lane.width(), 5.0).max(1);
    let tick_color = with_alpha(mix(t.muted, t.card_hover, 0.18), 0.72);
    let draw_tick = |index: usize, major: bool| {
        let x = index_to_x(lane, count, index);
        let half = if major { 8.5 } else { 6.0 };
        painter.line_segment(
            [pos2(x, y - half), pos2(x, y + half)],
            Stroke::new(if major { 1.5_f32 } else { 1.25_f32 }, tick_color),
        );
    };
    let mut i = 0usize;
    while i < count {
        draw_tick(i, i == 0 || i + 1 == count);
        i = i.saturating_add(stride);
    }
    if (count - 1) % stride != 0 {
        draw_tick(count - 1, true);
    }

    // --- accent progress fill up to the active (preview) chapter.
    let active_x = index_to_x(lane, count, active_idx);
    if active_x > lane.left() + 0.5 {
        let fill = Rect::from_min_max(pos2(lane.left(), y - 2.0), pos2(active_x, y + 2.0));
        painter.rect_filled(fill, CornerRadius::same(2), t.accent);
    }

    let face = readable_on(t.accent, t);

    // --- current-chapter marker (visible when the handle is pulled elsewhere).
    let current_x = index_to_x(lane, count, current);
    if active_idx != current {
        let cc = pos2(current_x, y);
        painter.circle_filled(cc, 5.2, t.accent);
        painter.circle_stroke(cc, 5.2, Stroke::new(1.5_f32, with_alpha(face, 0.85)));
    }

    // --- hover ghost marker at the chapter a click would jump to.
    if let Some(h) = hover_idx {
        if !dragging && h != active_idx {
            let hc = pos2(index_to_x(lane, count, h), y);
            painter.circle_filled(hc, 7.0, with_alpha(t.text, 0.18));
            painter.circle_stroke(hc, 5.2, Stroke::new(1.8_f32, with_alpha(t.text, 0.95)));
        }
    }

    // --- large draggable handle.
    let hc = pos2(active_x, y);
    painter.circle_filled(hc, 20.0, with_alpha(t.accent, 0.12));
    painter.circle_filled(hc, 15.0, with_alpha(t.accent, 0.22));
    let hr = if dragging { 11.5 } else { 10.5 };
    painter.circle_filled(hc, hr, t.accent);
    painter.circle_stroke(hc, hr - 3.0, Stroke::new(1.4_f32, with_alpha(face, 0.55)));
    painter.circle_filled(hc, 3.0, face);
}

/// Advance the rail animation one frame toward `target` (0 or 1).
///
/// `was_active` says whether the rail was logically visible/dragging at the
/// start of this frame. It only matters after a long gap without calls: a hide
/// that happened while we were not being called snaps to zero (no ghost),
/// whereas a hide that happens on this very frame still fades out smoothly.
fn advance_rail_anim(
    anim: &mut f32,
    last_tick: &mut f64,
    now: f64,
    target: f32,
    was_active: bool,
) -> f32 {
    if !now.is_finite() {
        return *anim;
    }
    let raw_dt = if last_tick.is_finite() {
        (now - *last_tick).max(0.0)
    } else {
        1.0 / 60.0
    };
    *last_tick = now;
    if !anim.is_finite() {
        *anim = 0.0;
    }
    // If nobody called us for a while (e.g. the overlay was suppressed while a
    // popup was open), don't resurrect a stale rail: a hide that would have
    // finished in the meantime snaps straight to zero. A hide triggered on
    // this frame (was_active) instead starts its fade with a normal step.
    if !was_active && target <= 0.0 && raw_dt > 0.2 {
        *anim = 0.0;
        return 0.0;
    }
    let dt = raw_dt.min(0.05) as f32;
    let k = 1.0 - (-dt / RAIL_FADE_TAU).exp();
    *anim += (target - *anim) * k;
    if (*anim - target).abs() < RAIL_ANIM_SNAP {
        *anim = target;
    }
    *anim = anim.clamp(0.0, 1.0);
    *anim
}

/// Self-managed bottom-edge chapter jump rail.
///
/// Call once per frame (after the central reader area is laid out) with:
///
/// * `ctx` – egui context (time, pointer and scroll input are read from it);
/// * `id` – unique id for the foreground overlay area, e.g.
///   `egui::Id::new("kalak_chapter_rail")`;
/// * `state` – persistent [`ChapterRailState`] (default-initialise it once);
/// * `area` – the reader content rectangle (not including the bars);
/// * `bottom_bar_top` – y of the top edge of the bottom controls;
/// * `chapters` – ordered chapter labels (bottom-to-top reading order as shown
///   in the viewer's chapter list);
/// * `current` – zero-based index of the open chapter.
///
/// Activation:
///
/// * **Pull down:** resting the pointer in the bottom 28 px of the reader area
///   (just above `bottom_bar_top`) for ~0.14 s summons the rail. It then stays
///   put while the pointer is near the bottom or over the rail itself; moving
///   well away (> 150 px above the bar or out sideways) hides it. The gap
///   between show and hide thresholds is deliberate hysteresis against flicker.
/// * **Wheel down:** scrolling down (content-moving-down delta is positive, so
///   wheel-down is a negative `raw_scroll_delta.y`) while the pointer is in
///   the lower 45% of the reader also summons it, with an auto-hide timeout.
///   On that frame `raw_scroll_delta.y` / `smooth_scroll_delta.y` are zeroed so
///   a viewer that handles wheel-zoom later in the frame (as kalak's viewer
///   does) does not zoom out underneath the gesture; call this before reader
///   zoom handling. Wheel-up and wheel input away from the bottom are never
///   touched, so normal zooming is unaffected.
/// * **Programmatic:** call [`ChapterRailState::show`] with the current time.
///
/// Interaction & output:
///
/// * The rail draws as a floating, translucent rounded bar above the bottom
///   controls with chapter tick marks, an accent progress fill, a highlighted
///   current-chapter marker and a large draggable handle. The top row is a live
///   preview label such as `"Chapter 12 · 34 / 180"`.
/// * Pressing inside the rail starts a drag immediately. Moving horizontally
///   updates the live preview (`output.preview`) and label, even when the
///   pointer leaves the rail or the window; positions beyond the ends clamp to
///   the first/last chapter.
/// * Releasing commits: `output.committed = Some(index)` when the chosen
///   chapter differs from `current` (choosing the current chapter is a no-op).
///   After release the rail lingers ~1.6 s (or hides early if the pointer moves
///   away) and fades out.
/// * Clicking the rail without moving behaves like a press+release at that x
///   and commits that chapter.
/// * Pointer input is only claimed while the rail is visible: when hidden no
///   area is created, so the reader underneath keeps all clicks and drags. The
///   only wheel events consumed are the wheel-down-near-bottom gesture that
///   summons / keeps the rail open. If the page scrubber opens, call
///   [`ChapterRailState::hide`] (or skip this call) so the two overlays do not
///   stack.
///
/// While `output.dragging` is true the caller must not act on reader clicks,
/// page turns or zoom for that frame.
pub fn chapter_rail(
    ctx: &egui::Context,
    id: Id,
    state: &mut ChapterRailState,
    area: Rect,
    bottom_bar_top: f32,
    chapters: &[ChapterRailItem<'_>],
    current: usize,
) -> ChapterRailOutput {
    let mut output = ChapterRailOutput::default();
    let count = chapters.len();
    let (now, mut pointer, mut latest, interact, pressed, down, released, scroll_y) = ctx.input(|i| {
        (
            i.time,
            i.pointer.hover_pos(),
            i.pointer.latest_pos(),
            i.pointer.interact_pos(),
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.primary_released(),
            i.raw_scroll_delta.y,
        )
    });
    if pointer.is_none() {
        pointer = interact;
    }
    if latest.is_none() {
        latest = pointer;
    }
    if count == 0 {
        state.hide();
        state.anim = 0.0;
        state.last_tick = now;
        return output;
    }
    let current = current.min(count - 1);
    let Some(rail) = chapter_rail_rect(area, bottom_bar_top, count) else {
        state.hide();
        state.anim = 0.0;
        state.last_tick = now;
        return output;
    };
    if let Some(p) = pointer {
        state.last_pointer_y = p.y;
    }
    let screen = ctx.screen_rect();
    let lane = rail_lane(rail);
    let rail_hit = rail.expand2(vec2(6.0, 4.0));
    // Logical visibility at the start of the frame (before timers / input are
    // processed): tells the animator whether a hide is happening right now.
    let was_active = state.visible || state.dragging;

    // --- automatic activation via the bottom hot strip (with dwell).
    let in_show_zone = pointer.is_some_and(|p| {
        p.x >= area.left()
            && p.x <= area.right()
            && p.y >= bottom_bar_top - RAIL_SHOW_ZONE
            && p.y < bottom_bar_top
    });
    // Leaving the strip re-arms hover activation. While the pointer stays in
    // the strip after an auto-hide, `hot_latched` keeps the rail hidden so a
    // timeout is not undone by the very next dwell.
    if !in_show_zone {
        state.hot_latched = false;
    }
    if !state.visible && !state.dragging {
        if in_show_zone {
            if state.hot_latched {
                state.hot_since = None;
            } else {
                let since = *state.hot_since.get_or_insert(now);
                if now - since >= RAIL_DWELL {
                    state.visible = true;
                    state.shown_at = now;
                    state.hot_since = None;
                    state.hide_at = None;
                    state.drag_pos = None;
                    state.dragging = false;
                    state.pinned = false;
                }
            }
        } else {
            state.hot_since = None;
        }
    } else {
        state.hot_since = None;
    }

    // --- wheel-down near the bottom summons / keeps the rail open.
    let wheel_down = scroll_y < -0.5;
    let wheel_summon = wheel_down
        && pointer.is_some_and(|p| {
            p.x >= area.left()
                && p.x <= area.right()
                && p.y >= area.top() + area.height() * 0.55
                && p.y <= screen.bottom() + 1.0
        });
    if wheel_summon && !state.dragging {
        if !state.visible {
            state.shown_at = now;
        }
        state.visible = true;
        state.hide_at = Some(now + RAIL_WHEEL_LINGER);
        state.hot_since = None;
        state.pinned = false;
        state.hot_latched = false;
        // Claim this wheel notch for the rail gesture so the reader does not
        // zoom out underneath the rail while it is being summoned. Only the
        // wheel-down-near-the-bottom gesture is claimed; all other scrolling
        // (zoom in, wheel in the upper area, wheel while hidden elsewhere) is
        // left completely untouched for the caller.
        ctx.input_mut(|i| {
            i.raw_scroll_delta.y = 0.0;
            i.smooth_scroll_delta.y = 0.0;
        });
    }

    // --- press / drag / release on the rail itself.
    if pressed && !state.dragging && state.visible && state.anim >= RAIL_INTERACT_ANIM {
        if let Some(p) = latest.or(pointer) {
            if rail_hit.contains(p) {
                state.dragging = true;
                state.drag_pos = Some(lane_fraction(lane, p.x));
                state.hide_at = None;
                state.hot_since = None;
                state.pinned = false;
                state.hot_latched = false;
            }
        }
    }
    if state.dragging {
        if let Some(p) = latest.or(pointer) {
            state.drag_pos = Some(lane_fraction(lane, p.x));
            state.last_pointer_y = p.y;
        }
        state.visible = true;
        state.hide_at = None;
        if released || !down {
            let chosen = state.drag_pos.and_then(|f| fraction_to_index(f, count));
            state.dragging = false;
            state.drag_pos = None;
            state.hide_at = Some(now + RAIL_LINGER);
            if let Some(index) = chosen {
                if index != current {
                    output.committed = Some(index);
                }
            }
        }
    } else if state.visible && !state.pinned {
        let away = match pointer {
            None => true,
            Some(p) => {
                !rail_hit.contains(p)
                    && (p.y < bottom_bar_top - RAIL_HIDE_ZONE
                        || p.x < area.left() - 24.0
                        || p.x > area.right() + 24.0
                        || p.y > screen.bottom() + 2.0)
            }
        };
        if away {
            state.visible = false;
            state.hide_at = None;
            state.hot_latched = true;
        } else if let Some(deadline) = state.hide_at {
            if now >= deadline {
                state.visible = false;
                state.hide_at = None;
                state.hot_latched = true;
            }
        }
    }

    // --- animate in/out and paint.
    let target = if state.visible || state.dragging { 1.0 } else { 0.0 };
    let anim = advance_rail_anim(
        &mut state.anim,
        &mut state.last_tick,
        now,
        target,
        was_active,
    );
    // egui only paints again when input arrives or a repaint is requested.
    // Drive the time-based parts explicitly: the slide/fade itself, the dwell
    // timer that summons the rail, and the auto-hide deadline after a release
    // or wheel summon. Once fully shown and idle (no deadline) nothing is
    // requested, so a stationary rail costs no frames.
    if anim != target {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
    if let Some(since) = state.hot_since {
        if !state.visible && !state.dragging {
            let wait = (since + RAIL_DWELL - now).clamp(0.0, 60.0);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
        }
    }
    if state.visible && !state.dragging {
        if let Some(deadline) = state.hide_at {
            let wait = (deadline - now).clamp(0.0, 3600.0);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
        }
    }
    if anim <= 0.0 {
        state.anim = 0.0;
        return output;
    }
    // Hover preview only when the pointer is actually on the rail panel, not
    // merely inside the slightly enlarged press hit-box or the bottom hot strip.
    let over_rail = pointer.is_some_and(|p| rail.contains(p));
    let live_hover = state.visible && anim > 0.5 && over_rail;
    let hover_idx = if state.dragging || !live_hover {
        None
    } else {
        pointer.and_then(|p| x_to_page(lane, count, p.x))
    };
    let preview_idx = if state.dragging {
        // The handle follows the drag even outside the lane (clamped).
        state.drag_pos.and_then(|f| fraction_to_index(f, count))
    } else if live_hover {
        hover_idx
    } else {
        None
    };
    let active_idx = preview_idx.unwrap_or(current);
    output.preview = Some(active_idx);
    output.dragging = state.dragging;
    output.visible = true;

    if state.dragging {
        ctx.set_cursor_icon(CursorIcon::Grabbing);
    } else if live_hover {
        ctx.set_cursor_icon(CursorIcon::Grab);
    }

    // Slide up 12 px while fading in; opacity follows the eased animation.
    let slide = (1.0 - anim).powi(2) * 12.0;
    let opacity = (anim * anim * (3.0 - 2.0 * anim)).clamp(0.0, 1.0);
    let visual_rail = rail.translate(vec2(0.0, slide));
    let visual_lane = lane.translate(vec2(0.0, slide));
    let t = theme::active();
    let _ = egui::Area::new(id)
        .order(Order::Foreground)
        .movable(false)
        .interactable(true)
        .fade_in(false)
        .fixed_pos(visual_rail.min)
        .show(ctx, |ui| {
            let _ = ui.allocate_exact_size(visual_rail.size(), Sense::click_and_drag());
            let mut painter = ui.painter().clone();
            painter.set_opacity(opacity);
            paint_chapter_rail(
                &painter,
                visual_rail,
                visual_lane,
                &t,
                chapters,
                current,
                active_idx,
                hover_idx,
                state.dragging,
            );
        });
    output
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, FullOutput, Modifiers, MouseWheelUnit, PointerButton, RawInput};

    fn lane() -> Rect {
        Rect::from_min_max(pos2(100.0, 200.0), pos2(500.0, 204.0))
    }

    // ------------------------------------------------------------ geometry

    #[test]
    fn page_x_roundtrip_and_endpoints() {
        let lane = lane();
        assert_eq!(page_to_x(lane, 10, 0), 100.0);
        assert_eq!(page_to_x(lane, 10, 9), 500.0);
        for page in 0..10 {
            let x = page_to_x(lane, 10, page);
            assert_eq!(x_to_page(lane, 10, x), Some(page), "roundtrip page {page}");
        }
        // nearest-page rounding
        assert_eq!(x_to_page(lane, 10, 99.0), Some(0));
        assert_eq!(x_to_page(lane, 10, -9999.0), Some(0));
        assert_eq!(x_to_page(lane, 10, 9999.0), Some(9));
        assert_eq!(x_to_page(lane, 10, f32::NAN), None);
        assert_eq!(x_to_page(lane, 10, f32::INFINITY), None);
        // nearest page: just below/above the midpoint between page 1 and 2
        let step = 400.0 / 9.0;
        assert_eq!(x_to_page(lane, 10, 100.0 + step * 1.5 - 0.01), Some(1));
        assert_eq!(x_to_page(lane, 10, 100.0 + step * 1.5 + 0.01), Some(2));
    }

    #[test]
    fn page_x_edge_cases() {
        let lane = lane();
        // zero pages
        assert_eq!(x_to_page(lane, 0, 300.0), None);
        assert_eq!(page_to_x(lane, 0, 0), lane.center().x);
        assert_eq!(page_to_x(lane, 0, 99), lane.center().x);
        // one page
        assert_eq!(x_to_page(lane, 1, -50.0), Some(0));
        assert_eq!(x_to_page(lane, 1, 5000.0), Some(0));
        assert_eq!(page_to_x(lane, 1, 0), lane.center().x);
        assert_eq!(page_to_x(lane, 1, 42), lane.center().x);
        // out-of-range page index clamps to the last page
        assert_eq!(page_to_x(lane, 10, 1000), 500.0);
        // zero-width lane does not divide by zero
        let point = Rect::from_min_max(pos2(50.0, 10.0), pos2(50.0, 10.0));
        assert_eq!(page_to_x(point, 5, 3), 50.0);
        assert_eq!(x_to_page(point, 5, 50.0), Some(0));
        assert_eq!(x_to_page(point, 5, f32::NAN), None);
    }

    #[test]
    fn lane_fraction_and_fraction_to_index() {
        let lane = lane();
        assert_eq!(lane_fraction(lane, -100.0), 0.0);
        assert_eq!(lane_fraction(lane, 100.0), 0.0);
        assert_eq!(lane_fraction(lane, 300.0), 0.5);
        assert_eq!(lane_fraction(lane, 9000.0), 1.0);
        assert_eq!(lane_fraction(lane, f32::NAN), 0.0);
        assert_eq!(fraction_to_index(0.0, 0), None);
        assert_eq!(fraction_to_index(0.9, 1), Some(0));
        assert_eq!(fraction_to_index(0.0, 5), Some(0));
        assert_eq!(fraction_to_index(0.5, 5), Some(2));
        assert_eq!(fraction_to_index(0.76, 5), Some(3));
        assert_eq!(fraction_to_index(2.0, 5), Some(4));
        assert_eq!(fraction_to_index(-3.0, 5), Some(0));
        assert_eq!(fraction_to_index(f32::NAN, 5), Some(0));
    }

    #[test]
    fn tick_stride_is_nice_and_bounded() {
        assert_eq!(tick_stride(0, 500.0, 6.0), 1);
        assert_eq!(tick_stride(1, 500.0, 6.0), 1);
        assert_eq!(tick_stride(2, 500.0, 6.0), 1);
        assert_eq!(tick_stride(40, 500.0, 6.0), 1);
        assert_eq!(tick_stride(180, 500.0, 6.0), 5);
        assert_eq!(tick_stride(1000, 500.0, 6.0), 20);
        assert_eq!(tick_stride(5000, 500.0, 6.0), 100);
        // Number of drawn ticks never blows up for huge chapter lists.
        for count in [3usize, 17, 180, 1000, 5000, 50_000, 1_000_000] {
            let stride = tick_stride(count, 500.0, 5.0);
            let ticks = (count - 1).div_ceil(stride) + 1 + usize::from((count - 1) % stride != 0);
            assert!(ticks <= 110, "count {count} -> stride {stride} -> {ticks} ticks");
            assert!(stride >= 1);
            // stride is 1, 2, or 5 times a power of ten
            let mut s = stride;
            while s % 10 == 0 {
                s /= 10;
            }
            assert!(matches!(s, 1 | 2 | 5), "not a nice stride: {stride}");
        }
    }

    #[test]
    fn percent_formatting() {
        assert_eq!(format_percent(-1.0), "0%");
        assert_eq!(format_percent(0.0), "0%");
        assert_eq!(format_percent(0.5), "50%");
        assert_eq!(format_percent(0.666), "66%");
        assert_eq!(format_percent(0.995), "99%");
        assert_eq!(format_percent(0.9999), "99%");
        assert_eq!(format_percent(1.0), "100%");
        assert_eq!(format_percent(2.0), "100%");
        assert_eq!(format_percent(f32::NAN), "0%");
        assert_eq!(format_percent(f32::NEG_INFINITY), "0%");
        assert_eq!(format_percent(f32::INFINITY), "100%");
        // progress_fraction clamps and handles non-finite values
        assert_eq!(progress_fraction(None), None);
        assert_eq!(progress_fraction(Some(f32::NAN)), None);
        assert_eq!(progress_fraction(Some(-3.0)), Some(0.0));
        assert_eq!(progress_fraction(Some(0.25)), Some(0.25));
        assert_eq!(progress_fraction(Some(3.0)), Some(1.0));
    }

    #[test]
    fn chapter_progress_formatting() {
        assert_eq!(
            format_chapter_progress("Chapter 12", 33, 180),
            "Chapter 12 · 34 / 180"
        );
        assert_eq!(format_chapter_progress("Chapter 12", 0, 180), "Chapter 12 · 1 / 180");
        // out-of-range indices clamp
        assert_eq!(format_chapter_progress("Chapter 12", 999, 180), "Chapter 12 · 180 / 180");
        assert_eq!(format_chapter_progress("Chapter 12", 3, 1), "Chapter 12 · 1 / 1");
        // unknown length -> label only
        assert_eq!(format_chapter_progress("Chapter 12", 33, 0), "Chapter 12");
        assert_eq!(format_chapter_progress("  ", 33, 0), "Chapter");
        assert_eq!(format_chapter_progress("", 33, 180), "34 / 180");
        // control characters collapse into single spaces
        assert_eq!(format_chapter_progress(" Vol. 3\n Chapter 12 ", 1, 20), "Vol. 3 Chapter 12 · 2 / 20");
    }

    #[test]
    fn scrubber_popup_geometry() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let trigger = Rect::from_min_size(pos2(600.0, 740.0), vec2(80.0, 30.0));
        let popup = scrubber_popup_rect(trigger, screen);
        assert_eq!(popup.width(), 420.0, "narrow anchors widen to the 420 px minimum");
        assert_eq!(popup.bottom(), trigger.top() - SCRUBBER_GAP);
        assert!((popup.center().x - trigger.center().x).abs() <= 1.0);
        assert!(screen.contains_rect(popup));
        // The reader passes a synthetic bottom-centre anchor ~560 px wide: the
        // popup matches that width, stays centred over it and sits just above.
        let synthetic = Rect::from_min_size(pos2(360.0, 744.0), vec2(560.0, 40.0));
        let centred = scrubber_popup_rect(synthetic, screen);
        assert_eq!(centred.width(), 560.0);
        assert!((centred.center().x - synthetic.center().x).abs() <= 0.01);
        assert_eq!(centred.bottom(), synthetic.top() - SCRUBBER_GAP);
        assert!(screen.contains_rect(centred));
        // Anchors narrower than 420 clamp up; wider than 620 clamp down.
        let narrow_anchor = Rect::from_min_size(pos2(310.0, 744.0), vec2(300.0, 40.0));
        assert_eq!(scrubber_popup_rect(narrow_anchor, screen).width(), 420.0);
        // A popup on a screen narrower than 420 still fits inside the screen.
        let narrow_screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 800.0));
        let fitted = scrubber_popup_rect(synthetic, narrow_screen);
        assert!(fitted.width() <= 400.0 - 16.0);
        assert!(fitted.left() >= 8.0 && fitted.right() <= 400.0 - 8.0);
        assert!(narrow_screen.contains_rect(fitted));
        // hugging the left edge stays on screen and above the trigger
        let trigger_left = Rect::from_min_size(pos2(2.0, 740.0), vec2(60.0, 30.0));
        let popup_left = scrubber_popup_rect(trigger_left, screen);
        assert!(popup_left.left() >= screen.left() + 8.0);
        assert!(screen.contains_rect(popup_left));
        // a wide trigger widens the popup up to the cap, still on screen
        let wide = Rect::from_min_size(pos2(300.0, 740.0), vec2(500.0, 30.0));
        assert_eq!(scrubber_popup_rect(wide, screen).width(), 500.0);
        let huge = Rect::from_min_size(pos2(0.0, 740.0), vec2(1280.0, 30.0));
        assert_eq!(scrubber_popup_rect(huge, screen).width(), 620.0);
        // hugging the right edge stays on screen
        let trigger_right = Rect::from_min_size(pos2(1200.0, 740.0), vec2(70.0, 30.0));
        let popup_right = scrubber_popup_rect(trigger_right, screen);
        assert!(popup_right.right() <= screen.right() - 8.0);
        // no room above -> placed below the trigger
        let top_trigger = Rect::from_min_size(pos2(600.0, 10.0), vec2(80.0, 24.0));
        let below = scrubber_popup_rect(top_trigger, screen);
        assert_eq!(below.top(), top_trigger.bottom() + SCRUBBER_GAP);
        // narrow window shrinks the popup to the available width
        let tiny = Rect::from_min_size(Pos2::ZERO, vec2(260.0, 300.0));
        let n_popup = scrubber_popup_rect(trigger_left, tiny);
        assert!(n_popup.width() <= 260.0 - 16.0);
        assert!(n_popup.left() >= 8.0);
    }

    #[test]
    fn rail_rect_geometry() {
        let area = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0));
        let rail = chapter_rail_rect(area, 700.0, 20).expect("rail fits");
        assert_eq!(rail.height(), RAIL_H);
        assert_eq!(rail.bottom(), 700.0 - RAIL_GAP);
        assert_eq!(rail.width(), 620.0);
        assert!((rail.center().x - area.center().x).abs() < 0.01);
        // narrow reader shrinks the rail but keeps it inside
        let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 700.0));
        let n_rail = chapter_rail_rect(narrow, 700.0, 3).unwrap();
        assert_eq!(n_rail.width(), 352.0);
        assert!(n_rail.left() >= 24.0 && n_rail.right() <= 376.0);
        assert!(chapter_rail_rect(narrow, 700.0, 0).is_none());
        let tiny = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 700.0));
        assert!(chapter_rail_rect(tiny, 700.0, 3).is_none());
        let short = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 100.0));
        assert!(chapter_rail_rect(short, 100.0, 3).is_none());
        // lane is symmetric inside the rail
        let lane = rail_lane(rail);
        assert_eq!(rail.left() + 30.0, lane.left());
        assert_eq!(rail.right() - 30.0, lane.right());
    }

    // ------------------------------------------------------------ harness

    struct Harness {
        ctx: egui::Context,
        screen: Rect,
        time: f64,
    }

    impl Harness {
        fn new() -> Self {
            let ctx = egui::Context::default();
            Self {
                ctx,
                screen: Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)),
                time: 1.0,
            }
        }

        fn frame(&mut self, dt: f64, events: Vec<Event>, mut f: impl FnMut(&egui::Context)) -> FullOutput {
            self.time += dt;
            let input = RawInput {
                screen_rect: Some(self.screen),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            self.ctx.run(input, |ctx| f(ctx))
        }

        /// Run one frame and return whatever the widget closure returned.
        fn state_frame<R>(
            &mut self,
            dt: f64,
            events: Vec<Event>,
            mut f: impl FnMut(&egui::Context) -> R,
        ) -> R {
            self.time += dt;
            let input = RawInput {
                screen_rect: Some(self.screen),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let mut result: Option<R> = None;
            let _ = self.ctx.run(input, |ctx| {
                result = Some(f(ctx));
            });
            result.expect("widget closure must run once per frame")
        }
    }

    fn move_to(p: Pos2) -> Event {
        Event::PointerMoved(p)
    }

    fn press_at(p: Pos2) -> Event {
        Event::PointerButton {
            pos: p,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        }
    }

    fn release_at(p: Pos2) -> Event {
        Event::PointerButton {
            pos: p,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }
    }

    fn wheel(dy: f32) -> Event {
        Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0.0, dy),
            modifiers: Modifiers::NONE,
        }
    }

    fn collect_texts(shape: &Shape, out: &mut Vec<String>) {
        match shape {
            Shape::Text(t) => out.push(t.galley.text().to_owned()),
            Shape::Vec(v) => {
                for s in v {
                    collect_texts(s, out);
                }
            }
            _ => {}
        }
    }

    fn all_texts(output: &FullOutput) -> Vec<String> {
        let mut out = Vec::new();
        for clipped in &output.shapes {
            collect_texts(&clipped.shape, &mut out);
        }
        out
    }

    // ------------------------------------------------------------ drawing

    #[test]
    fn loading_overlay_draws_real_progress_only_when_determinate() {
        let mut h = Harness::new();
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));

        let mut indet_output = None;
        for _ in 0..3 {
            let out = h.frame(0.016, vec![], |ctx| {
                let p = ctx.layer_painter(egui::LayerId::new(Order::Background, Id::new("test-loading")));
                paint_loading(&p, area, h_time(ctx), None, "Loading pages…", "Fetching from source");
            });
            indet_output = Some(out);
        }
        let indet = indet_output.unwrap();
        let indet_texts = all_texts(&indet);
        assert!(indet_texts.iter().any(|t| t.contains("Loading pages")));
        assert!(indet_texts.iter().any(|t| t.contains("Fetching from source")));
        assert!(
            !indet_texts.iter().any(|t| t.contains('%')),
            "indeterminate loading must not show a percentage: {indet_texts:?}"
        );

        // Same label with real progress: percentage appears and shapes grow (bar + fill + text).
        let mut det_output = None;
        for _ in 0..3 {
            let out = h.frame(0.016, vec![], |ctx| {
                let p = ctx.layer_painter(egui::LayerId::new(Order::Background, Id::new("test-loading")));
                paint_loading(&p, area, h_time(ctx), Some(0.37), "Loading pages…", "Fetching from source");
            });
            det_output = Some(out);
        }
        let det = det_output.unwrap();
        let det_texts = all_texts(&det);
        assert!(
            det_texts.iter().any(|t| t == "37%"),
            "determinate loading should show the live percentage: {det_texts:?}"
        );
        assert!(
            det.shapes.len() > indet.shapes.len() + 2,
            "determinate overlay should add the progress bar (indet {} shapes, det {} shapes)",
            indet.shapes.len(),
            det.shapes.len()
        );

        // Progress is applied immediately, never eased: a changed value shows up on the very next frame.
        let out = h.frame(0.016, vec![], |ctx| {
            let p = ctx.layer_painter(egui::LayerId::new(Order::Background, Id::new("test-loading")));
            paint_loading(&p, area, h_time(ctx), Some(0.91), "Almost there", "");
        });
        let texts = all_texts(&out);
        assert!(texts.iter().any(|t| t == "91%"), "{texts:?}");
    }

    fn h_time(ctx: &egui::Context) -> f64 {
        ctx.input(|i| i.time)
    }

    #[test]
    fn spinner_and_compact_loading_smoke() {
        let mut h = Harness::new();
        let small = Rect::from_min_size(pos2(10.0, 10.0), vec2(150.0, 100.0));
        let mut last = None;
        for i in 0..4 {
            let out = h.frame(0.016, vec![], |ctx| {
                let p = ctx.layer_painter(egui::LayerId::new(Order::Background, Id::new("test-spin")));
                paint_spinner(&p, pos2(60.0, 60.0), 10.0, i as f64 * 0.1, None, Color32::from_rgb(255, 92, 69));
                paint_spinner(&p, pos2(160.0, 60.0), 22.0, i as f64 * 0.1, Some(0.4), Color32::from_rgb(255, 92, 69));
                // compact fallback path
                paint_loading(&p, small, i as f64 * 0.1, Some(0.5), "Pages", "");
            });
            last = Some(out);
        }
        let out = last.unwrap();
        assert!(out.shapes.len() > 8);
        let texts = all_texts(&out);
        assert!(texts.iter().any(|t| t == "40%"), "big determinate spinner shows centre %: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("Pages") && t.contains("50%")), "compact caption includes live %: {texts:?}");
        // Tiny/empty rects are ignored rather than panicking.
        h.frame(0.016, vec![], |ctx| {
            let p = ctx.layer_painter(egui::LayerId::new(Order::Background, Id::new("test-spin")));
            paint_loading(&p, Rect::NOTHING, 0.0, Some(0.5), "x", "y");
            paint_loading(&p, Rect::from_min_size(Pos2::ZERO, vec2(4.0, 4.0)), 0.0, None, "", "");
            paint_spinner(&p, pos2(5.0, 5.0), 0.2, 0.0, None, Color32::WHITE);
        });
    }

    #[test]
    fn spinner_animation_is_time_dependent() {
        // The indeterminate arc must actually move between frames: compare the
        // emitted shapes for two different timestamps in fresh contexts.
        let collect = |time: f64| {
            let ctx = egui::Context::default();
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 300.0))),
                time: Some(time),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| {
                let mut p = ctx.layer_painter(egui::LayerId::new(Order::Background, Id::new("spinner-anim")));
                p.set_opacity(1.0);
                paint_spinner(&p, pos2(150.0, 150.0), 24.0, time, None, Color32::from_rgb(255, 92, 69));
            });
            format!("{:?}", out.shapes)
        };
        let a = collect(10.0);
        let b = collect(10.15);
        assert_ne!(a, b, "indeterminate spinner should rotate over time");
        assert!(!a.contains('%'), "indeterminate spinner must not draw a percentage");
        // Determinate arc does not depend on time once progress is fixed.
        let collect_det = |time: f64| {
            let ctx = egui::Context::default();
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 300.0))),
                time: Some(time),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| {
                let p = ctx.layer_painter(egui::LayerId::new(Order::Background, Id::new("spinner-anim")));
                paint_spinner(&p, pos2(150.0, 150.0), 10.0, time, Some(0.35), Color32::from_rgb(255, 92, 69));
            });
            format!("{:?}", out.shapes)
        };
        let d1 = collect_det(1.0);
        let d2 = collect_det(5.0);
        assert_eq!(d1, d2, "determinate spinner is driven by progress, not time");
    }

    // ------------------------------------------------------------ page scrubber

    const SCRUB_ID: &str = "scrubber-test";
    /// A pointer position well away from the popup on the 1280×800 test screen.
    const AWAY: Pos2 = pos2(140.0, 180.0);

    fn delay_of(out: &FullOutput) -> std::time::Duration {
        out.viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.repaint_delay)
            .unwrap_or(std::time::Duration::MAX)
    }

    /// Test rig around `PageScrubberState`: a synthetic bottom-centre anchor
    /// (~560 px wide, like the one the viewer passes) on a 1280×800 screen.
    struct Scrub {
        state: PageScrubberState,
        id: Id,
        trigger: Rect,
        count: usize,
        current: usize,
    }

    impl Scrub {
        fn new(count: usize, current: usize) -> Self {
            Self {
                state: PageScrubberState::default(),
                id: Id::new(SCRUB_ID),
                trigger: Rect::from_min_size(pos2(360.0, 744.0), vec2(560.0, 40.0)),
                count,
                current,
            }
        }

        fn popup(&self, h: &Harness) -> Rect {
            scrubber_popup_rect(self.trigger, h.screen)
        }

        fn lane(&self, h: &Harness) -> Rect {
            scrubber_lane(self.popup(h))
        }

        /// Run one frame, returning both the overlay output and the full egui output.
        fn step(
            &mut self,
            h: &mut Harness,
            dt: f64,
            events: Vec<Event>,
        ) -> (PageScrubberOutput, FullOutput) {
            h.time += dt;
            let input = RawInput {
                screen_rect: Some(h.screen),
                time: Some(h.time),
                events,
                ..Default::default()
            };
            let mut out = PageScrubberOutput::default();
            let full = h.ctx.run(input, |ctx| {
                out = page_scrubber_overlay(
                    ctx,
                    self.id,
                    &mut self.state,
                    self.trigger,
                    self.count,
                    self.current,
                );
            });
            (out, full)
        }

        fn out(&mut self, h: &mut Harness, dt: f64, events: Vec<Event>) -> PageScrubberOutput {
            self.step(h, dt, events).0
        }

        /// Explicitly open at the next frame's timestamp: this is the caller's
        /// `PageScrubberState::show(now)` on a middle-click of the manga page.
        fn show(&mut self, h: &mut Harness) -> PageScrubberOutput {
            let now = h.time + 0.016;
            self.state.show(now);
            self.out(h, 0.016, vec![])
        }

        /// Open explicitly and let the fade-in finish (pointer never moves).
        fn show_and_settle(&mut self, h: &mut Harness) {
            let out = self.show(h);
            assert!(out.open && self.state.is_open());
            for _ in 0..10 {
                self.out(h, 0.016, vec![]);
            }
            assert!(self.state.is_open());
            assert!(
                self.state.opacity >= 0.999,
                "fade-in should be complete, opacity is {}",
                self.state.opacity
            );
        }
    }

    #[test]
    fn scrubber_never_auto_opens_from_hover_or_press() {
        let mut h = Harness::new();
        let mut s = Scrub::new(180, 20);
        let popup = s.popup(&h);
        let lane = s.lane(&h);
        let trigger_centre = s.trigger.center();
        let bar_spot = pos2(index_to_x(lane, 180, 90), lane.center().y);

        // Hovering the synthetic anchor (the old trigger) never opens the popup.
        for _ in 0..20 {
            let out = s.out(&mut h, 0.016, vec![move_to(trigger_centre)]);
            assert_eq!(out, PageScrubberOutput::default());
            assert!(!out.open && !s.state.open && !s.state.is_open());
        }
        // Hovering exactly where the popup would appear never opens it either.
        for _ in 0..20 {
            let out = s.out(&mut h, 0.016, vec![move_to(bar_spot)]);
            assert_eq!(out, PageScrubberOutput::default());
            assert!(!s.state.is_open());
            assert_eq!(s.state.opacity, 0.0);
        }
        // Pressing / dragging on the anchor or the invisible bar does nothing.
        for p in [trigger_centre, bar_spot, popup.center()] {
            let moved = pos2(p.x + 40.0, lane.center().y);
            for ev in [move_to(p), press_at(p), move_to(moved), release_at(moved)] {
                let out = s.out(&mut h, 0.016, vec![ev]);
                assert_eq!(out, PageScrubberOutput::default());
                assert!(!s.state.open && !s.state.dragging && !s.state.is_open());
            }
        }
        // Nothing was painted and the overlay requests no repaints while hidden.
        // (egui itself asks for one follow-up frame after input events, so let
        // that settle first, then check that the overlay stays completely quiet.)
        let _ = s.step(&mut h, 0.016, vec![]);
        let (out, full) = s.step(&mut h, 0.016, vec![]);
        assert_eq!(out, PageScrubberOutput::default());
        assert!(full.shapes.is_empty(), "a hidden scrubber must paint nothing");
        assert_eq!(
            delay_of(&full),
            std::time::Duration::MAX,
            "a hidden scrubber must not request repaints"
        );

        // Explicit show is the only way in.
        // Park the pointer away from where the popup will appear, then open
        // explicitly — the only way in.
        let _ = s.step(&mut h, 0.016, vec![move_to(AWAY)]);
        let _ = s.step(&mut h, 0.016, vec![]);
        let out = s.show(&mut h);
        assert!(out.open && s.state.open && s.state.is_open());
        assert!(!out.dragging && out.hover_page.is_none() && out.target_page.is_none());
        assert_eq!(s.state.opacity, 0.0, "fade-in starts from transparent");
        // Fade-in animates over several frames and (once egui's own first-paint
        // repaints have settled) schedules timed follow-up frames until done.
        let mut saw_partial = false;
        let mut saw_timed_repaint = false;
        for _ in 0..10 {
            let (out, full) = s.step(&mut h, 0.016, vec![]);
            assert!(out.open);
            if s.state.opacity < 1.0 {
                saw_partial = true;
                let delay = delay_of(&full);
                if delay > std::time::Duration::ZERO && delay <= SCRUBBER_ANIM_REPAINT {
                    saw_timed_repaint = true;
                }
            }
        }
        assert!(saw_partial, "explicit show must fade in over several frames");
        assert!(saw_timed_repaint, "fade-in must schedule timed follow-up repaints");
        assert!(
            s.state.opacity >= 0.999,
            "fade-in completes at full opacity, got {}",
            s.state.opacity
        );
        // The anchor is only for placement: pressing it does not start a drag.
        let out = s.out(&mut h, 0.016, vec![move_to(trigger_centre), press_at(trigger_centre)]);
        assert!(out.open && !out.dragging && out.target_page.is_none());
        let out = s.out(&mut h, 0.016, vec![release_at(trigger_centre)]);
        assert!(out.open && !out.dragging && out.target_page.is_none());
    }

    #[test]
    fn scrubber_press_outside_track_does_nothing() {
        let mut h = Harness::new();
        let mut s = Scrub::new(180, 20);
        s.show_and_settle(&mut h);
        let popup = s.popup(&h);
        let lane = s.lane(&h);
        let current_x = index_to_x(lane, 180, 20);
        // Every one of these lies inside the popup but off the bar/thumb:
        // title bubble, top corners, page labels, side padding at track height.
        let off_bar = [
            pos2(popup.center().x, popup.top() + 20.0),     // title bubble
            pos2(popup.left() + 14.0, popup.top() + 16.0),  // top-left background
            pos2(popup.right() - 14.0, popup.top() + 16.0), // top-right background
            pos2(lane.left() + 2.0, popup.bottom() - 10.0), // "1" label
            pos2(lane.right() - 2.0, popup.bottom() - 10.0), // last-page label
            pos2(lane.left() + 40.0, popup.bottom() - 7.0), // tick-mark row under the track
            pos2(popup.left() + 8.0, lane.center().y),      // left padding at track height
            pos2(popup.right() - 8.0, lane.center().y),     // right padding at track height
        ];
        for p in off_bar {
            assert!(popup.contains(p), "test point {p:?} must be inside the popup");
            assert!(
                !scrubber_pointer_on_bar(lane, current_x, p),
                "test point {p:?} must be off the bar"
            );
            let out = s.out(&mut h, 0.016, vec![move_to(p)]);
            assert_eq!(out.hover_page, None, "no hover preview off the bar at {p:?}");
            assert_eq!(out.target_page, None);
            let out = s.out(&mut h, 0.016, vec![press_at(p)]);
            assert!(out.open, "popup stays open at {p:?}");
            assert!(
                !out.dragging && !s.state.dragging,
                "press at {p:?} must not start a drag"
            );
            assert_eq!(out.target_page, None, "press at {p:?} must not jump");
            assert_eq!(out.hover_page, None);
            // Even with the button still held after that background press, moving
            // onto the bar must not start scrubbing.
            let moved = pos2(index_to_x(lane, 180, 150), lane.center().y);
            let out = s.out(&mut h, 0.016, vec![move_to(moved)]);
            assert!(
                !out.dragging && out.target_page.is_none(),
                "a press that began at {p:?} must never drag the scrubber"
            );
            let out = s.out(&mut h, 0.016, vec![release_at(moved)]);
            assert!(!out.dragging && out.target_page.is_none());
            assert!(out.open);
        }
        // Vertically outside the bar (or horizontally past its ends) without a
        // drag in progress: no preview, and pressing there never starts a drag.
        let x150 = index_to_x(lane, 180, 150);
        for p in [
            pos2(x150, lane.bottom() + SCRUBBER_HIT_MARGIN_Y + 4.0),
            pos2(x150, lane.top() - SCRUBBER_HIT_MARGIN_Y - 4.0),
            pos2(x150, popup.bottom() + 20.0),
            pos2(lane.left() - 40.0, lane.center().y),
            pos2(lane.right() + 40.0, lane.center().y),
        ] {
            assert!(
                !scrubber_pointer_on_bar(lane, current_x, p),
                "test point {p:?} must be off the bar"
            );
            let out = s.out(&mut h, 0.016, vec![move_to(p)]);
            assert_eq!(out.hover_page, None, "no hover preview off the bar at {p:?}");
            assert_eq!(out.target_page, None);
            assert!(out.open && !out.dragging);
            let out = s.out(&mut h, 0.016, vec![press_at(p)]);
            assert!(!out.dragging && !s.state.dragging, "press at {p:?} must not start a drag");
            assert_eq!(out.target_page, None);
            assert_eq!(out.hover_page, None);
            let out = s.out(&mut h, 0.016, vec![release_at(p)]);
            assert!(!out.dragging && out.target_page.is_none() && out.hover_page.is_none());
            assert!(out.open);
        }
        // The same pointer positions on the bar do preview and jump as expected.
        let on_bar = pos2(index_to_x(lane, 180, 150), lane.center().y);
        let out = s.out(&mut h, 0.016, vec![move_to(on_bar)]);
        assert_eq!(out.hover_page, Some(150));
        assert_eq!(out.target_page, None, "hovering the bar only previews");
        let out = s.out(&mut h, 0.016, vec![press_at(on_bar)]);
        assert!(out.dragging && s.state.dragging);
        assert_eq!(out.target_page, Some(150));
        assert_eq!(out.hover_page, Some(150));
        let out = s.out(&mut h, 0.016, vec![release_at(on_bar)]);
        assert!(!out.dragging && !s.state.dragging);
        assert_eq!(out.target_page, Some(150), "release commits the page under the pointer");
        assert!(out.open && out.hover_page == Some(150), "released over the bar -> hover preview stays");
    }

    #[test]
    fn scrubber_track_click_maps_accurately_for_1_2_10_and_500_pages() {
        let mut h = Harness::new();
        for count in [1usize, 2, 10, 500] {
            let mut s = Scrub::new(count, 0);
            s.show_and_settle(&mut h);
            let lane = s.lane(&h);
            let y = lane.center().y;

            // Page→x→page: every page's painted thumb centre maps back to
            // exactly that page, including both endpoints and count == 500.
            for page in 0..count {
                let x = index_to_x(lane, count, page);
                assert_eq!(
                    x_to_page(lane, count, x),
                    Some(page),
                    "count {count}: painted page {page} at x {x} must map back to {page}"
                );
                assert!(
                    x >= lane.left() - 0.001 && x <= lane.right() + 0.001,
                    "count {count}: page {page} at {x} outside lane {lane:?}"
                );
            }
            if count == 1 {
                assert_eq!(
                    index_to_x(lane, 1, 0),
                    lane.center().x,
                    "the single page sits at the centre of the track"
                );
            } else {
                assert_eq!(index_to_x(lane, count, 0), lane.left(), "first page centres on the left end");
                assert_eq!(
                    index_to_x(lane, count, count - 1),
                    lane.right(),
                    "last page centres on the right end"
                );
            }

            // Real presses through the overlay. Small counts click every page
            // and every midpoint boundary; for 500 pages the pure round-trip
            // above already covered all 500 positions, and here we click both
            // ends, the middle, spread-out samples and rounding boundaries.
            let mut clicks: Vec<(f32, usize)> = Vec::new();
            if count == 500 {
                for page in [0usize, 1, 2, 3, 7, 19, 63, 124, 125, 249, 250, 251, 333, 497, 498, 499] {
                    clicks.push((index_to_x(lane, count, page), page));
                }
                for page in [0usize, 1, 2, 124, 249, 250, 497, 498] {
                    let mid = (index_to_x(lane, count, page) + index_to_x(lane, count, page + 1)) * 0.5;
                    clicks.push((mid - 0.002, page));
                    clicks.push((mid + 0.002, page + 1));
                }
            } else {
                for page in 0..count {
                    clicks.push((index_to_x(lane, count, page), page));
                }
                for page in 0..count.saturating_sub(1) {
                    let mid = (index_to_x(lane, count, page) + index_to_x(lane, count, page + 1)) * 0.5;
                    clicks.push((mid - 0.002, page));
                    clicks.push((mid + 0.002, page + 1));
                }
            }
            for (x, want) in clicks {
                let p = pos2(x, y);
                let before = s.current;
                let out = s.out(&mut h, 0.016, vec![move_to(p)]);
                assert_eq!(out.hover_page, Some(want), "hover at x {x} (count {count})");
                assert_eq!(out.target_page, None, "hover must never jump");
                let out = s.out(&mut h, 0.016, vec![press_at(p)]);
                assert!(out.dragging, "press at x {x} (count {count}) must start a drag");
                assert_eq!(
                    out.target_page,
                    Some(want),
                    "press at x {x} must jump straight to page {want} (count {count})"
                );
                assert_eq!(out.hover_page, Some(want));
                // The viewer applies the live target immediately; the next frame
                // paints the thumb at the chosen page and release commits it.
                s.current = want;
                let out = s.out(&mut h, 0.016, vec![release_at(p)]);
                assert!(!out.dragging);
                assert_eq!(out.target_page, Some(want), "release commits page {want} (count {count})");
                assert_eq!(out.hover_page, Some(want), "pointer is still over the bar");
                assert!(out.open, "release keeps the popup open; the idle timer restarts");
                s.current = before;
            }
        }
    }

    #[test]
    fn scrubber_zero_pages_closes_and_single_page_scrubs() {
        let mut h = Harness::new();
        // Zero pages: even an explicit show cannot display a scrubber.
        let mut s = Scrub::new(0, 0);
        let anchor = s.trigger.center();
        s.state.show(h.time + 0.016);
        let out = s.out(&mut h, 0.016, vec![move_to(anchor), press_at(anchor)]);
        assert_eq!(out, PageScrubberOutput::default());
        assert!(!s.state.is_open() && s.state.opacity == 0.0);

        // One page: the track and thumb sit in the centre, any bar x maps to 0.
        let mut s = Scrub::new(1, 0);
        s.show_and_settle(&mut h);
        let popup = s.popup(&h);
        let lane = s.lane(&h);
        assert_eq!(lane.center().x, popup.center().x);
        let (_, full) = s.step(&mut h, 0.016, vec![]);
        let texts = all_texts(&full);
        assert!(texts.iter().any(|t| t == "1 / 1"), "single-page bubble missing: {texts:?}");
        for x in [lane.left(), lane.left() + 1.0, lane.center().x, lane.right() - 1.0, lane.right()] {
            let y = lane.center().y;
            let out = s.out(&mut h, 0.016, vec![move_to(pos2(x, y))]);
            assert_eq!(out.hover_page, Some(0), "single page hover at x {x}");
            let out = s.out(&mut h, 0.016, vec![press_at(pos2(x, y))]);
            assert!(out.dragging);
            assert_eq!(out.target_page, Some(0), "single page press at x {x}");
            // Moving off the bar (vertically and past an end) while still
            // holding keeps tracking the dragged page 0.
            let off = pos2(x + 30.0, y + 40.0);
            let out = s.out(&mut h, 0.016, vec![move_to(off)]);
            assert!(out.dragging);
            assert_eq!(out.target_page, Some(0), "off-bar move keeps dragging the single page 0");
            assert_eq!(out.hover_page, Some(0), "thumb and bubble keep the dragged page");
            let out = s.out(&mut h, 0.016, vec![release_at(off)]);
            assert!(!out.dragging);
            assert_eq!(out.target_page, Some(0), "release off-bar commits the final dragged page 0");
            assert_eq!(out.hover_page, None, "off-bar release leaves no hover preview");
            assert!(out.open);
        }
    }

    #[test]
    fn scrubber_drag_tracks_pointer_off_bar_and_commits_final_page() {
        let mut h = Harness::new();
        let mut s = Scrub::new(500, 0);
        s.show_and_settle(&mut h);
        let popup = s.popup(&h);
        let lane = s.lane(&h);
        let x_of = |page: usize| index_to_x(lane, 500, page);
        let y = lane.center().y;

        // Press on page 120: immediate jump + live drag.
        let p120 = pos2(x_of(120), y);
        let out = s.out(&mut h, 0.016, vec![move_to(p120)]);
        assert_eq!(out.hover_page, Some(120));
        let out = s.out(&mut h, 0.016, vec![press_at(p120)]);
        assert!(out.dragging && out.open);
        assert_eq!(out.target_page, Some(120));

        // On the bar: thumb follows to page 300, even slightly above the 4 px lane
        // but inside the forgiving vertical margin.
        let p300 = pos2(x_of(300), y - SCRUBBER_HIT_MARGIN_Y - 0.5);
        assert!(p300.y < lane.top(), "this point is above the painted lane");
        let out = s.out(&mut h, 0.016, vec![move_to(p300)]);
        assert!(out.dragging);
        assert_eq!(out.target_page, Some(300), "margin above the lane still counts");
        assert_eq!(out.hover_page, Some(300));

        // Slightly below the lane, still inside the forgiving margin: counts too.
        let p310 = pos2(x_of(310), y + SCRUBBER_HIT_MARGIN_Y + 1.0);
        assert!(p310.y > lane.bottom(), "this point is below the painted lane");
        let out = s.out(&mut h, 0.016, vec![move_to(p310)]);
        assert_eq!(out.target_page, Some(310), "margin below the lane still counts");

        // Leave the bar vertically while still holding (down, still inside the
        // popup): the captured drag keeps scrubbing and the painted thumb/bubble
        // reflect the dragged page even though the pointer is off the bar.
        let p450_off = pos2(x_of(450), y + SCRUBBER_HIT_MARGIN_Y + 6.0);
        assert!(popup.contains(p450_off));
        assert!(!scrubber_pointer_on_bar(lane, x_of(0), p450_off));
        let (out, full) = s.step(&mut h, 0.016, vec![move_to(p450_off)]);
        assert!(out.dragging, "button is still held");
        assert_eq!(out.target_page, Some(450), "off-bar vertical move keeps dragging to page 450");
        assert_eq!(out.hover_page, Some(450), "hover_page mirrors the dragged page off-bar");
        assert_eq!(s.state.hover_page, Some(450));
        let texts = all_texts(&full);
        assert!(
            texts.iter().any(|t| t == "451 / 500"),
            "bubble must show dragged page 450 while off-bar: {texts:?}"
        );
        // Still off-bar vertically: moving horizontally to other pages (even far
        // past either end) keeps tracking, clamped to the first/last page.
        for (x, want) in [
            (x_of(5), 5usize),
            (x_of(499), 499),
            (lane.right() + 400.0, 499),
            (lane.left() - 400.0, 0),
        ] {
            let off = pos2(x, y - SCRUBBER_HIT_MARGIN_Y - 8.0);
            assert!(!scrubber_pointer_on_bar(lane, x_of(0), off));
            let (out, full) = s.step(&mut h, 0.016, vec![move_to(off)]);
            assert!(out.dragging);
            assert_eq!(
                out.target_page,
                Some(want),
                "vertically off-bar drag at x {x} must target page {want}"
            );
            assert_eq!(out.hover_page, Some(want), "thumb/bubble follow dragged page {want}");
            let texts = all_texts(&full);
            let bubble = format!("{} / 500", want + 1);
            assert!(
                texts.iter().any(|t| t == &bubble),
                "bubble must show dragged page {want} off-bar: {texts:?}"
            );
        }

        // Re-entering the bar keeps live updates at the page under the pointer.
        let p80 = pos2(x_of(80), y + SCRUBBER_HIT_MARGIN_Y - 0.5);
        let out = s.out(&mut h, 0.016, vec![move_to(p80)]);
        assert_eq!(out.target_page, Some(80), "re-entering the bar keeps scrubbing");
        assert_eq!(out.hover_page, Some(80));

        // Horizontal clamping works on the bar as well as off it.
        let p_left = pos2(lane.left() - 350.0, y + 4.0);
        let out = s.out(&mut h, 0.016, vec![move_to(p_left)]);
        assert!(out.dragging);
        assert_eq!(out.target_page, Some(0), "past the left end while on the bar clamps to page 0");
        assert_eq!(out.hover_page, Some(0));
        let p_right = pos2(lane.right() + 350.0, y - SCRUBBER_HIT_MARGIN_Y + 1.0);
        let out = s.out(&mut h, 0.016, vec![move_to(p_right)]);
        assert_eq!(out.target_page, Some(499), "past the right end while on the bar clamps to the last page");
        assert_eq!(out.hover_page, Some(499));

        // Move back to a valid on-bar page, then leave vertically, keep
        // scrubbing to page 444, and release there: 444 is committed.
        let p77 = pos2(x_of(77), y - 6.0);
        let out = s.out(&mut h, 0.016, vec![move_to(p77)]);
        assert_eq!(out.target_page, Some(77));
        let p444_off = pos2(x_of(444), y + 30.0);
        assert!(popup.contains(p444_off));
        let out = s.out(&mut h, 0.016, vec![move_to(p444_off)]);
        assert!(out.dragging);
        assert_eq!(out.target_page, Some(444), "page 444 is tracked while off-bar vertically");
        assert_eq!(out.hover_page, Some(444));
        let out = s.out(&mut h, 0.016, vec![release_at(p444_off)]);
        assert!(!out.dragging && !s.state.dragging);
        assert_eq!(out.target_page, Some(444), "release off-bar commits the final dragged page 444");
        assert_eq!(out.hover_page, None, "pointer is not on the bar after release");
        assert!(out.open, "popup stays open after release; the idle fade takes over");
        assert!(s.state.opacity > 0.0);
        // Next idle frame: nothing committed, nothing hovered.
        let out = s.out(&mut h, 0.016, vec![]);
        assert_eq!(out, PageScrubberOutput { open: true, ..Default::default() });

        // A second drag: start on the bar at page 200, then move down past the
        // popup and beyond the right end of the track and release at the
        // bottom-right of the window. The dragged page clamps to 499 and that
        // final page is committed; afterwards nothing is previewed off-bar.
        let p200 = pos2(x_of(200), y);
        let out = s.out(&mut h, 0.016, vec![move_to(p200), press_at(p200)]);
        assert!(out.dragging && out.open);
        assert_eq!(out.target_page, Some(200));
        let corner = pos2(lane.right() + 180.0, 795.0);
        assert!(h.screen.contains(corner));
        assert!(!popup.expand2(vec2(0.0, 2.0)).contains(corner));
        let (out, full) = s.step(&mut h, 0.016, vec![move_to(corner)]);
        assert!(out.dragging, "drag continues outside the popup while held");
        assert_eq!(out.target_page, Some(499), "off-bar drag past the right end clamps to last page");
        assert_eq!(out.hover_page, Some(499));
        let texts = all_texts(&full);
        assert!(
            texts.iter().any(|t| t == "500 / 500"),
            "bubble must show clamped last page: {texts:?}"
        );
        let out = s.out(&mut h, 0.016, vec![release_at(corner)]);
        assert!(!out.dragging && !s.state.dragging);
        assert_eq!(out.target_page, Some(499), "release outside the popup commits clamped final page 499");
        assert_eq!(out.hover_page, None, "outside the bar after release there is no preview");
        assert!(out.open);
        // Hovering the same off-bar corner without holding never previews.
        let out = s.out(&mut h, 0.016, vec![move_to(corner)]);
        assert!(out.open && !out.dragging);
        assert_eq!(out.hover_page, None);
        assert_eq!(out.target_page, None);
    }

    #[test]
    fn scrubber_fades_and_closes_after_two_idle_seconds_then_stays_hidden() {
        assert_eq!(SCRUBBER_IDLE_HIDE, 2.0);
        assert!(
            (0.3..=0.4).contains(&SCRUBBER_FADE_OUT),
            "fade-out should last about 0.3-0.4 s, is {SCRUBBER_FADE_OUT}"
        );
        let mut h = Harness::new();
        let mut s = Scrub::new(180, 20);
        let popup = s.popup(&h);
        let lane = s.lane(&h);
        let bar_page_90 = pos2(index_to_x(lane, 180, 90), lane.center().y);

        // Explicit open at t0 with the pointer well away from the popup.
        let t0 = h.time + 0.016;
        s.state.show(t0);
        let out = s.out(&mut h, 0.016, vec![move_to(AWAY)]);
        assert!(out.open && !out.dragging);
        assert_eq!(s.state.last_seen, t0);
        // Fade-in completes and the popup settles at full opacity.
        for _ in 0..10 {
            s.out(&mut h, 0.016, vec![]);
        }
        assert!(s.state.opacity >= 0.999 && !s.state.hiding);

        // Advance in 0.1 s steps to just before 2 s of inactivity: fully visible.
        while h.time + 0.1 - t0 < SCRUBBER_IDLE_HIDE - 0.001 {
            let out = s.out(&mut h, 0.1, vec![]);
            assert!(out.open && !s.state.hiding, "t={} is still inside the 2 s window", h.time - t0);
            assert_eq!(s.state.opacity, 1.0);
            assert_eq!(out.target_page, None);
            assert_eq!(out.hover_page, None);
        }
        // Step past the 2 s threshold: the smooth fade begins, still logically open.
        let t_next = h.time + 0.1;
        let out = s.out(&mut h, 0.1, vec![]);
        assert!(s.state.hiding, "inactivity fade must start at 2 s (t={})", t_next - t0);
        assert!(out.open, "output.open stays true while fading out");
        let fade_start = t0 + SCRUBBER_IDLE_HIDE;
        assert_eq!(s.state.hide_started_at, fade_start);
        assert!(s.state.opacity < 1.0 && s.state.opacity > 0.5, "fade just started: {}", s.state.opacity);
        let out = s.out(&mut h, 0.1, vec![]);
        assert!(s.state.hiding && out.open, "still open and fading");
        let mut prev = s.state.opacity;
        assert!(prev > 0.0 && prev < 0.5, "fade is progressing: {prev}");

        // Drive the rest of the fade frame by frame: opacity decreases smoothly,
        // frames are requested, nothing is committed, then it closes completely.
        let mut closed = false;
        for _ in 0..20 {
            let (out, full) = s.step(&mut h, 0.03, vec![]);
            if s.state.open {
                assert!(out.open, "output.open stays true throughout the fade-out");
                assert!(!out.dragging && out.target_page.is_none() && out.hover_page.is_none());
                let o = s.state.opacity;
                assert!(o < prev, "fade-out opacity must keep decreasing: {prev} -> {o}");
                assert!(o > 0.0 && o < 1.0, "partial fade opacity {o}");
                prev = o;
                let delay = delay_of(&full);
                assert!(
                    delay > std::time::Duration::ZERO && delay <= SCRUBBER_ANIM_REPAINT,
                    "fading frames keep requesting repaints, got {delay:?}"
                );
            } else {
                closed = true;
                assert_eq!(out, PageScrubberOutput::default(), "hidden output is default (open == false)");
                assert_eq!(s.state.opacity, 0.0);
                assert!(full.shapes.is_empty(), "nothing is painted once hidden");
                assert_eq!(delay_of(&full), std::time::Duration::MAX, "hidden overlay requests no repaint");
                break;
            }
        }
        assert!(closed, "fade-out should finish within 0.35 s of frames");
        let closed_at = h.time;
        assert!(
            closed_at - fade_start <= SCRUBBER_FADE_OUT + 0.031,
            "fade took {:.3} s after the 2 s timeout",
            closed_at - fade_start
        );
        assert_eq!(s.state.last_seen, f64::NEG_INFINITY);

        // After the fade it stays hidden, paints nothing and requests no frames.
        for _ in 0..30 {
            let (out, full) = s.step(&mut h, 0.05, vec![]);
            assert_eq!(out, PageScrubberOutput::default());
            assert!(full.shapes.is_empty());
            assert_eq!(delay_of(&full), std::time::Duration::MAX);
        }
        // Hovering, pressing and dragging the bar while hidden does nothing.
        let moved = pos2(bar_page_90.x + 60.0, bar_page_90.y);
        for ev in [move_to(bar_page_90), press_at(bar_page_90), move_to(moved), release_at(moved)] {
            let out = s.out(&mut h, 0.05, vec![ev]);
            assert_eq!(out, PageScrubberOutput::default(), "hidden scrubber ignores pointer input");
            assert!(!s.state.is_open());
        }
        let (out, full) = s.step(&mut h, 0.05, vec![move_to(popup.center())]);
        assert_eq!(out, PageScrubberOutput::default());
        assert!(full.shapes.is_empty());
        // egui requests one follow-up frame after input events; once that has
        // settled, a hidden overlay requests nothing at all.
        let (out, _) = s.step(&mut h, 0.05, vec![]);
        assert_eq!(out, PageScrubberOutput::default());
        let (out, full) = s.step(&mut h, 0.05, vec![]);
        assert_eq!(out, PageScrubberOutput::default());
        assert!(full.shapes.is_empty());
        assert_eq!(delay_of(&full), std::time::Duration::MAX);

        // Only an explicit show from the caller brings it back, with a fresh fade-in.
        let out = s.show(&mut h);
        assert!(out.open && s.state.is_open());
        assert_eq!(s.state.opacity, 0.0);
        // The re-opened popup really animates its fade-in and schedules timed
        // follow-up frames until it is fully visible.
        let mut saw_partial = false;
        let mut saw_timed_repaint = false;
        for _ in 0..10 {
            let (out, full) = s.step(&mut h, 0.016, vec![]);
            assert!(out.open, "re-opened popup stays open while fading in");
            if s.state.opacity < 1.0 {
                saw_partial = true;
                let delay = delay_of(&full);
                if delay > std::time::Duration::ZERO && delay <= SCRUBBER_ANIM_REPAINT {
                    saw_timed_repaint = true;
                }
            }
        }
        assert!(saw_partial, "re-opened popup should fade in over several frames");
        assert!(saw_timed_repaint, "fade-in frames must schedule timed follow-up repaints");
        assert!(s.state.opacity >= 0.999, "re-opened popup reaches full opacity, got {}", s.state.opacity);
        let (out, _) = s.step(&mut h, 0.016, vec![move_to(bar_page_90)]);
        assert!(out.open);
        assert_eq!(s.state.hover_page, Some(90), "hover preview works again after an explicit re-open");
    }

    #[test]
    fn scrubber_hover_resets_inactivity_timer_and_reverses_fade_out() {
        let mut h = Harness::new();
        let mut s = Scrub::new(180, 20);
        let popup = s.popup(&h);
        let lane = s.lane(&h);
        s.show_and_settle(&mut h);
        let shown_at = s.state.opened_at;
        let _ = s.out(&mut h, 0.016, vec![move_to(AWAY)]);
        // Let most of the 2 s elapse without hovering: still open and opaque.
        while h.time + 0.1 - shown_at < SCRUBBER_IDLE_HIDE - 0.001 {
            let out = s.out(&mut h, 0.1, vec![]);
            assert!(out.open && !s.state.hiding);
        }
        assert!(h.time - shown_at > SCRUBBER_IDLE_HIDE - 0.25, "most of the 2 s window elapsed");
        assert!(s.state.open && !s.state.hiding, "1.7+ s idle is still inside the 2 s window");

        // Hovering the popup background resets the inactivity timer.
        let bg = pos2(popup.center().x, popup.top() + 20.0);
        let t_hover = h.time + 0.016;
        let out = s.out(&mut h, 0.016, vec![move_to(bg)]);
        assert!(out.open && !s.state.hiding);
        assert_eq!(s.state.last_seen, t_hover, "hovering the popup must reset the inactivity timer");
        assert_eq!(out.hover_page, None, "the title area is not the bar");

        // Hovering the bar previews without committing and keeps resetting the timer.
        let bar = pos2(index_to_x(lane, 180, 42), lane.center().y);
        let mut t_last = t_hover;
        for _ in 0..5 {
            let out = s.out(&mut h, 0.1, vec![move_to(bar)]);
            t_last = h.time;
            assert_eq!(out.hover_page, Some(42));
            assert_eq!(out.target_page, None, "hover never commits");
            assert_eq!(s.state.last_seen, t_last, "every hovered frame refreshes the timer");
        }
        // More than 2 s after the original show, yet only 1.5 s after the last hover.
        let out = s.out(&mut h, 1.5, vec![move_to(AWAY)]);
        assert!(out.open && !s.state.hiding, "1.5 s after hovering must still be open");
        assert_eq!(s.state.opacity, 1.0, "stale inactivity from before the hover must not cut it short");

        // 0.6 s later (2.1 s after the last hover) the reset timer has fired:
        // the fade begins at exactly 2 s after that last activity.
        let out = s.out(&mut h, 0.6, vec![]);
        assert!(out.open && s.state.hiding, "fade must start 2 s after the last activity (hover)");
        assert_eq!(s.state.hide_started_at, t_last + SCRUBBER_IDLE_HIDE);
        assert!(s.state.opacity > 0.0 && s.state.opacity < 1.0);

        // Hovering during the fade-out cancels it and fades back in from the
        // current opacity without a flash.
        let expected_at_cancel = (1.0
            - ((h.time + 0.02 - s.state.hide_started_at) / SCRUBBER_FADE_OUT) as f32)
            .max(0.0)
            .powi(3);
        let (out, _) = s.step(&mut h, 0.02, vec![move_to(bar)]);
        assert!(out.open && !s.state.hiding, "hovering during fade-out cancels the hide");
        assert!(
            (s.state.opacity - expected_at_cancel).abs() < 0.02,
            "opacity must continue from the fade position: expected ~{expected_at_cancel}, got {}",
            s.state.opacity
        );
        let mut prev = s.state.opacity;
        for _ in 0..12 {
            let (out, _) = s.step(&mut h, 0.02, vec![]);
            assert!(out.open);
            assert!(
                s.state.opacity >= prev - 1e-6,
                "opacity must fade back in monotonically: {prev} -> {}",
                s.state.opacity
            );
            prev = s.state.opacity;
        }
        assert!(s.state.opacity >= 0.999, "back to full opacity after hover during fade, got {}", s.state.opacity);
        assert_eq!(out.hover_page, Some(42));
        assert_eq!(out.target_page, None);

        // Calling show again while fully visible does not restart the fade-in
        // (no flash) and restarts the inactivity timer.
        let _ = s.step(&mut h, 0.016, vec![move_to(AWAY)]);
        let t_show = h.time;
        s.state.show(t_show);
        let (out, _) = s.step(&mut h, 0.016, vec![]);
        assert!(out.open);
        assert_eq!(s.state.opacity, 1.0, "show while visible must keep full opacity");
        assert_eq!(s.state.last_seen, t_show);
    }

    #[test]
    fn scrubber_holding_a_drag_keeps_it_awake_and_release_restarts_the_clock() {
        let mut h = Harness::new();
        let mut s = Scrub::new(180, 20);
        let lane = s.lane(&h);
        s.show_and_settle(&mut h);
        let y = lane.center().y;
        let p = pos2(index_to_x(lane, 180, 20), y);
        let out = s.out(&mut h, 0.016, vec![move_to(p), press_at(p)]);
        assert!(out.dragging && out.open);

        // Hold the button for 6 s while scrubbing: live feedback throughout and
        // never a fade, even though the last hover / show was over 6 s ago.
        let mut page = 20usize;
        for step in 0..60 {
            page = (20 + step * 2) % 180;
            let p = pos2(index_to_x(lane, 180, page), y + 4.0);
            let (out, _full) = s.step(&mut h, 0.1, vec![move_to(p)]);
            assert!(out.dragging && out.open && !s.state.hiding, "held drag must stay awake at step {step}");
            assert_eq!(out.target_page, Some(page), "live drag feedback at step {step}");
            assert_eq!(s.state.opacity, 1.0);
            if step == 0 {
                // A held drag is driven by pointer events, so the overlay
                // schedules no timed repaint of its own: once egui's automatic
                // event follow-up has settled, it requests nothing.
                let _ = s.step(&mut h, 0.016, vec![]);
                let (quiet, quiet_full) = s.step(&mut h, 0.016, vec![]);
                assert!(quiet.dragging && quiet.open);
                assert_eq!(quiet.target_page, Some(page));
                assert_eq!(delay_of(&quiet_full), std::time::Duration::MAX);
            }
        }
        // Leave the bar vertically and keep holding for another 2 s: the
        // captured drag keeps tracking live off the bar and counts as active
        // use, so nothing fades.
        let mut off_page = 150usize;
        let mut off = pos2(index_to_x(lane, 180, off_page), y + 40.0);
        for step in 0..20 {
            off_page = 150 - step;
            off = pos2(index_to_x(lane, 180, off_page), y + 40.0 + step as f32);
            let (out, _full) = s.step(&mut h, 0.1, vec![move_to(off)]);
            assert!(
                out.dragging && out.open && !s.state.hiding,
                "held off-bar drag must stay awake at step {step}"
            );
            assert_eq!(
                out.target_page,
                Some(off_page),
                "off-bar drag keeps tracking page {off_page} at step {step}"
            );
            assert_eq!(out.hover_page, Some(off_page), "hover_page mirrors the dragged page off-bar");
            assert_eq!(s.state.opacity, 1.0);
        }
        let t_release = h.time + 0.016;
        let out = s.out(&mut h, 0.016, vec![release_at(off)]);
        assert!(!out.dragging && out.open);
        assert_eq!(out.target_page, Some(off_page), "release off-bar commits the final dragged page");
        assert_eq!(out.hover_page, None, "no hover preview remains off the bar after release");
        assert_eq!(s.state.last_seen, t_release, "release restarts the inactivity clock");

        // 1.7 s after release it is still fully visible; 0.4 s later the fade begins.
        let out = s.out(&mut h, 1.7, vec![]);
        assert!(out.open && !s.state.hiding);
        assert_eq!(s.state.opacity, 1.0);
        let out = s.out(&mut h, 0.4, vec![]);
        assert!(out.open && s.state.hiding, "fade must start 2 s after the release");
        assert!(s.state.opacity < 1.0 && s.state.opacity > 0.0);
    }

    // ------------------------------------------------------------ chapter rail

    fn chapters(n: usize) -> Vec<ChapterRailItem<'static>> {
        // Leak-free static labels for tests: a fixed pool is enough.
        const NAMES: [&str; 12] = [
            "Chapter 1", "Chapter 2", "Chapter 3", "Chapter 4", "Chapter 5", "Chapter 6",
            "Chapter 7", "Chapter 8", "Chapter 9", "Chapter 10", "Chapter 11", "Chapter 12",
        ];
        (0..n).map(|i| ChapterRailItem::new(NAMES[i % NAMES.len()])).collect()
    }

    #[test]
    fn rail_appears_after_dwell_in_bottom_zone_and_hides_with_hysteresis() {
        let mut h = Harness::new();
        let mut state = ChapterRailState::default();
        let id = Id::new("rail-dwell");
        let area = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 700.0));
        let bar_top = 700.0;
        let items = chapters(12);
        let hot = pos2(640.0, bar_top - 8.0);

        // First frame in the hot strip: armed, not visible yet.
        let out = h.state_frame(0.016, vec![move_to(hot)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert!(!out.visible && !state.visible, "dwell prevents accidental flashes");
        assert!(state.hot_since.is_some());

        // A quick sweep out of the strip cancels the dwell.
        let out = h.state_frame(0.016, vec![move_to(pos2(640.0, 300.0))], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert!(!state.visible);
        assert!(state.hot_since.is_none());
        let _ = out;

        // Dwell in the strip until the rail appears; let it animate in.
        let mut out = ChapterRailOutput::default();
        for _ in 0..16 {
            out = h.state_frame(0.03, vec![move_to(hot)], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
            });
        }
        assert!(state.visible && out.visible, "rail shows after dwelling");
        assert!(state.anim > 0.9, "anim = {}", state.anim);
        assert_eq!(out.preview, Some(3), "idle preview is current chapter");
        assert_eq!(out.committed, None);
        assert!(!out.dragging);
        assert_eq!(state.last_pointer_y, hot.y);
        assert!(state.shown_at > 0.0);

        // Slight upward movement: within hysteresis, stays visible.
        let rail = chapter_rail_rect(area, bar_top, 12).unwrap();
        assert_eq!(rail.bottom(), bar_top - RAIL_GAP);
        let out = h.state_frame(0.03, vec![move_to(pos2(640.0, bar_top - 60.0))], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert!(out.visible && state.visible, "hysteresis keeps rail open near bottom");

        // Move well away: logically hidden at once; fades out over following frames.
        let out = h.state_frame(0.03, vec![move_to(pos2(640.0, 200.0))], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert!(!state.visible, "pointer well away hides the rail");
        assert!(out.preview.is_some(), "still fading out on this frame");
        for _ in 0..20 {
            let out = h.state_frame(0.03, vec![], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
            });
            if !state.is_active() {
                assert!(!out.visible);
                assert_eq!(out.preview, None);
                break;
            }
        }
        assert_eq!(state.anim, 0.0);
        assert!(!state.is_active());

        // No chapters -> nothing shows.
        let empty: Vec<ChapterRailItem<'static>> = Vec::new();
        for _ in 0..10 {
            let out = h.state_frame(0.03, vec![move_to(hot)], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &empty, 0)
            });
            assert!(!out.visible);
        }
    }

    #[test]
    fn rail_schedules_frames_for_dwell_animation_and_autohide() {
        let mut h = Harness::new();
        let mut state = ChapterRailState::default();
        let id = Id::new("rail-schedule");
        let area = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 700.0));
        let bar_top = 700.0;
        let items = chapters(12);
        let hot = pos2(640.0, bar_top - 8.0);
        let delay_of = |out: &FullOutput| {
            out.viewport_output
                .get(&egui::ViewportId::ROOT)
                .map(|v| v.repaint_delay)
                .unwrap_or(std::time::Duration::MAX)
        };

        // Entering the hot strip arms the dwell timer; a wake-up must be scheduled
        // even if the pointer never moves again.
        let out = h.frame(0.016, vec![move_to(hot)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3);
        });
        assert!(!state.visible && state.hot_since.is_some());
        assert!(
            delay_of(&out) <= std::time::Duration::from_millis(140),
            "dwell timer should schedule a wake-up, got {:?}",
            delay_of(&out)
        );

        // Scheduled frames (no new input) show the rail; while it animates in,
        // each frame asks for the next one.
        let mut saw_animation = false;
        for _ in 0..20 {
            let out = h.frame(0.03, vec![], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3);
            });
            if state.visible && state.anim < 1.0 {
                saw_animation = true;
                assert!(
                    delay_of(&out) <= std::time::Duration::from_millis(16),
                    "animating rail must request the next frame, got {:?}",
                    delay_of(&out)
                );
            }
        }
        assert!(state.visible && saw_animation, "rail should animate in from scheduled frames");
        assert_eq!(state.anim, 1.0, "animation settles without further input");

        // Once fully shown and idle, the rail is completely event-driven: no repaint requested.
        let out = h.frame(0.016, vec![], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3);
        });
        assert_eq!(
            delay_of(&out),
            std::time::Duration::MAX,
            "a fully shown, idle rail should not keep repainting"
        );

        // Wheel summon installs an auto-hide deadline: a wake-up is scheduled for it.
        let out = h.frame(0.016, vec![wheel(-40.0)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3);
        });
        assert!(state.hide_at.is_some());
        let _ = out;
        // (egui keeps repainting for a few frames while it smooths the wheel
        // input, so look for our auto-hide wake-up on the following frames.)
        let mut scheduled = None;
        for _ in 0..60 {
            let out = h.frame(0.016, vec![], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3);
            });
            let d = delay_of(&out);
            if d > std::time::Duration::from_millis(300) && d <= std::time::Duration::from_secs(2) {
                scheduled = Some(d);
                break;
            }
        }
        assert!(
            scheduled.is_some(),
            "auto-hide deadline should be scheduled after the wheel summon"
        );

        // Jump to the scheduled deadline as eframe would: the rail hides, but
        // because it was visible at the start of this frame it must fade out
        // gradually (not snap), requesting follow-up frames.
        let deadline = state.hide_at.expect("wheel summon sets a deadline");
        h.time = deadline - 0.005;
        let out = h.frame(0.02, vec![], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3);
        });
        assert!(!state.visible, "deadline hides the rail");
        assert!(
            state.anim > 0.2 && state.anim < 1.0,
            "fade-out should start gradually, anim = {}",
            state.anim
        );
        assert!(
            delay_of(&out) <= std::time::Duration::from_millis(16),
            "the first fade-out frame must request the next frame, got {:?}",
            delay_of(&out)
        );
        // Subsequent scheduled frames finish the fade; once at rest, nothing more is requested.
        let mut hid = false;
        for _ in 0..40 {
            let out = h.frame(0.016, vec![], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3);
            });
            if state.anim == 0.0 {
                hid = true;
                assert!(!state.visible);
                assert_eq!(delay_of(&out), std::time::Duration::MAX);
                break;
            }
            assert!(
                delay_of(&out) <= std::time::Duration::from_millis(16),
                "fade-out must keep requesting frames, anim = {}, delay = {:?}",
                state.anim,
                delay_of(&out)
            );
        }
        assert!(hid, "rail should auto-hide and finish fading without further input");
        assert_eq!(state.anim, 0.0);

        // The pointer is still resting in the hot strip. The auto-hide must
        // stick (no immediate re-summon by dwell) until the pointer leaves.
        for _ in 0..12 {
            let out = h.frame(0.03, vec![], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3);
            });
            assert!(!state.visible && state.anim == 0.0, "latched rail stays hidden");
            assert_eq!(delay_of(&out), std::time::Duration::MAX);
        }
        assert!(state.hot_latched);

        // Leaving the strip re-arms it; coming back and dwelling shows it again.
        let _ = h.frame(0.03, vec![move_to(pos2(640.0, 300.0))], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3);
        });
        assert!(!state.hot_latched && !state.visible);
        for _ in 0..20 {
            let _ = h.frame(0.03, vec![move_to(hot)], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3);
            });
        }
        assert!(
            state.visible && state.anim == 1.0,
            "re-entering the hot strip after leaving re-arms the hover summon"
        );
    }

    #[test]
    fn rail_programmatic_show_and_hide() {
        let mut h = Harness::new();
        let mut state = ChapterRailState::default();
        let id = Id::new("rail-programmatic");
        let area = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 700.0));
        let bar_top = 700.0;
        let items = chapters(12);

        // Pointer is far away from the bottom: no automatic activation.
        let far = pos2(200.0, 100.0);
        let out = h.state_frame(0.016, vec![move_to(far)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 2)
        });
        assert!(!out.visible && !state.visible);

        // Programmatic summon.
        state.show(h.time + 0.016);
        let mut out = ChapterRailOutput::default();
        for _ in 0..16 {
            out = h.state_frame(0.03, vec![move_to(far)], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 2)
            });
        }
        assert!(out.visible && state.visible, "show() keeps the rail open");
        assert!(state.anim > 0.9);
        assert_eq!(out.preview, Some(2));

        // Programmatic hide fades it out.
        state.hide();
        for _ in 0..20 {
            let out = h.state_frame(0.03, vec![move_to(far)], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 2)
            });
            if !state.is_active() {
                assert!(!out.visible);
                break;
            }
        }
        assert!(!state.is_active());
        assert!(!state.visible && !state.dragging);
    }

    #[test]
    fn rail_hidden_while_suppressed_does_not_ghost_when_called_again() {
        let mut h = Harness::new();
        let mut state = ChapterRailState::default();
        let id = Id::new("rail-suppressed");
        let area = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 700.0));
        let bar_top = 700.0;
        let items = chapters(12);
        let far = pos2(200.0, 100.0);

        // Show programmatically and let it animate fully in.
        state.show(h.time + 0.016);
        let mut out = ChapterRailOutput::default();
        for _ in 0..16 {
            out = h.state_frame(0.03, vec![move_to(far)], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 2)
            });
        }
        assert!(out.visible && state.anim > 0.9);

        // The caller hides the rail, then skips calling chapter_rail for a while
        // (as ui.rs does while the page scrubber is active).
        state.hide();
        h.time += 0.5;
        let out = h.state_frame(0.03, vec![move_to(far)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 2)
        });
        assert!(!out.visible, "a hide that elapsed while suppressed must not ghost");
        assert_eq!(out.preview, None);
        assert_eq!(state.anim, 0.0);
        assert!(!state.is_active());
    }

    #[test]
    fn rail_wheel_down_near_bottom_summons_it() {
        let mut h = Harness::new();
        let area = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 700.0));
        let bar_top = 700.0;
        let items = chapters(12);

        // Wheel DOWN (negative content delta) in the top half must not summon it.
        let mut state = ChapterRailState::default();
        let top = pos2(640.0, 120.0);
        let _ = h.state_frame(0.016, vec![move_to(top)], |ctx| {
            chapter_rail(ctx, Id::new("rail-wheel-top"), &mut state, area, bar_top, &items, 2)
        });
        for _ in 0..6 {
            let (out, scroll) = h.state_frame(0.016, vec![wheel(-40.0)], |ctx| {
                let out = chapter_rail(ctx, Id::new("rail-wheel-top"), &mut state, area, bar_top, &items, 2);
                (out, ctx.input(|i| i.raw_scroll_delta.y))
            });
            assert!(!out.visible && !state.visible, "wheel in the top half is not a summon");
            assert_eq!(scroll, -40.0, "wheel away from the bottom is left for the reader (zoom)");
        }

        // Wheel UP near the bottom must not summon it either.
        let mut state = ChapterRailState::default();
        let low = pos2(640.0, 600.0);
        let _ = h.state_frame(0.016, vec![move_to(low)], |ctx| {
            chapter_rail(ctx, Id::new("rail-wheel-up"), &mut state, area, bar_top, &items, 2)
        });
        let (out, scroll_up) = h.state_frame(0.016, vec![wheel(40.0)], |ctx| {
            let out = chapter_rail(ctx, Id::new("rail-wheel-up"), &mut state, area, bar_top, &items, 2);
            (out, ctx.input(|i| i.raw_scroll_delta.y))
        });
        assert!(!out.visible && !state.visible, "wheel up is not a summon");
        assert_eq!(scroll_up, 40.0, "wheel up still reaches the reader's zoom");

        // Wheel DOWN near the bottom: immediate summon, no dwell needed, and the
        // notch is claimed so the reader does not zoom out underneath the rail.
        let (out, scroll_down) = h.state_frame(0.016, vec![wheel(-40.0)], |ctx| {
            let out = chapter_rail(ctx, Id::new("rail-wheel-up"), &mut state, area, bar_top, &items, 2);
            (out, ctx.input(|i| i.raw_scroll_delta.y))
        });
        assert!(state.visible && out.visible, "wheel down near bottom shows the rail");
        assert!(state.hide_at.is_some(), "wheel summon has an auto-hide timeout");
        assert_eq!(scroll_down, 0.0, "summoning wheel notch is consumed for the rail");
        assert_eq!(ctx_scroll(&h), 0.0);

        // Staying put: rail lingers for ~1.8 s then hides on its own.
        let mut hidden = false;
        for _ in 0..80 {
            let out = h.state_frame(0.03, vec![], |ctx| {
                chapter_rail(ctx, Id::new("rail-wheel-up"), &mut state, area, bar_top, &items, 2)
            });
            if !state.visible && !out.visible {
                hidden = true;
                break;
            }
        }
        assert!(hidden, "wheel-summoned rail auto-hides after its timeout");
    }

    fn ctx_scroll(h: &Harness) -> f32 {
        h.ctx.input(|i| i.raw_scroll_delta.y)
    }

    #[test]
    fn rail_drag_previews_live_and_commits_on_release() {
        let mut h = Harness::new();
        let mut state = ChapterRailState::default();
        let id = Id::new("rail-drag");
        let area = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 700.0));
        let bar_top = 700.0;
        let items = chapters(12);
        let rail = chapter_rail_rect(area, bar_top, 12).unwrap();
        let lane = rail_lane(rail);
        let baseline = rail.center().y;

        // Summon by dwelling in the hot strip.
        let hot = pos2(640.0, bar_top - 8.0);
        for _ in 0..18 {
            h.state_frame(0.03, vec![move_to(hot)], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
            });
        }
        assert!(state.visible && state.anim > 0.9);

        // Hover the rail at chapter 8: live preview, no commit, not dragging yet.
        let x8 = index_to_x(lane, 12, 8);
        let out = h.state_frame(0.03, vec![move_to(pos2(x8, baseline))], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert!(out.visible);
        assert_eq!(out.preview, Some(8));
        assert!(!out.dragging && state.drag_pos.is_none());
        assert_eq!(out.committed, None);

        // Press starts dragging immediately at that position.
        let out = h.state_frame(0.016, vec![press_at(pos2(x8, baseline))], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert!(out.dragging && state.dragging);
        assert_eq!(out.preview, Some(8));
        assert!(state.drag_pos.is_some());
        assert_eq!(out.committed, None);

        // Drag right past the last chapter: preview clamps to chapter 11, still dragging.
        let far_right = pos2(lane.right() + 700.0, baseline - 40.0);
        let out = h.state_frame(0.016, vec![move_to(far_right)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert!(out.dragging);
        assert_eq!(out.preview, Some(11), "clamped to last chapter while dragging");
        assert_eq!(out.committed, None, "nothing committed until release");
        assert_eq!(state.drag_pos, Some(1.0));

        // Drag back left beyond the first chapter: preview clamps to 0.
        let far_left = pos2(lane.left() - 700.0, baseline + 500.0);
        let out = h.state_frame(0.016, vec![move_to(far_left)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert!(out.dragging, "keeps tracking far outside the rail/window");
        assert_eq!(out.preview, Some(0));
        assert_eq!(state.drag_pos, Some(0.0));

        // Drag to chapter 7 then release: commit 7 exactly once.
        let x7 = index_to_x(lane, 12, 7);
        let out = h.state_frame(0.016, vec![move_to(pos2(x7, baseline))], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert_eq!(out.preview, Some(7));
        let out = h.state_frame(0.016, vec![release_at(pos2(x7, baseline))], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert!(!out.dragging && !state.dragging);
        assert_eq!(out.committed, Some(7));
        assert_eq!(out.preview, Some(7), "preview stays at the hovered spot");
        assert!(state.visible, "lingers after release");
        assert!(state.hide_at.is_some());
        assert!(state.drag_pos.is_none());

        // Next frame: no repeated commit.
        let out = h.state_frame(0.016, vec![], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 7)
        });
        assert_eq!(out.committed, None);
        assert!(out.visible);
        assert_eq!(out.preview, Some(7));

        // After the linger timeout the rail disappears without any pointer movement.
        let mut gone = false;
        for _ in 0..90 {
            let out = h.state_frame(0.03, vec![], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 7)
            });
            if !out.visible && !state.visible {
                gone = true;
                break;
            }
        }
        assert!(gone, "rail auto-hides after the post-release timeout");
        assert_eq!(state.anim, 0.0);
    }

    #[test]
    fn rail_click_commits_and_clicking_current_is_noop() {
        let mut h = Harness::new();
        let mut state = ChapterRailState::default();
        let id = Id::new("rail-click");
        let area = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 700.0));
        let bar_top = 700.0;
        let items = chapters(12);
        let rail = chapter_rail_rect(area, bar_top, 12).unwrap();
        let lane = rail_lane(rail);
        let baseline = rail.center().y;

        let hot = pos2(640.0, bar_top - 8.0);
        for _ in 0..18 {
            h.state_frame(0.03, vec![move_to(hot)], |ctx| {
                chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
            });
        }
        // Click chapter 10: press then release at the same spot.
        let p10 = pos2(index_to_x(lane, 12, 10), baseline);
        h.state_frame(0.016, vec![move_to(p10)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        let out = h.state_frame(0.016, vec![press_at(p10)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert!(out.dragging);
        assert_eq!(out.preview, Some(10));
        let out = h.state_frame(0.016, vec![release_at(p10)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert_eq!(out.committed, Some(10));

        // Still hovering the rail after release: pressing the current chapter (10) commits nothing.
        let out = h.state_frame(0.016, vec![press_at(p10)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 10)
        });
        assert!(out.dragging);
        let out = h.state_frame(0.016, vec![release_at(p10)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 10)
        });
        assert!(!out.dragging);
        assert_eq!(out.committed, None, "choosing the current chapter is a no-op");
    }

    #[test]
    fn rail_ignores_presses_while_hidden() {
        let mut h = Harness::new();
        let mut state = ChapterRailState::default();
        let id = Id::new("rail-hidden");
        let area = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 700.0));
        let bar_top = 700.0;
        let items = chapters(12);
        let rail = chapter_rail_rect(area, bar_top, 12).unwrap();
        let lane = rail_lane(rail);
        let p = pos2(index_to_x(lane, 12, 9), rail.center().y);

        // Rail is hidden; clicking where it would be must not drag or commit.
        let out = h.state_frame(0.016, vec![move_to(p), press_at(p)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        let out2 = h.state_frame(0.016, vec![release_at(p)], |ctx| {
            chapter_rail(ctx, id, &mut state, area, bar_top, &items, 3)
        });
        assert!(!out.visible && !out.dragging && out.preview.is_none());
        assert_eq!(out.committed, None);
        assert_eq!(out2.committed, None);
        assert!(!state.visible && !state.dragging && state.anim == 0.0);
        assert!(state.hot_since.is_none(), "pointer at the rail is above the hot strip");
    }

    #[test]
    fn text_helpers_elide_and_flatten() {
        let ctx = egui::Context::default();
        let _ = ctx.run(RawInput::default(), |ctx| {
            let p = ctx.layer_painter(egui::LayerId::new(Order::Background, Id::new("elide")));
            let font = FontId::proportional(13.0);
            let color = Color32::WHITE;
            assert_eq!(elide(&p, "short", &font, color, 500.0), "short");
            assert_eq!(elide(&p, "   ", &font, color, 500.0), "");
            assert_eq!(elide(&p, "some text", &font, color, 0.0), "");
            let long = "A very long chapter title that is definitely wider than the little lane";
            let cut = elide(&p, long, &font, color, 90.0);
            assert!(cut.ends_with('…'));
            assert!(cut.chars().count() < long.chars().count());
            let width = p.layout_no_wrap(cut.clone(), font.clone(), color).size().x;
            assert!(width <= 90.0 + 0.5, "elided width {width}");
            let cut_tiny = elide(&p, long, &font, color, 3.0);
            assert_eq!(cut_tiny, "…");
            assert_eq!(elide(&p, "line one\nline two\tthree", &font, color, 500.0), "line one line two three");
        });
    }
}
