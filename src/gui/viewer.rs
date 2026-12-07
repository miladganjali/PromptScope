//! The capture viewer: everything the agent sent and what the model replied, in sections.

use eframe::egui::{self, CollapsingHeader, RichText};
use serde_json::Value;

use super::Viewer;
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
            ui.label(RichText::new("Thinking").italics());
            text(ui, t);
        }
        Part::ToolCall { name, id, input } => {
            let id = id.as_ref().map(|i| format!("  ({i})")).unwrap_or_default();
            ui.label(RichText::new(format!("Tool call  {name}{id}")).strong());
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
            ui.label(if *is_error {
                label.color(ui.visuals().error_fg_color)
            } else {
                label
            });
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
    let mut err = None;
    ui.horizontal(|ui| {
        ui.heading(m.model.as_deref().unwrap_or("unknown model"));
        ui.label(format!(
            "· {} · {} ms · {}",
            m.status,
            m.duration_ms,
            m.format.as_str()
        ));
        if let (Some(i), Some(o)) = (m.input_tokens, m.output_tokens) {
            ui.label(format!("· {i} tokens in / {o} out"));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Open .md file").clicked()
                && let Err(e) = open_path(&m.md_path(&v.log_dir))
            {
                err = Some(format!("{e:#}"));
            }
        });
    });
    ui.label(
        RichText::new(format!("{} {}  ·  {}", m.method, m.url, m.base))
            .monospace()
            .small()
            .weak(),
    );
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
        CollapsingHeader::new(sys_title).id_salt("system").show(ui, |ui| match &n.system {
            Some(s) => text(ui, s),
            None => {
                ui.label("No separate system prompt in this request.");
            }
        });

        CollapsingHeader::new(format!("Tools  ({})", n.tools.len())).id_salt("tools").show(ui, |ui| {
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

        CollapsingHeader::new(format!("Messages  ({})", n.messages.len())).id_salt("messages").show(ui, |ui| {
            ui.label(RichText::new("The agent re-sends the whole conversation on every call.").small().weak());
            for (i, msg) in n.messages.iter().enumerate() {
                CollapsingHeader::new(format!("{}. {}  —  {}", i + 1, msg.role, preview(&msg.parts))).id_salt(("msg", i)).show(ui, |ui| {
                    for p in &msg.parts {
                        part(ui, p);
                    }
                });
            }
        });

        CollapsingHeader::new("Response").id_salt("response").default_open(true).show(ui, |ui| {
            let r = &n.response;
            if let Some(e) = &r.error {
                ui.label(RichText::new("Error").strong().color(ui.visuals().error_fg_color));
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

        CollapsingHeader::new("Other request parameters").id_salt("params").show(ui, |ui| json(ui, &n.params));

        CollapsingHeader::new("Request headers").id_salt("headers").show(ui, |ui| {
            ui.label(RichText::new("Secrets are shown as [redacted].").small().weak());
            egui::Grid::new("headers").striped(true).num_columns(2).show(ui, |ui| {
                for (k, val) in redact_headers(&m.request_headers) {
                    ui.label(RichText::new(k).monospace());
                    ui.label(RichText::new(val).monospace());
                    ui.end_row();
                }
            });
        });
    });
    err
}
