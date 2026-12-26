//! Project containers, a card below the sandbox steps: whether sandbox agents may manage the
//! project's Docker Compose stack, which compose files, the safety check of the
//! configuration and its approval, and which services the agent may run commands in.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, RichText};

use super::theme::{self, pal, primary_button};
use super::{App, code_box};
use crate::compose::{self, Report};
use crate::sandbox as sb;

enum Msg {
    /// For the project in this folder.
    Report(PathBuf, Box<Result<Report, String>>),
    /// Registering the MCP server with the agents in the sandbox: Ok(note) or Err(error).
    /// `true` when the change was made under "Programs on this computer".
    Registered(bool, Result<String, String>),
}

pub(super) struct ContainersState {
    open: bool,
    pub(super) report: Option<Result<Report, String>>,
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

impl ContainersState {
    /// Another project is shown: read its compose file when it is needed.
    pub(super) fn project_changed(&mut self) {
        self.report = None;
        self.checking = false;
        self.files_text = None;
        self.note = None;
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
            let _ = tx.send(Msg::Report(dir, Box::new(r)));
            ctx.request_repaint();
        });
    }

    /// Offer the tools to the agents in a running sandbox, or take them away: `pc` is what
    /// the project shown will have. Call it before that is saved, to compare with what the
    /// agents had. `host`: the change was made under "Programs on this computer".
    pub(super) fn containers_register(&mut self, pc: compose::ProjectContainers, host: bool) {
        let tx = self.sandbox.containers.tx.clone();
        let ctx = self.ctx.clone();
        let accounts = self.settings.accounts.clone();
        let plugins = self.settings.plugins.clone();
        let mut projects = self.settings.with_containers(self.sandbox.projects());
        let before = sb::own_servers(&projects);
        if let Some(shown) = self.shown_in_sandbox() {
            for (p, x) in &mut projects {
                if p.path == shown.path {
                    *x = pc.clone();
                }
            }
        }
        std::thread::spawn(move || {
            let now = sb::own_servers(&projects);
            let r = sb::configure_agents(&projects, &plugins, &accounts)
                .map(|_| {
                    if !now.promptscope {
                        "The PromptScope tools were taken away from the agents in the sandbox."
                    } else if now.need_new_session(before) {
                        "Agents get new tools for this, which they load when they start: start a new agent session (claude --continue keeps the conversation)."
                    } else {
                        "Applied. Running agents, and the Chrome they have open, can use the change now. No restart needed."
                    }
                    .to_string()
                })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Registered(host, r));
            ctx.request_repaint();
        });
    }

    /// An agent used a tool: after `up` or `build` the approval state may be news.
    pub(super) fn sandbox_tool_called(&mut self, tool: &str, project: Option<&str>) {
        let shown = self
            .settings
            .project_dir
            .as_ref()
            .is_some_and(|d| project == Some(d.display().to_string().as_str()));
        if shown && matches!(tool, "up" | "build") {
            self.sandbox.containers.open = true;
            self.containers_refresh();
        }
    }

    pub(super) fn drain_containers(&mut self) {
        while let Ok(m) = self.sandbox.containers.rx.try_recv() {
            let c = &mut self.sandbox.containers;
            match m {
                // The answer for a project shown before.
                Msg::Report(dir, _) if self.settings.project_dir.as_ref() != Some(&dir) => {}
                Msg::Report(_, r) => {
                    c.checking = false;
                    c.report = Some(*r);
                }
                Msg::Registered(host, r) => {
                    let note = Some(match r {
                        Ok(t) => (false, t),
                        Err(e) => (true, format!("Could not update the agents' settings: {e}")),
                    });
                    if host {
                        self.host.applied = note;
                    } else {
                        c.note = note;
                    }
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

    /// One line on the state of the project's containers, for the collapsed card.
    fn containers_summary(&self) -> (String, egui::Color32) {
        let p = if self.settings.dark {
            theme::DARK
        } else {
            theme::LIGHT
        };
        let pc = self.settings.containers();
        let c = &self.sandbox.containers;
        if !pc.enabled {
            return ("Off".into(), p.muted);
        }
        if c.checking {
            return ("Checking…".into(), p.muted);
        }
        match &c.report {
            None => ("On".into(), p.muted),
            Some(Err(_)) => ("Can't read the compose file".into(), p.error),
            Some(Ok(r)) => {
                let n = r.services.len();
                let mut parts = vec![format!("{n} service{}", if n == 1 { "" } else { "s" })];
                if !r.checked.risky.is_empty() {
                    parts.push(format!("{} risky", r.checked.risky.len()));
                }
                let refused = pc.strict && !r.checked.risky.is_empty();
                let (state, color) = if refused {
                    ("refused", p.error)
                } else if r.approved {
                    ("approved", p.success)
                } else {
                    ("needs approval", p.warn)
                };
                parts.push(state.into());
                (parts.join(" · "), color)
            }
        }
    }

    pub(super) fn containers_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        if self.settings.project_dir.is_none() {
            let mut open = false;
            theme::more_row(
                ui,
                "Project containers",
                "Choose a project folder first",
                p.muted,
                &mut open,
                |_| {},
            );
            return;
        }
        let mut pc = self.settings.containers();
        let mut changed = false;
        let running = self.shown_in_sandbox().is_some();
        let (summary, color) = self.containers_summary();
        let mut open = self.sandbox.containers.open;
        theme::more_row(ui, "Project containers", &summary, color, &mut open, |ui| {
            let mut on = pc.enabled;
            if ui
                .checkbox(&mut on, "Let sandbox agents manage this project's containers")
                .on_hover_text("Adds a \"promptscope\" MCP server to the agents in the sandbox, with tools for this project's compose stack only. The stack runs on this computer's Docker, not inside the sandbox.")
                .changed()
            {
                pc.enabled = on;
                changed = true;
                if running {
                    // The server stays while programs on this computer are allowed.
                    self.containers_register(pc.clone(), false);
                }
                if on {
                    self.sandbox.containers.report = None;
                }
            }
            if !pc.enabled {
                ui.label(
                    RichText::new(
                        "Agents could then start, rebuild and read the logs of this project's compose \
                         stack. Nothing else in Docker.",
                    )
                    .small()
                    .color(p.muted),
                );
                return;
            }
            ui.add_space(4.0);

            let checking = self.sandbox.containers.checking;
            match self.sandbox.containers.report.clone() {
                None => {
                    ui.label(
                        RichText::new("Checking the compose file…")
                            .small()
                            .color(p.muted),
                    );
                }
                Some(Err(e)) => {
                    theme::note(ui, &e, p.error, p.error);
                    if ui
                        .add_enabled(!checking, egui::Button::new("Check again"))
                        .clicked()
                    {
                        self.sandbox.containers.report = None;
                    }
                }
                Some(Ok(r)) => {
                    // What it is, and a way to read it again.
                    ui.horizontal(|ui| {
                        let n = r.services.len();
                        ui.label(
                            RichText::new(format!(
                                "Project `{}` · {n} service{}",
                                r.name,
                                if n == 1 { "" } else { "s" }
                            ))
                            .strong(),
                        )
                        .on_hover_text(r.services.join(", "));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(!checking, egui::Button::new("Check again").small())
                                .on_hover_text("Read the compose file again and compare it with what you approved")
                                .clicked()
                            {
                                self.sandbox.containers.report = None;
                            }
                        });
                    });

                    // Profiles: services with one are left out unless it is chosen.
                    if !r.profiles.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Profiles:").color(p.muted))
                                .on_hover_text("Compose leaves out services that have a profile, unless that profile is turned on. Choose the ones the agent should use. A change needs a new approval.");
                            for name in &r.profiles {
                                let mut on = pc.profiles.contains(name);
                                if ui.checkbox(&mut on, name).changed() {
                                    pc.profiles.retain(|x| x != name);
                                    if on {
                                        pc.profiles.push(name.clone());
                                    }
                                    changed = true;
                                    self.sandbox.containers.report = None;
                                }
                            }
                        });
                    }

                    // Whether the agent may start it: the one thing to act on.
                    let refused = pc.strict && !r.checked.risky.is_empty();
                    if refused {
                        theme::note(
                            ui,
                            "Refused: the agent can't start or rebuild this stack while it has risky settings. Remove them from the compose file, or turn off \"Refuse risky settings\" under Options.",
                            p.error,
                            p.text,
                        );
                    } else if r.approved {
                        theme::note(
                            ui,
                            "Approved: the agent can start and rebuild this stack.",
                            p.success,
                            p.text,
                        );
                    } else {
                        theme::note(
                            ui,
                            if r.changes.is_empty() {
                                "Needs your approval before the agent can start or rebuild the stack. Until then it can read status and logs and restart services."
                            } else {
                                "Changed since you approved it. Approve the changes so the agent can start or rebuild the stack:"
                            },
                            p.warn,
                            p.text,
                        );
                        if !r.changes.is_empty() {
                            for line in &r.summary {
                                let (sign, text) = line.split_at(2);
                                let color = match sign.trim() {
                                    "+" => p.success,
                                    "-" => p.error,
                                    _ => p.warn,
                                };
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(sign.trim())
                                            .monospace()
                                            .strong()
                                            .color(color),
                                    );
                                    ui.label(RichText::new(text).color(p.text));
                                });
                            }
                            egui::CollapsingHeader::new(
                                RichText::new(format!("Every changed line ({})", r.changes.len()))
                                    .small()
                                    .color(p.muted),
                            )
                            .id_salt("compose-changes-lines")
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .max_height(220.0)
                                    .id_salt("compose-changes-scroll")
                                    .show(ui, |ui| {
                                        code_box(ui, &r.changes.join("\n"), "compose-changes")
                                    });
                            });
                        }
                        if ui
                            .add(primary_button(&p, "Approve this configuration").min_size(egui::vec2(ui.available_width(), 30.0)))
                            .on_hover_text("Lets the agent run `up` and `build` with exactly this configuration. Any later change needs a new approval. Read the warnings first.")
                            .clicked()
                        {
                            self.containers_approve();
                            pc = self.settings.containers();
                        }
                    }

                    // Warnings: a few grouped lines, closed until asked for.
                    let risky = group_by_service(&r.checked.risky);
                    let others = group_warnings(&r.checked.warnings);
                    if !risky.is_empty() || !others.is_empty() {
                        let mut parts = vec![];
                        if !risky.is_empty() {
                            parts.push(format!("{} risky", r.checked.risky.len()));
                        }
                        if !others.is_empty() {
                            parts.push(format!("{} other", r.checked.warnings.len()));
                        }
                        let color = if refused { p.error } else { p.warn };
                        egui::CollapsingHeader::new(
                            RichText::new(format!("Warnings ({})", parts.join(", "))).color(color),
                        )
                        .id_salt("containers-warnings")
                        .show(ui, |ui| {
                            if !risky.is_empty() {
                                ui.label(RichText::new("Power over this computer").small().strong());
                                for line in &risky {
                                    bullet(ui, line, color);
                                }
                                ui.label(
                                    RichText::new("Code the agent writes that runs in these containers has that power too.")
                                        .small()
                                        .color(p.muted),
                                );
                                ui.add_space(4.0);
                            }
                            for line in &others {
                                bullet(ui, line, p.text);
                            }
                        });
                    }

                    // Which services the agent may run commands in.
                    let allowed = r
                        .services
                        .iter()
                        .filter(|s| pc.exec_services.contains(s))
                        .count();
                    egui::CollapsingHeader::new(format!(
                        "Commands: allowed in {allowed} of {} services",
                        r.services.len()
                    ))
                    .id_salt("containers-exec")
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("The agent may run shell commands (exec) inside these services. Containers may reach the internet directly, without PromptScope.")
                                .small()
                                .color(p.muted),
                        );
                        ui.horizontal(|ui| {
                            if ui.small_button("All").clicked() {
                                pc.exec_services = r.services.clone();
                                changed = true;
                            }
                            if ui.small_button("None").clicked() {
                                pc.exec_services.clear();
                                changed = true;
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            for s in &r.services {
                                let mut on = pc.exec_services.contains(s);
                                if ui.checkbox(&mut on, s).changed() {
                                    if on {
                                        pc.exec_services.push(s.clone());
                                    } else {
                                        pc.exec_services.retain(|x| x != s);
                                    }
                                    changed = true;
                                }
                            }
                        });
                    });
                }
            }

            egui::CollapsingHeader::new("Options")
                .id_salt("containers-options")
                .show(ui, |ui| {
                    ui.label(RichText::new("Compose files").small().strong().color(p.muted));
                    let text = self
                        .sandbox
                        .containers
                        .files_text
                        .get_or_insert_with(|| pc.files.join(", "));
                    let r = ui.add(
                        egui::TextEdit::singleline(text)
                            .hint_text("found automatically (compose.yaml, docker-compose.yml…)")
                            .desired_width(f32::INFINITY),
                    )
                    .on_hover_text("Paths from the project folder, separated by commas. Empty: found automatically, also one folder down (core/docker-compose.yml).");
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
                        .on_hover_text("Never start or rebuild containers with the Docker socket, privileged mode, host namespaces or files outside the project folder, even when approved. Off: they are listed under Warnings and need your approval like any other setting.")
                        .changed()
                    {
                        pc.strict = strict;
                        changed = true;
                    }
                });
            if let Some((is_err, msg)) = &self.sandbox.containers.note {
                if *is_err {
                    theme::note(ui, msg, p.error, p.error);
                } else {
                    theme::note(ui, msg, p.accent, p.text);
                }
            }
        });
        self.sandbox.containers.open = open;
        if changed {
            self.settings.set_containers(pc);
            self.save();
        }
        if self.settings.containers().enabled
            && self.sandbox.containers.report.is_none()
            && !self.sandbox.containers.checking
        {
            self.containers_refresh();
        }
    }
}

/// One line of a list, with a coloured dot.
fn bullet(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new("•").color(color));
        ui.add(egui::Label::new(RichText::new(text).small()).wrap());
    });
}

/// `svc: reason` lines grouped by reason: `app, nginx: mounts the Docker engine`.
fn group_by_service(items: &[String]) -> Vec<String> {
    let mut groups: Vec<(String, Vec<String>)> = vec![];
    for item in items {
        let (svc, reason) = item.split_once(": ").unwrap_or(("", item.as_str()));
        match groups.iter_mut().find(|(r, _)| r == reason) {
            Some((_, svcs)) => svcs.push(svc.to_string()),
            None => groups.push((reason.to_string(), vec![svc.to_string()])),
        }
    }
    groups
        .into_iter()
        .map(|(reason, svcs)| {
            let svcs: Vec<String> = svcs.into_iter().filter(|s| !s.is_empty()).collect();
            if svcs.is_empty() {
                reason
            } else {
                format!("{}: {reason}", svcs.join(", "))
            }
        })
        .collect()
}

/// The other warnings, with the many open-port ones on a single line.
fn group_warnings(items: &[String]) -> Vec<String> {
    const OPEN: &str = " is open to your network, not only this computer";
    let (ports, others): (Vec<&String>, Vec<&String>) =
        items.iter().partition(|w| w.ends_with(OPEN));
    let mut out = vec![];
    if !ports.is_empty() {
        let list: Vec<String> = ports
            .iter()
            .map(|w| w.trim_end_matches(OPEN).replacen(": port ", " ", 1))
            .collect();
        out.push(format!(
            "Ports open to your network, not only this computer: {}",
            list.join(", ")
        ));
    }
    out.extend(others.into_iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warnings_are_grouped() {
        let risky = vec![
            "app: mounts the Docker engine (/var/run/docker.sock)".to_string(),
            "nginx: mounts the Docker engine (/var/run/docker.sock)".to_string(),
            "db: runs privileged".to_string(),
        ];
        assert_eq!(
            group_by_service(&risky),
            vec![
                "app, nginx: mounts the Docker engine (/var/run/docker.sock)",
                "db: runs privileged"
            ]
        );
        let w = vec![
            "db: port 3308 is open to your network, not only this computer".to_string(),
            "redis: port 6379 is open to your network, not only this computer".to_string(),
            "docker compose: `version` is obsolete".to_string(),
        ];
        assert_eq!(
            group_warnings(&w),
            vec![
                "Ports open to your network, not only this computer: db 3308, redis 6379",
                "docker compose: `version` is obsolete"
            ]
        );
    }
}
