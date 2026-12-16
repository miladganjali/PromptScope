//! The PromptScope look: navy surfaces with cyan/teal accents, matching the docs site and icon.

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
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = r8;
    v.extreme_bg_color = p.code_bg;
    v.faint_bg_color = mix(p.surface, p.accent, 0.035);
    v.code.bg_color = p.code_bg;
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.error;
    v.weak_text_color = Some(p.muted);
    v.selection.bg_fill = mix(p.surface, p.accent, if dark { 0.28 } else { 0.18 });
    v.selection.stroke = Stroke::new(1.0, p.strong);
    v.interact_cursor = Some(CursorIcon::PointingHand);
    v.slider_trailing_fill = true;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    w.noninteractive.corner_radius = r8;

    w.inactive.bg_fill = p.raised;
    w.inactive.weak_bg_fill = p.raised;
    w.inactive.bg_stroke = Stroke::new(1.0, p.border);
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.inactive.corner_radius = r8;

    let hover = mix(p.raised, p.accent, 0.12);
    w.hovered.bg_fill = hover;
    w.hovered.weak_bg_fill = hover;
    w.hovered.bg_stroke = Stroke::new(1.0, p.accent);
    w.hovered.fg_stroke = Stroke::new(1.5, p.strong);
    w.hovered.corner_radius = r8;
    w.hovered.expansion = 0.0;

    let press = mix(p.raised, p.accent, 0.24);
    w.active.bg_fill = press;
    w.active.weak_bg_fill = press;
    w.active.bg_stroke = Stroke::new(1.0, p.accent);
    w.active.fg_stroke = Stroke::new(2.0, p.strong);
    w.active.corner_radius = r8;

    w.open.bg_fill = p.surface;
    w.open.weak_bg_fill = hover;
    w.open.bg_stroke = Stroke::new(1.0, p.accent);
    w.open.fg_stroke = Stroke::new(1.0, p.strong);
    w.open.corner_radius = r8;

    let mut s = Style {
        visuals: v,
        ..Style::default()
    };
    s.spacing.item_spacing = vec2(8.0, 7.0);
    s.spacing.button_padding = vec2(10.0, 4.0);
    s.spacing.interact_size.y = 24.0;
    s.spacing.menu_margin = Margin::same(8);
    s.text_styles = [
        (
            TextStyle::Heading,
            FontId::new(20.0, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
        (
            TextStyle::Button,
            FontId::new(14.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        ),
        (
            TextStyle::Small,
            FontId::new(11.5, FontFamily::Proportional),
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
        .corner_radius(10)
        .inner_margin(14)
}

/// Small uppercase accent label above a group, like the docs sidebar headings.
pub fn section_title(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    ui.label(
        RichText::new(text.to_uppercase())
            .size(12.0)
            .strong()
            .color(p.accent),
    );
}

/// A numbered step heading: a small circle with the number (a tick once `done`), then the
/// title.
pub fn step(ui: &mut Ui, n: u32, title: &str, done: bool) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        let d = 20.0;
        let (rect, _) = ui.allocate_exact_size(vec2(d, d), egui::Sense::hover());
        let (fill, fg) = if done {
            (p.success, p.on_accent)
        } else {
            (mix(p.surface, p.accent, 0.22), p.accent)
        };
        ui.painter().circle_filled(rect.center(), d / 2.0, fill);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            if done {
                "✓".to_string()
            } else {
                n.to_string()
            },
            FontId::new(12.0, FontFamily::Proportional),
            fg,
        );
        ui.label(RichText::new(title).strong().color(p.strong));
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
                    let r = ui.add(b.corner_radius(7).min_size(vec2(min_width, 26.0)));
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
                                ui.label(RichText::new(title).strong().size(14.0).color(p.strong));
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
    Button::new(RichText::new(text.to_owned()).strong().color(p.on_accent))
        .fill(p.accent)
        .stroke(Stroke::NONE)
        .corner_radius(8)
}

/// A destructive or stopping action: red outline.
pub fn danger_button(p: &Palette, text: &str) -> Button<'static> {
    Button::new(RichText::new(text.to_owned()).strong().color(p.error))
        .fill(mix(p.surface, p.error, 0.10))
        .stroke(Stroke::new(1.0, p.error))
        .corner_radius(8)
}

/// A small rounded pill with a tinted fill.
pub fn badge(ui: &mut Ui, text: impl Into<String>, color: Color32) -> egui::Response {
    let p = pal(ui);
    Frame::new()
        .fill(mix(p.surface, color, 0.16))
        .stroke(Stroke::new(1.0, mix(p.surface, color, 0.35)))
        .corner_radius(9)
        .inner_margin(Margin::symmetric(7, 1))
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
                        (false, "Full desktop".into(), "a line long enough to wrap onto a second line here".into()),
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
