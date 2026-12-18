//! The PromptScope look: calm navy (or light grey) surfaces, mostly neutral, with one cyan
//! accent kept for the main action, focus, links and what is chosen.
//!
//! One system: the spacing scale below, readable type (nothing under 13 px, sentence case),
//! one filled button per view, every other button outlined, one radius family.

use eframe::egui::{
    self, Button, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Margin, Rect,
    RichText, Stroke, Style, TextStyle, Theme, Ui, Visuals, vec2,
};

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub surface: Color32,
    pub raised: Color32,
    pub code_bg: Color32,
    pub border: Color32,
    pub text: Color32,
    pub strong: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub teal: Color32,
    pub on_accent: Color32,
    pub success: Color32,
    pub warn: Color32,
    pub error: Color32,
    pub slate: Color32,
}

/// The spacing scale: every gap and margin is one of these.
pub const S1: f32 = 4.0;
pub const S2: f32 = 8.0;
pub const S3: f32 = 12.0;
pub const S4: f32 = 16.0;
/// The height of the large buttons that start or stop something.
pub const BUTTON_H: f32 = 36.0;

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub const DARK: Palette = Palette {
    bg: hex(0x0b1117),
    surface: hex(0x111a22),
    raised: hex(0x16222c),
    code_bg: hex(0x081016),
    border: hex(0x1f2d38),
    text: hex(0xd5dee6),
    strong: hex(0xf3f7fa),
    muted: hex(0x8b9bab),
    accent: hex(0x22d3ee),
    teal: hex(0x2dd4bf),
    on_accent: hex(0x04141a),
    success: hex(0x34d399),
    warn: hex(0xfbbf24),
    error: hex(0xf87171),
    slate: hex(0x94a3b8),
};

pub const LIGHT: Palette = Palette {
    bg: hex(0xeef3f7),
    surface: hex(0xffffff),
    raised: hex(0xf3f7fa),
    code_bg: hex(0xf5f8fb),
    border: hex(0xd5dfe7),
    text: hex(0x1e2a35),
    strong: hex(0x0b141c),
    muted: hex(0x56657a),
    accent: hex(0x0e7490),
    teal: hex(0x0f766e),
    on_accent: hex(0xffffff),
    success: hex(0x047857),
    warn: hex(0x8a6100),
    error: hex(0xb91c1c),
    slate: hex(0x475569),
};

/// The palette for the theme `ui` is drawn with.
pub fn pal(ui: &Ui) -> Palette {
    if ui.visuals().dark_mode { DARK } else { LIGHT }
}

/// `a` blended towards `b` by `t` (0 = a, 1 = b).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

fn style(dark: bool) -> Style {
    let p = if dark { DARK } else { LIGHT };
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    let r8 = CornerRadius::same(8);

    v.panel_fill = p.bg;
    v.window_fill = p.surface;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = r8;
    v.extreme_bg_color = p.code_bg;
    v.faint_bg_color = mix(p.surface, p.accent, 0.035);
    v.code.bg_color = p.code_bg;
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.error;
    v.weak_text_color = Some(p.muted);
    v.selection.bg_fill = mix(p.surface, p.accent, if dark { 0.28 } else { 0.18 });
    // A focused text field gets the same 2 px accent ring.
    v.selection.stroke = Stroke::new(2.0, p.accent);
    v.interact_cursor = Some(CursorIcon::PointingHand);
    v.slider_trailing_fill = true;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    w.noninteractive.corner_radius = r8;

    w.inactive.bg_fill = p.surface;
    w.inactive.weak_bg_fill = p.surface;
    w.inactive.bg_stroke = Stroke::new(1.0, mix(p.border, p.muted, 0.35));
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.inactive.corner_radius = r8;

    let hover = mix(p.surface, p.text, 0.06);
    w.hovered.bg_fill = hover;
    w.hovered.weak_bg_fill = hover;
    w.hovered.bg_stroke = Stroke::new(1.0, p.muted);
    w.hovered.fg_stroke = Stroke::new(1.0, p.strong);
    w.hovered.corner_radius = r8;
    w.hovered.expansion = 0.0;

    // Also the keyboard focus: a 2 px accent ring.
    let press = mix(p.surface, p.text, 0.10);
    w.active.bg_fill = press;
    w.active.weak_bg_fill = press;
    w.active.bg_stroke = Stroke::new(2.0, p.accent);
    w.active.fg_stroke = Stroke::new(1.0, p.strong);
    w.active.corner_radius = r8;

    w.open.bg_fill = p.surface;
    w.open.weak_bg_fill = hover;
    w.open.bg_stroke = Stroke::new(1.0, p.muted);
    w.open.fg_stroke = Stroke::new(1.0, p.strong);
    w.open.corner_radius = r8;

    let mut s = Style {
        visuals: v,
        ..Style::default()
    };
    s.spacing.item_spacing = vec2(S2, S2);
    s.spacing.button_padding = vec2(S3, 5.0);
    s.spacing.interact_size.y = 28.0;
    s.spacing.icon_width = 16.0;
    s.spacing.menu_margin = Margin::same(8);
    s.text_styles = [
        (
            TextStyle::Heading,
            FontId::new(20.0, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(15.0, FontFamily::Proportional)),
        (
            TextStyle::Button,
            FontId::new(15.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        ),
        (
            TextStyle::Small,
            FontId::new(13.0, FontFamily::Proportional),
        ),
    ]
    .into();
    s
}

/// Install both themes and switch to the chosen one.
pub fn apply(ctx: &egui::Context, dark: bool) {
    ctx.set_style_of(Theme::Dark, style(true));
    ctx.set_style_of(Theme::Light, style(false));
    ctx.set_theme(if dark { Theme::Dark } else { Theme::Light });
}

/// A rounded panel with a thin border that groups related controls.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal(ui);
    card_frame(&p)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

pub fn card_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(12)
        .inner_margin(S4 as i8)
}

/// The heading of a card: plain, in sentence case.
pub fn section_title(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    ui.label(RichText::new(text).size(16.0).strong().color(p.strong));
}

/// One line of help under a heading or control: muted, 13 px, wrapping.
pub fn hint(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    ui.add(egui::Label::new(RichText::new(text).small().color(p.muted)).wrap());
}

/// A numbered step heading: a small circle with the number (a tick once `done`), then the
/// title.
pub fn step(ui: &mut Ui, n: u32, title: &str, done: bool) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        let d = 22.0;
        let (rect, _) = ui.allocate_exact_size(vec2(d, d), egui::Sense::hover());
        let (fill, fg) = if done {
            (p.success, p.on_accent)
        } else {
            (p.raised, p.muted)
        };
        ui.painter().circle_filled(rect.center(), d / 2.0, fill);
        if !done {
            ui.painter()
                .circle_stroke(rect.center(), d / 2.0 - 0.5, Stroke::new(1.0, p.border));
        }
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            if done {
                "✓".to_string()
            } else {
                n.to_string()
            },
            FontId::new(13.0, FontFamily::Proportional),
            fg,
        );
        ui.label(RichText::new(title).size(15.0).strong().color(p.strong));
    });
}

/// A tab bar: the options in one sunken strip, the chosen one tinted and outlined. Never a
/// solid fill, so it doesn't look like an action button. Returns the index clicked, if any.
pub fn segmented(ui: &mut Ui, options: &[&str], chosen: usize, min_width: f32) -> Option<usize> {
    let p = pal(ui);
    let mut clicked = None;
    // The strip adds 3 px of margin and 1 px of border on each side, and 2 px between tabs:
    // the tabs shrink so the whole never asks for more than the panel has (a side panel
    // would grow to fit it, a little more every frame).
    let n = options.len().max(1) as f32;
    let fits = (ui.available_width() - 8.0 - 2.0 * (n - 1.0)) / n;
    let min_width = min_width.min(fits.max(0.0));
    Frame::new()
        .fill(p.code_bg)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(10)
        .inner_margin(3)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (i, label) in options.iter().enumerate() {
                    let on = i == chosen;
                    let text = RichText::new(*label).strong();
                    let b = if on {
                        Button::new(text.color(p.accent))
                            .fill(mix(p.surface, p.accent, 0.18))
                            .stroke(Stroke::new(1.0, mix(p.surface, p.accent, 0.6)))
                    } else {
                        Button::new(text.color(p.muted))
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE)
                    };
                    let r = ui.add(b.corner_radius(7).min_size(vec2(min_width, 28.0)));
                    if r.clicked() && !on {
                        clicked = Some(i);
                    }
                }
            });
        });
    clicked
}

/// One of a few options to pick from, as a card with a radio mark: `◉` and an accent outline
/// when chosen. Looks like a choice, not like an action button. Use `choice_cards` for a row.
/// Its content is padded to `height`; returns the height the content needs.
pub fn choice_card(
    ui: &mut Ui,
    chosen: bool,
    enabled: bool,
    title: &str,
    line: &str,
    width: f32,
    height: f32,
) -> (egui::Response, f32) {
    let p = pal(ui);
    // The same border width either way, so both cards have the same size.
    let (fill, stroke) = if chosen {
        (mix(p.surface, p.accent, 0.12), Stroke::new(2.0, p.accent))
    } else {
        (p.surface, Stroke::new(2.0, p.border))
    };
    let inner = ui.allocate_ui(vec2(width, 0.0), |ui| {
        ui.add_enabled_ui(enabled, |ui| {
            Frame::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radius(10)
                .inner_margin(Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    // Less the margins (12 + 12) and the border (2 + 2): never wider than `width`.
                    ui.set_width((width - 28.0).max(0.0));
                    let needs = ui
                        .horizontal(|ui| {
                            let mark = if chosen { "◉" } else { "○" };
                            let c = if chosen { p.accent } else { p.muted };
                            ui.label(RichText::new(mark).size(16.0).color(c));
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(RichText::new(title).strong().size(15.0).color(p.strong));
                                ui.label(RichText::new(line).small().color(p.muted));
                            });
                        })
                        .response
                        .rect
                        .height();
                    // The frame's own layout runs along the row: a minimum height, not a space.
                    ui.set_min_height(height);
                    needs
                })
        })
    });
    let needs = inner.inner.inner.inner;
    let rect = inner.response.rect;
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let r = ui.interact(rect, ui.scope_id().with(("choice", title)), sense);
    if enabled && r.hovered() {
        if !chosen {
            ui.painter().rect_stroke(
                rect,
                10,
                Stroke::new(1.0, mix(p.border, p.accent, 0.6)),
                egui::StrokeKind::Inside,
            );
        }
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    (r, needs)
}

/// A row of `choice_card`s with the same width, tops lined up and the same height (the
/// tallest one's, from the frame before, as wrapping text can make one taller). `cards`:
/// (chosen, title, line). Returns each card's response.
pub fn choice_cards(
    ui: &mut Ui,
    id: &str,
    enabled: bool,
    cards: &[(bool, String, String)],
) -> Vec<egui::Response> {
    let key = ui.scope_id().with(("choice-cards", id));
    let height: f32 = ui.ctx().data(|d| d.get_temp(key)).unwrap_or(0.0);
    let mut tallest = 0.0_f32;
    let mut out = vec![];
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let n = cards.len().max(1) as f32;
        let w = (ui.available_width() - 8.0 * (n - 1.0)) / n;
        for (chosen, title, line) in cards {
            let (r, needs) = choice_card(ui, *chosen, enabled, title, line, w, height);
            tallest = tallest.max(needs);
            out.push(r);
        }
    });
    if tallest != height {
        ui.ctx().data_mut(|d| d.insert_temp(key, tallest));
        ui.ctx().request_repaint();
    }
    out
}

/// The main call to action: solid accent fill.
pub fn primary_button(p: &Palette, text: &str) -> Button<'static> {
    // The spacers centre the label when the button is wider than it.
    Button::new((
        egui::Atom::grow(),
        RichText::new(text.to_owned()).strong().color(p.on_accent),
        egui::Atom::grow(),
    ))
    .fill(p.accent)
    .stroke(Stroke::NONE)
    .corner_radius(8)
}

/// A destructive or stopping action: red outline, no fill.
pub fn danger_button(p: &Palette, text: &str) -> Button<'static> {
    Button::new((
        egui::Atom::grow(),
        RichText::new(text.to_owned()).strong().color(p.error),
        egui::Atom::grow(),
    ))
    .fill(p.surface)
    .stroke(Stroke::new(1.0, p.error))
    .corner_radius(8)
}

/// A quiet row that opens to show more: a chevron, the title, and a short `status` on the
/// right (under the title when both don't fit). `open` belongs to the caller, which may
/// open it when something waits for the user.
pub fn more_row(
    ui: &mut Ui,
    title: &str,
    status: &str,
    status_color: Color32,
    open: &mut bool,
    add: impl FnOnce(&mut Ui),
) {
    let p = pal(ui);
    let w = ui.available_width();
    let title_g = ui.painter().layout_no_wrap(
        title.to_owned(),
        FontId::new(15.0, FontFamily::Proportional),
        p.strong,
    );
    let status_g = ui.painter().layout_no_wrap(
        status.to_owned(),
        FontId::new(13.0, FontFamily::Proportional),
        status_color,
    );
    let left = S2 + 20.0;
    let one_line = left + title_g.size().x + S4 + status_g.size().x + S2 <= w;
    let h = if one_line { 36.0 } else { 52.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), egui::Sense::click());
    if resp.clicked() {
        *open = !*open;
    }
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, 8, mix(p.surface, p.text, 0.05));
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect,
            8,
            Stroke::new(2.0, p.accent),
            egui::StrokeKind::Inside,
        );
    }
    let painter = ui.painter();
    let title_y = if one_line {
        rect.center().y
    } else {
        rect.top() + 17.0
    };
    // A drawn chevron: the fonts have no arrow glyph.
    let c = egui::pos2(rect.left() + S2 + 5.0, title_y);
    let pts = if *open {
        vec![
            c + vec2(-4.0, -2.0),
            c + vec2(4.0, -2.0),
            c + vec2(0.0, 3.0),
        ]
    } else {
        vec![
            c + vec2(-2.0, -4.0),
            c + vec2(3.0, 0.0),
            c + vec2(-2.0, 4.0),
        ]
    };
    painter.add(egui::Shape::convex_polygon(pts, p.muted, Stroke::NONE));
    painter.galley(
        egui::pos2(rect.left() + left, title_y - title_g.size().y / 2.0),
        title_g,
        p.strong,
    );
    if one_line {
        let pos = egui::pos2(
            rect.right() - S2 - status_g.size().x,
            rect.center().y - status_g.size().y / 2.0,
        );
        painter.galley(pos, status_g, status_color);
    } else {
        // Clipped to the row: a very long status is cut, never widening the panel.
        painter.with_clip_rect(rect).galley(
            egui::pos2(rect.left() + left, rect.top() + 28.0),
            status_g,
            status_color,
        );
    }
    if *open {
        ui.add_space(S1);
        ui.indent(("more-row", title), |ui| add(ui));
        ui.add_space(S2);
    }
}

/// Any other action: the outlined neutral look, label centred when the button is wide.
pub fn secondary_button(text: &str) -> Button<'static> {
    Button::new((egui::Atom::grow(), text.to_owned(), egui::Atom::grow()))
}

/// In a `horizontal_wrapped` row: draw `add` on this line if it fits, else on the next one.
/// Frames (tab strips, badges, a combo box) don't wrap by themselves: egui places them before
/// it knows how wide they are. So this goes by the width they took the frame before.
pub fn wrapping<R>(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let id = ui.scope_id().with(id);
    let width = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
    if width > room(ui) + 0.5 && !line_is_empty(ui) {
        ui.end_row();
    }
    remember_width(ui, id, width, add)
}

/// Like `wrapping`, but against the right edge: on this line when it fits, else at the right
/// end of the next line. Never on top of what's to its left.
pub fn wrapping_right<R>(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let id = ui.scope_id().with(id);
    let width = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
    if width > room(ui) + 0.5 && !line_is_empty(ui) {
        ui.end_row();
    }
    // A pixel to spare: rounding must not push the last button onto a line of its own.
    ui.add_space((room(ui) - width - 1.0).max(0.0));
    remember_width(ui, id, width, add)
}

/// What's left of the current line. (In a wrapping row, `available_width` is the whole row.)
fn room(ui: &Ui) -> f32 {
    ui.max_rect().right() - ui.cursor().left()
}

fn line_is_empty(ui: &Ui) -> bool {
    ui.cursor().left() <= ui.max_rect().left() + 0.5
}

fn remember_width<R>(ui: &mut Ui, id: egui::Id, was: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    // One line, whatever room is left: the width measured is the one it needs, and the next
    // frame places it where that fits.
    let line = egui::UiBuilder::new().layout(egui::Layout::left_to_right(egui::Align::Center));
    let r = ui.scope_builder(line, add);
    let width = r.response.rect.width();
    if (width - was).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, width));
        // Laid out with last frame's width: draw again with the right one.
        ui.ctx().request_repaint();
    }
    r.inner
}

/// A small rounded pill with a tinted fill.
pub fn badge(ui: &mut Ui, text: impl Into<String>, color: Color32) -> egui::Response {
    let p = pal(ui);
    Frame::new()
        .fill(mix(p.surface, color, 0.12))
        .stroke(Stroke::new(1.0, mix(p.surface, color, 0.30)))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text.into()).small().strong().color(color))
        })
        .response
}

/// A tinted message row with a coloured bar on the left.
pub fn note(ui: &mut Ui, text: &str, color: Color32, text_color: Color32) {
    let p = pal(ui);
    let r = Frame::new()
        .fill(mix(p.surface, color, 0.10))
        .corner_radius(6)
        .inner_margin(Margin {
            left: 12,
            right: 8,
            top: 6,
            bottom: 6,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(text).color(text_color)).wrap());
        })
        .response;
    let bar = Rect::from_min_size(r.rect.min, vec2(3.0, r.rect.height()));
    ui.painter().rect_filled(
        bar,
        CornerRadius {
            nw: 6,
            sw: 6,
            ne: 0,
            se: 0,
        },
        color,
    );
}

/// Badge colour for an HTTP status.
pub fn status_color(p: &Palette, status: u16) -> Color32 {
    match status {
        200..=299 => p.success,
        400..=499 => p.warn,
        _ => p.error,
    }
}

/// Colour for a message role in the viewer.
pub fn role_color(p: &Palette, role: &str) -> Color32 {
    match role {
        "user" => p.accent,
        "assistant" | "model" => p.teal,
        _ => p.slate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lum(c: Color32) -> f64 {
        let ch = |v: u8| {
            let s = v as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f64 {
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn text_colours_meet_wcag_aa() {
        for p in [DARK, LIGHT] {
            for bg in [p.bg, p.surface, p.raised] {
                for fg in [
                    p.text, p.muted, p.accent, p.teal, p.success, p.warn, p.error,
                ] {
                    assert!(
                        contrast(fg, bg) >= 4.5,
                        "{fg:?} on {bg:?}: {:.2}",
                        contrast(fg, bg)
                    );
                }
            }
            assert!(contrast(p.on_accent, p.accent) >= 4.5);
        }
    }
}

#[cfg(test)]
mod width_tests {
    use super::*;

    /// The width the widgets take in a 400 px wide area, over a few frames: it must stay
    /// inside, or a side panel holding them grows every frame.
    fn width_taken(draw: impl Fn(&mut Ui)) -> f32 {
        let ctx = egui::Context::default();
        let mut taken = 0.0;
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 600.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let r = ui.scope(|ui| draw(ui)).response;
                taken = r.rect.width();
            });
            out.textures_delta.clear();
        }
        taken
    }

    #[test]
    fn cards_in_a_row_line_up() {
        let ctx = egui::Context::default();
        let mut rects = vec![];
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 600.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                rects = choice_cards(
                    ui,
                    "test",
                    true,
                    &[
                        (true, "Terminal only".into(), "short".into()),
                        (
                            false,
                            "Full desktop".into(),
                            "a line long enough to wrap onto a second line here".into(),
                        ),
                    ],
                )
                .iter()
                .map(|r| r.rect)
                .collect();
            });
            out.textures_delta.clear();
        }
        assert_eq!(rects[0].top(), rects[1].top(), "{rects:?}");
        assert_eq!(rects[0].height(), rects[1].height(), "{rects:?}");
    }

    #[test]
    fn tabs_and_cards_stay_inside_their_width() {
        let tabs = width_taken(|ui| {
            let w = (ui.available_width() - 4.0) / 2.0;
            segmented(ui, &["In the sandbox", "On this computer"], 0, w);
        });
        assert!(tabs <= 400.0, "tabs took {tabs}");
        let cards = width_taken(|ui| {
            choice_cards(
                ui,
                "test",
                true,
                &[
                    (true, "Terminal only".into(), "CLI agents".into()),
                    (
                        false,
                        "Full desktop".into(),
                        "Linux desktop with VS Code, Firefox and more words to wrap".into(),
                    ),
                ],
            );
        });
        assert!(cards <= 400.0, "cards took {cards}");
    }
}

#[cfg(test)]
mod wrapping_tests {
    use super::*;

    /// A header like the Requests one, in a panel `width` wide, a few frames on: the rects of
    /// the badge, the tab strip and the right-hand buttons.
    fn header(width: f32) -> (Rect, Rect, Rect) {
        let ctx = egui::Context::default();
        let mut rects = (Rect::NOTHING, Rect::NOTHING, Rect::NOTHING);
        for _ in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 400.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let tabs = wrapping(ui, "tabs", |ui| {
                        segmented(ui, &["Requests", "Usage"], 0, 92.0);
                        ui.min_rect()
                    });
                    let count =
                        wrapping(ui, "count", |ui| badge(ui, "2783 captured", Color32::GRAY)).rect;
                    let buttons = wrapping_right(ui, "buttons", |ui| {
                        let a = ui.button("⟳  Reload").rect;
                        a.union(ui.button("Open log folder").rect)
                    });
                    rects = (tabs, count, buttons);
                });
            });
            out.textures_delta.clear();
        }
        rects
    }

    #[test]
    fn buttons_share_the_line_when_there_is_room() {
        let (_, count, buttons) = header(900.0);
        assert!(buttons.top() < count.bottom(), "{count:?} {buttons:?}");
        assert!(
            buttons.right() <= 900.0 && buttons.right() > 880.0,
            "{buttons:?}"
        );
    }

    #[test]
    fn buttons_wrap_instead_of_covering_the_count() {
        for width in [300.0, 380.0, 450.0] {
            let (tabs, count, buttons) = header(width);
            assert!(
                !buttons.intersects(count),
                "at {width}: {count:?} {buttons:?}"
            );
            assert!(
                !buttons.intersects(tabs),
                "at {width}: {tabs:?} {buttons:?}"
            );
            assert!(buttons.right() <= width + 0.5, "at {width}: {buttons:?}");
        }
    }
}

#[cfg(test)]
mod more_row_tests {
    use super::*;

    #[test]
    fn a_long_status_never_widens_the_row() {
        let ctx = egui::Context::default();
        let mut taken = 0.0;
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(300.0, 600.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let mut open = true;
                let r = ui
                    .scope(|ui| {
                        more_row(
                            ui,
                            "Programs on this computer",
                            "npm, yarn, pnpm, docker · 2 without asking · ports 80, 443, 5432",
                            Color32::WHITE,
                            &mut open,
                            |ui| {
                                ui.label("inside");
                            },
                        );
                    })
                    .response;
                taken = r.rect.width();
            });
            out.textures_delta.clear();
        }
        assert!(taken <= 300.0, "row took {taken}");
    }
}
