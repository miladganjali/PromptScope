//! The Usage tab's charts, drawn with the painter: cost (or tokens) over time stacked by
//! project, and totals per model.

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, pos2, vec2};

use super::theme::{self, pal};
use crate::usage::{Chart, Step, count, money};

/// Categorical colours for the projects, in this fixed order (checked for colour-blind
/// separation on each theme's surface). "Other" is neutral.
const DARK: [Color32; 4] = [
    Color32::from_rgb(0x33, 0x8c, 0xed),
    Color32::from_rgb(0xe7, 0x66, 0x24),
    Color32::from_rgb(0x00, 0xa8, 0x88),
    Color32::from_rgb(0xd2, 0x8e, 0x05),
];
const LIGHT: [Color32; 4] = [
    Color32::from_rgb(0x25, 0x7d, 0xe0),
    Color32::from_rgb(0xf4, 0x72, 0x30),
    Color32::from_rgb(0x00, 0xb8, 0x94),
    Color32::from_rgb(0xf2, 0xa6, 0x00),
];

/// The colour of chart series `i` (`i == chart.series.len()` is "Other").
pub(super) fn series_color(ui: &egui::Ui, i: usize) -> Color32 {
    let set = if ui.visuals().dark_mode { DARK } else { LIGHT };
    set.get(i).copied().unwrap_or_else(|| {
        let p = pal(ui);
        theme::mix(p.surface, p.muted, 0.75)
    })
}

/// A project's short name: its folder's last part.
pub(super) fn short_project(p: &Option<String>) -> String {
    match p {
        Some(path) => std::path::Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.clone()),
        None => "Not recorded".into(),
    }
}

/// 1, 2, 2.5 or 5 × 10ⁿ: a round step that splits `max` into about three gridlines.
fn nice_step(max: f64) -> f64 {
    let raw = (max / 3.0).max(f64::MIN_POSITIVE);
    let mag = 10f64.powf(raw.log10().floor());
    [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw)
        .unwrap_or(10.0 * mag)
}

fn value_text(v: f64, tokens: bool) -> String {
    if tokens {
        count(v.round() as u64)
    } else {
        money(v)
    }
}

/// The over-time chart and its legend. `tokens` picks the measure.
pub(super) fn time_chart(ui: &mut egui::Ui, chart: &Chart, tokens: bool) {
    let p = pal(ui);
    let lanes = chart.series.len() + chart.other as usize;
    let value = |b: &crate::usage::Bucket, lane: usize| -> f64 {
        if tokens {
            b.tokens[lane] as f64
        } else {
            b.cost[lane]
        }
    };

    // Legend: one entry per colour, with the period's total, so the numbers are readable
    // without telling colours apart.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        for lane in 0..lanes {
            let total: f64 = chart.buckets.iter().map(|b| value(b, lane)).sum();
            let (name, full) = match chart.series.get(lane) {
                Some(s) => (
                    short_project(s),
                    s.clone().unwrap_or_else(|| "Project not recorded".into()),
                ),
                None => ("Other".to_string(), "Every other project".to_string()),
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().rect_filled(r, 3, series_color(ui, lane));
                ui.label(RichText::new(name).color(p.text))
                    .on_hover_text(full);
                ui.label(RichText::new(value_text(total, tokens)).color(p.muted));
            });
        }
    });
    ui.add_space(4.0);

    let height = 170.0;
    let (rect, resp) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let small = egui::TextStyle::Small.resolve(ui.style());
    let gutter = 58.0;
    let plot = egui::Rect::from_min_max(
        pos2(rect.left() + gutter, rect.top() + 6.0),
        pos2(rect.right() - 4.0, rect.bottom() - 20.0),
    );
    let totals: Vec<f64> = chart
        .buckets
        .iter()
        .map(|b| (0..lanes).map(|l| value(b, l)).sum())
        .collect();
    let max = totals.iter().copied().fold(0.0, f64::max);
    if max <= 0.0 {
        painter.text(
            plot.center(),
            egui::Align2::CENTER_CENTER,
            "No calls in this period",
            small,
            p.muted,
        );
        return;
    }
    let step = nice_step(max);
    let top = (max / step).ceil() * step;
    let y_of = |v: f64| plot.bottom() - (v / top) as f32 * plot.height();

    // Recessive grid and y labels.
    let mut v = 0.0;
    while v <= top + step * 0.01 {
        let y = y_of(v);
        let color = if v == 0.0 {
            p.border
        } else {
            theme::mix(p.surface, p.border, 0.6)
        };
        painter.hline(plot.x_range(), y, Stroke::new(1.0, color));
        painter.text(
            pos2(plot.left() - 8.0, y),
            egui::Align2::RIGHT_CENTER,
            value_text(v, tokens),
            small.clone(),
            p.muted,
        );
        v += step;
    }

    let n = chart.buckets.len().max(1);
    let slot = plot.width() / n as f32;
    let bar_w = (slot * 0.7).clamp(1.0, 26.0);
    let hovered = resp
        .hover_pos()
        .filter(|h| plot.x_range().contains(h.x))
        .map(|h| (((h.x - plot.left()) / slot) as usize).min(n - 1));
    if let Some(i) = hovered {
        let col = egui::Rect::from_min_max(
            pos2(plot.left() + slot * i as f32, plot.top()),
            pos2(plot.left() + slot * (i + 1) as f32, plot.bottom()),
        );
        painter.rect_filled(col, 3, theme::mix(p.surface, p.text, 0.06));
    }
    for (i, b) in chart.buckets.iter().enumerate() {
        let cx = plot.left() + slot * (i as f32 + 0.5);
        let mut base = 0.0;
        let last = (0..lanes).rev().find(|&l| value(b, l) > 0.0);
        for lane in 0..lanes {
            let v = value(b, lane);
            if v <= 0.0 {
                continue;
            }
            let (y0, y1) = (y_of(base), y_of(base + v));
            base += v;
            // A 2 px gap of surface between stacked segments; the top end is rounded.
            let r = egui::Rect::from_min_max(
                pos2(cx - bar_w / 2.0, y1),
                pos2(
                    cx + bar_w / 2.0,
                    (y0 - if base > v { 2.0 } else { 0.0 }).max(y1 + 1.0),
                ),
            );
            let radius = if Some(lane) == last && bar_w >= 6.0 {
                CornerRadius {
                    nw: 3,
                    ne: 3,
                    sw: 0,
                    se: 0,
                }
            } else {
                CornerRadius::ZERO
            };
            painter.rect_filled(r, radius, series_color(ui, lane));
        }
    }

    // A few dates along the bottom: the first, the last and one between.
    let fmt = |b: &crate::usage::Bucket| match chart.step {
        Step::Hour => b.start.format("%H:%M").to_string(),
        Step::Day | Step::Week => b.start.format("%b %d").to_string(),
    };
    let mut marks = vec![0, n - 1];
    if n > 4 {
        marks.insert(1, n / 2);
    }
    marks.dedup();
    for (k, &i) in marks.iter().enumerate() {
        let x = plot.left() + slot * (i as f32 + 0.5);
        let align = match k {
            0 if marks.len() > 1 => egui::Align2::LEFT_TOP,
            _ if k == marks.len() - 1 && marks.len() > 1 => egui::Align2::RIGHT_TOP,
            _ => egui::Align2::CENTER_TOP,
        };
        let x = match align {
            egui::Align2::LEFT_TOP => (x - slot / 2.0).max(plot.left()),
            egui::Align2::RIGHT_TOP => (x + slot / 2.0).min(plot.right()),
            _ => x,
        };
        painter.text(
            pos2(x, plot.bottom() + 5.0),
            align,
            fmt(&chart.buckets[i]),
            small.clone(),
            p.muted,
        );
    }

    if let Some(i) = hovered {
        let b = &chart.buckets[i];
        let when = match chart.step {
            Step::Hour => format!(
                "{} – {}",
                b.start.format("%b %d %H:%M"),
                (b.start + chrono::Duration::hours(1)).format("%H:%M")
            ),
            Step::Day => b.start.format("%A %b %d").to_string(),
            Step::Week => format!("Week of {}", b.start.format("%b %d")),
        };
        resp.on_hover_ui_at_pointer(|ui| {
            ui.label(RichText::new(when).strong());
            egui::Grid::new("chart-tip")
                .num_columns(2)
                .spacing([12.0, 2.0])
                .show(ui, |ui| {
                    for lane in 0..lanes {
                        let v = value(b, lane);
                        if v <= 0.0 {
                            continue;
                        }
                        let name = chart
                            .series
                            .get(lane)
                            .map(short_project)
                            .unwrap_or_else(|| "Other".into());
                        ui.horizontal(|ui| {
                            let (r, _) =
                                ui.allocate_exact_size(vec2(9.0, 9.0), egui::Sense::hover());
                            ui.painter().rect_filled(r, 2, series_color(ui, lane));
                            ui.label(name);
                        });
                        ui.label(value_text(v, tokens));
                        ui.end_row();
                    }
                    ui.label(RichText::new("Total").strong());
                    ui.label(RichText::new(value_text(totals[i], tokens)).strong());
                    ui.end_row();
                });
        });
    }
}

/// Totals per model as horizontal bars, the most expensive first.
pub(super) fn model_chart(ui: &mut egui::Ui, chart: &Chart, tokens: bool) {
    let p = pal(ui);
    let value = |m: &crate::usage::ModelUsage| -> f64 {
        if tokens {
            m.tokens as f64
        } else {
            m.cost.unwrap_or(0.0)
        }
    };
    let mut models: Vec<&crate::usage::ModelUsage> = chart.models.iter().collect();
    models.sort_by(|a, b| value(b).total_cmp(&value(a)));
    let max = models.iter().map(|m| value(m)).fold(0.0, f64::max);
    let body = egui::TextStyle::Body.resolve(ui.style());
    let shown = 6;
    for m in models.iter().take(shown) {
        let (rect, resp) =
            ui.allocate_exact_size(vec2(ui.available_width(), 24.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let name_w = (rect.width() * 0.42).min(190.0);
        let value_w = 64.0;
        painter.text(
            pos2(rect.left(), rect.center().y),
            egui::Align2::LEFT_CENTER,
            super::usage_ui::short_model(&m.model),
            body.clone(),
            p.text,
        );
        let track = egui::Rect::from_min_max(
            pos2(rect.left() + name_w, rect.center().y - 5.0),
            pos2(rect.right() - value_w, rect.center().y + 5.0),
        );
        let v = value(m);
        if max > 0.0 && v > 0.0 {
            let w = (v / max) as f32 * track.width();
            let bar = egui::Rect::from_min_size(track.min, vec2(w.max(2.0), track.height()));
            painter.rect_filled(
                bar,
                CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: 3,
                    se: 3,
                },
                p.slate,
            );
        }
        let text = if !tokens && m.cost.is_none() {
            "–".to_string()
        } else {
            value_text(v, tokens)
        };
        painter.text(
            pos2(rect.right(), rect.center().y),
            egui::Align2::RIGHT_CENTER,
            text,
            body.clone(),
            p.text,
        );
        resp.on_hover_text(format!(
            "{}\n{} calls · {} tokens · {}",
            m.model,
            m.calls,
            count(m.tokens),
            m.cost.map(money).unwrap_or_else(|| "no price".into())
        ));
    }
    if models.len() > shown {
        ui.label(
            RichText::new(format!("and {} more", models.len() - shown))
                .small()
                .color(p.muted),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_round() {
        assert_eq!(nice_step(9.0), 5.0);
        assert_eq!(nice_step(0.93), 0.5);
        assert_eq!(nice_step(6.0), 2.0);
        assert_eq!(nice_step(12_000_000.0), 5_000_000.0);
    }
}
