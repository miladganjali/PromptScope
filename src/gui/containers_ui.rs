//! Project containers, inside the Sandbox card: whether sandbox agents may manage the
//! project's Docker Compose stack, which compose files, the safety check of the
//! configuration and its approval, and which services the agent may run commands in.

use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, RichText};

use super::theme::{self, pal, primary_button};
use super::{App, code_box};
use crate::compose::{self, Report};
use crate::sandbox as sb;

enum Msg {
    Report(Result<Report, String>),
    /// Registering the MCP server with the agents in the sandbox: Ok(note) or Err(error).
    Registered(Result<String, String>),
}

pub(super) struct ContainersState {
    open: bool,
    report: Option<Result<Report, String>>,
    checking: bool,
    /// What the files field shows, kept while the user types.
    files_text: Option<String>,
    note: Option<(bool, String)>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl Default for ContainersState {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            open: false,
            report: None,
            checking: false,
            files_text: None,
            note: None,
            tx,
            rx,
        }
    }
}

impl App {
    /// Read and check the compose configuration again, on a thread.
    pub(super) fn containers_refresh(&mut self) {
        let Some(dir) = self.settings.project_dir.clone() else {
            return;
        };
        let pc = self.settings.containers();
        if !pc.enabled {
            return;
        }
        let c = &mut self.sandbox.containers;
        c.checking = true;
        let tx = c.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let r = compose::report(&dir, &pc).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Report(r));
            ctx.request_repaint();
        });
    }

    /// Offer the tools to the agents in a running sandbox, or take them away.
    pub(super) fn containers_register(&mut self, on: bool) {
        let tx = self.sandbox.containers.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let r = sb::register_mcp(on)
                .map(|_| {
                    if on {
                        "Agents in the sandbox now have the project-containers tools (start a new agent session to see them)."
                    } else {
                        "The project-containers tools were taken away from the agents in the sandbox."
                    }
                    .to_string()
                })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Registered(r));
            ctx.request_repaint();
        });
    }

    /// An agent used a tool: after `up` or `build` the approval state may be news.
    pub(super) fn sandbox_tool_called(&mut self, tool: &str) {
        if matches!(tool, "up" | "build") {
            self.sandbox.containers.open = true;
            self.containers_refresh();
        }
    }

    pub(super) fn drain_containers(&mut self) {
        while let Ok(m) = self.sandbox.containers.rx.try_recv() {
            let c = &mut self.sandbox.containers;
            match m {
                Msg::Report(r) => {
                    c.checking = false;
                    c.report = Some(r);
                }
                Msg::Registered(r) => {
                    c.note = Some(match r {
                        Ok(t) => (false, t),
                        Err(e) => (true, format!("Could not update the agents' settings: {e}")),
                    })
                }
            }
        }
    }

    fn containers_approve(&mut self) {
        let Some(dir) = self.settings.project_dir.clone() else {
            return;
        };
        let Some(Ok(report)) = &self.sandbox.containers.report else {
            return;
        };
        if let Err(e) = compose::save_approved(&dir, &report.config) {
            self.sandbox.containers.note =
                Some((true, format!("Could not save the approval: {e:#}")));
            return;
        }
        let mut pc = self.settings.containers();
        pc.approved = Some(report.hash.clone());
        self.settings.set_containers(pc);
        self.save();
        self.sandbox.containers.note = Some((
            false,
            "Approved. The agent can now start and rebuild the stack with this configuration."
                .into(),
        ));
        self.containers_refresh();
    }

    pub(super) fn containers_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        if self.settings.project_dir.is_none() {
            return;
        }
        let mut pc = self.settings.containers();
        let mut changed = false;
        let running = self.sandbox.running();
        ui.add_space(6.0);
        let header = egui::CollapsingHeader::new(
            RichText::new("🐳  Project containers (Docker Compose)").strong(),
        )
        .id_salt("project-containers")
        .open(Some(self.sandbox.containers.open))
        .show(ui, |ui| {
            ui.label(
                RichText::new(
                    "Let agents in the sandbox see, start, rebuild and read the logs of this project's \
                     compose stack. It runs on this computer's Docker, not inside the sandbox, and \
                     the agent gets no Docker access beyond these tools.",
                )
                .small()
                .color(p.muted),
            );
            let mut on = pc.enabled;
            if ui
                .checkbox(&mut on, "Let sandbox agents manage this project's containers")
                .on_hover_text("Adds a \"promptscope\" MCP server to the agents in the sandbox, with tools for this project's compose stack only.")
                .changed()
            {
                pc.enabled = on;
                changed = true;
                if running {
                    self.containers_register(on);
                }
                if on {
                    self.sandbox.containers.report = None;
                }
            }
            if !pc.enabled {
                return;
            }

            ui.horizontal(|ui| {
                ui.label(RichText::new("Compose files").small());
                let text = self
                    .sandbox
                    .containers
                    .files_text
                    .get_or_insert_with(|| pc.files.join(", "));
                let r = ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text("found automatically (compose.yaml, docker-compose.yml…)")
                        .desired_width(f32::INFINITY),
                );
                if r.lost_focus() {
                    let files: Vec<String> = text
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if files != pc.files {
                        pc.files = files;
                        changed = true;
                        self.sandbox.containers.report = None;
                    }
                }
            });
            let mut join = pc.join_network;
            if ui
                .checkbox(&mut join, "Put the sandbox on the stack's network")
                .on_hover_text("The agent reaches services by name (http://web:80, db:5432). The sandbox's internet still goes only through PromptScope.")
                .changed()
            {
                pc.join_network = join;
                changed = true;
            }
            let mut strict = pc.strict;
            if ui
                .checkbox(&mut strict, "Refuse risky settings")
                .on_hover_text("Never start or rebuild containers with the Docker socket, privileged mode, host namespaces or files outside the project folder, even when approved. Off: they are shown as risky and need your approval like any other setting.")
                .changed()
            {
                pc.strict = strict;
                changed = true;
            }

            ui.add_space(4.0);
            let checking = self.sandbox.containers.checking;
            if ui
                .add_enabled(!checking, egui::Button::new(if checking { "Checking…" } else { "Check compose file" }))
                .on_hover_text("Read the compose configuration, check it and compare it with what you approved")
                .clicked()
            {
                self.sandbox.containers.report = None;
            }
            match &self.sandbox.containers.report {
                None => {}
                Some(Err(e)) => theme::note(ui, e, p.error, p.error),
                Some(Ok(r)) => {
                    let r = r.clone();
                    ui.label(
                        RichText::new(format!(
                            "Project `{}`: {} service{} ({})",
                            r.name,
                            r.services.len(),
                            if r.services.len() == 1 { "" } else { "s" },
                            r.services.join(", ")
                        ))
                        .small(),
                    );
                    for risky in &r.checked.risky {
                        if pc.strict {
                            theme::note(ui, &format!("Refused: {risky}"), p.error, p.error);
                        } else {
                            theme::note(ui, &format!("Risky: {risky}"), p.warn, p.text);
                        }
                    }
                    if !pc.strict && !r.checked.risky.is_empty() {
                        ui.label(
                            RichText::new("Risky settings give these containers power over this computer, and so does code the agent writes that runs in them. Approving lets the agent start them.")
                                .small()
                                .color(p.muted),
                        );
                    }
                    for w in &r.checked.warnings {
                        theme::note(ui, w, p.warn, p.text);
                    }
                    if pc.strict && !r.checked.risky.is_empty() {
                        theme::note(
                            ui,
                            "The agent cannot start or rebuild this stack until these settings are removed from the compose file, or \"Refuse risky settings\" is turned off.",
                            p.error,
                            p.text,
                        );
                    } else if r.approved {
                        theme::note(ui, "✓ Approved: the agent can start and rebuild this stack.", p.success, p.text);
                    } else {
                        let what = if r.changes.is_empty() {
                            "Not approved yet: the agent can read status and logs and restart services, but not start or rebuild the stack."
                        } else {
                            "Changed since you approved it. The agent cannot start or rebuild the stack until you approve the changes:"
                        };
                        theme::note(ui, what, p.warn, p.text);
                        if !r.changes.is_empty() {
                            code_box(ui, &r.changes.join("\n"), "compose-changes");
                        }
                        if ui
                            .add(primary_button(&p, "Approve this configuration"))
                            .on_hover_text("Lets the agent run `up` and `build` with exactly this configuration. Any later change needs a new approval.")
                            .clicked()
                        {
                            self.containers_approve();
                            pc = self.settings.containers();
                        }
                    }
                    ui.add_space(2.0);
                    ui.label(RichText::new("Allow commands in (exec)").small().strong());
                    ui.horizontal_wrapped(|ui| {
                        for s in &r.services {
                            let mut allowed = pc.exec_services.contains(s);
                            if ui
                                .checkbox(&mut allowed, s)
                                .on_hover_text("The agent may run shell commands inside this service's container. Containers may reach the internet directly, without PromptScope.")
                                .changed()
                            {
                                if allowed {
                                    pc.exec_services.push(s.clone());
                                } else {
                                    pc.exec_services.retain(|x| x != s);
                                }
                                changed = true;
                            }
                        }
                    });
                }
            }
            if let Some((is_err, msg)) = &self.sandbox.containers.note {
                if *is_err {
                    theme::note(ui, msg, p.error, p.error);
                } else {
                    theme::note(ui, msg, p.accent, p.text);
                }
            }
        });
        if header.header_response.clicked() {
            self.sandbox.containers.open = !self.sandbox.containers.open;
        }
        if changed {
            self.settings.set_containers(pc);
            self.save();
        }
        if self.sandbox.containers.open
            && self.settings.containers().enabled
            && self.sandbox.containers.report.is_none()
            && !self.sandbox.containers.checking
        {
            self.containers_refresh();
        }
    }
}
