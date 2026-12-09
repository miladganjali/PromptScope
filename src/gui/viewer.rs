//! The capture viewer: everything the agent sent and what the model replied, in sections.

use eframe::egui::{self, CollapsingHeader, RichText};
use serde_json::Value;

use super::Viewer;
use super::theme::{self, badge, pal};
use crate::launch::open_path;
use crate::render::{Part, redact_headers};

fn text(ui: &mut egui::Ui, s: &str) {
    let mut t = s;
    ui.add(
        egui::TextEdit::multiline(&mut t)
            .code_editor()
            .desired_rows(1)
            .desired_width(f32::INFINITY),
    );
}

fn json(ui: &mut egui::Ui, v: &Value) {
    text(ui, &serde_json::to_string_pretty(v).unwrap_or_default());
}

fn part(ui: &mut egui::Ui, p: &Part) {
    match p {
        Part::Text(t) => text(ui, t),
        Part::Thinking(t) => {
            ui.label(RichText::new("💭 Thinking").italics().weak());
            text(ui, t);
        }
        Part::ToolCall { name, id, input } => {
            let id = id.as_ref().map(|i| format!("  ({i})")).unwrap_or_default();
            let p = pal(ui);
            ui.label(
                RichText::new(format!("⚙ Tool call  {name}{id}"))
                    .strong()
                    .color(p.accent),
            );
            match input {
                Value::String(s) => text(ui, s),
                other => json(ui, other),
            }
        }
        Part::ToolResult {
            id,
            name,
            output,
            is_error,
        } => {
            let name = name.as_ref().map(|n| format!("  {n}")).unwrap_or_default();
            let id = id
                .as_ref()
                .map(|i| format!("  (for {i})"))
                .unwrap_or_default();
            let label = RichText::new(format!(
                "Tool result{name}{id}{}",
                if *is_error { "  — error" } else { "" }
            ))
            .strong();
            let p = pal(ui);
            ui.label(label.color(if *is_error { p.error } else { p.teal }));
            text(ui, output);
        }
        Part::Other { label, value } => {
            ui.label(RichText::new(label).strong());
            json(ui, value);
        }
    }
}

fn preview(parts: &[Part]) -> String {
    let s = parts
        .iter()
        .map(|p| match p {
            Part::Text(t) | Part::Thinking(t) => t.clone(),
            Part::ToolCall { name, .. } => format!("[tool call {name}]"),
            Part::ToolResult { .. } => "[tool result]".into(),
            Part::Other { label, .. } => format!("[{label}]"),
        })
        .collect::<Vec<_>>()
        .join(" ");
    let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > 90 {
        format!("{}…", one_line.chars().take(90).collect::<String>())
    } else {
        one_line
    }
}

/// Draw the viewer. Returns an error message to show, if any.
pub(super) fn show(ui: &mut egui::Ui, v: &Viewer) -> Option<String> {
    let m = &v.meta;
    let p = pal(ui);
    let mut err = None;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(m.model.as_deref().unwrap_or("unknown model"))
                .size(20.0)
                .strong()
                .color(p.strong),
        );
        ui.add_space(4.0);
        badge(ui, m.status.to_string(), theme::status_color(&p, m.status));
        badge(ui, format!("{} ms", m.duration_ms), p.slate);
        badge(ui, m.format.as_str(), p.teal);
        if let (Some(i), Some(o)) = (m.input_tokens, m.output_tokens) {
            badge(ui, format!("{i} in → {o} out"), p.accent);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("📄 Open .md file").clicked()
                && let Err(e) = open_path(&m.md_path(&v.log_dir))
            {
                err = Some(format!("{e:#}"));
            }
        });
    });
    egui::Frame::new()
        .fill(p.code_bg)
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(
                RichText::new(format!("{} {}  ·  {}", m.method, m.url, m.base))
                    .monospace()
                    .small()
                    .color(p.muted),
            );
        });
    ui.add_space(4.0);
    ui.separator();

    let n = match &v.data {
        Ok(n) => n,
        Err(e) => {
            ui.label(
                RichText::new(format!("Could not read this capture: {e}"))
                    .color(ui.visuals().error_fg_color),
            );
            return err;
        }
    };

    egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt(&m.base).show(ui, |ui| {
        let sys_title = match &n.system {
            Some(s) => format!("System prompt  ({} characters)", s.chars().count()),
            None => "System prompt  (none)".into(),
        };
        let h = |s: String| RichText::new(s).strong();
        CollapsingHeader::new(h(sys_title)).id_salt("system").show(ui, |ui| match &n.system {
            Some(s) => text(ui, s),
            None => {
                ui.label("No separate system prompt in this request.");
            }
        });

        CollapsingHeader::new(h(format!("Tools  ({})", n.tools.len()))).id_salt("tools").show(ui, |ui| {
            for (i, t) in n.tools.iter().enumerate() {
                let kind = t.kind.as_ref().filter(|k| *k != "function").map(|k| format!("  ({k})")).unwrap_or_default();
                CollapsingHeader::new(format!("{}. {}{kind}", i + 1, t.name)).id_salt(("tool", i)).show(ui, |ui| {
                    if let Some(d) = &t.description {
                        text(ui, d);
                    }
                    if let Some(s) = &t.schema {
                        ui.label(RichText::new("Input schema").small().weak());
                        json(ui, s);
                    }
                });
            }
        });

        CollapsingHeader::new(h(format!("Messages  ({})", n.messages.len()))).id_salt("messages").show(ui, |ui| {
            ui.label(RichText::new("The agent re-sends the whole conversation on every call.").small().weak());
            for (i, msg) in n.messages.iter().enumerate() {
                let title = RichText::new(format!("{}. {}  —  {}", i + 1, msg.role, preview(&msg.parts))).color(theme::role_color(&p, &msg.role));
                CollapsingHeader::new(title).id_salt(("msg", i)).show(ui, |ui| {
                    for p in &msg.parts {
                        part(ui, p);
                    }
                });
            }
        });

        CollapsingHeader::new(RichText::new("Response").strong().color(p.accent)).id_salt("response").default_open(true).show(ui, |ui| {
            let r = &n.response;
            if let Some(e) = &r.error {
                ui.label(RichText::new("Error").strong().color(p.error));
                json(ui, e);
            }
            if r.parts.is_empty() && r.error.is_none() {
                ui.label("Could not read a model reply from the response; see the .response.txt file.");
            }
            for p in &r.parts {
                part(ui, p);
            }
            if let Some(s) = &r.stop_reason {
                ui.label(format!("Stop reason: {s}"));
            }
            if let Some(u) = &r.usage {
                CollapsingHeader::new("Usage").id_salt("usage").show(ui, |ui| json(ui, u));
            }
        });

        CollapsingHeader::new(h("Other request parameters".into())).id_salt("params").show(ui, |ui| json(ui, &n.params));

        CollapsingHeader::new(h("Request headers".into())).id_salt("headers").show(ui, |ui| {
            ui.label(RichText::new("Secrets are shown as [redacted].").small().weak());
            egui::Grid::new("headers").striped(true).num_columns(2).show(ui, |ui| {
                for (k, val) in redact_headers(&m.request_headers) {
                    ui.label(RichText::new(k).monospace().color(p.accent));
                    ui.label(RichText::new(val).monospace());
                    ui.end_row();
                }
            });
        });
    });
    err
}
