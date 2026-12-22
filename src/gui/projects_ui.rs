//! The project tabs under the header: switch, add and close projects, and restarting the
//! sandbox when its projects are no longer the ones that are open.

use std::path::{Path, PathBuf};

use eframe::egui::{self, RichText, Stroke};

use super::theme::{self, badge, pal, primary_button};
use super::{App, Running};
use crate::projects::{SandboxProject, folder_name, same_dir};

#[derive(Default)]
pub(super) struct ProjectsState {
    /// The project whose closing waits for a yes, because something runs for it.
    closing: Option<PathBuf>,
    confirm_restart: bool,
    /// The request list shows only the project in front.
    pub(super) only_this: bool,
}

fn names(projects: &[SandboxProject]) -> String {
    projects
        .iter()
        .map(SandboxProject::name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// What is in `a` and not in `b`, by path in the sandbox.
fn missing(a: &[SandboxProject], b: &[SandboxProject]) -> Vec<SandboxProject> {
    a.iter()
        .filter(|p| !b.iter().any(|q| q.path == p.path))
        .cloned()
        .collect()
}

impl App {
    fn logger_key(dir: Option<&Path>) -> String {
        dir.map(crate::compose::key).unwrap_or_default()
    }

    /// The logger of the project shown, for an agent on this computer.
    pub(super) fn logger(&self) -> Option<&Running> {
        self.loggers
            .get(&Self::logger_key(self.settings.project_dir.as_deref()))
    }

    pub(super) fn keep_logger(&mut self, r: Running) {
        let key = Self::logger_key(self.settings.project_dir.as_deref());
        self.loggers.insert(key, r);
    }

    /// Stop the logger of the project at `dir`. False when none ran.
    pub(super) fn stop_logger(&mut self, dir: Option<&Path>) -> bool {
        let Some(r) = self.loggers.remove(&Self::logger_key(dir)) else {
            return false;
        };
        self.rt.block_on(r.handle.stop());
        true
    }

    /// The project shown, as the running sandbox has it. None when it is not in there.
    pub(super) fn shown_in_sandbox(&self) -> Option<&SandboxProject> {
        let dir = self.settings.project_dir.as_deref()?;
        self.sandbox
            .projects()
            .iter()
            .find(|p| same_dir(&p.dir, dir))
    }

    /// Show the project at `dir`, opening it when it has no tab.
    pub(super) fn show_project(&mut self, dir: &Path) {
        // A logger started before there was a project goes with the first one.
        if self.settings.project_dir.is_none()
            && let Some(r) = self.loggers.remove("")
        {
            self.loggers.insert(crate::compose::key(dir), r);
        }
        self.settings.show_project(dir);
        self.project_shown();
    }

    /// Another folder was picked in the project's own step: it takes this tab's place.
    /// None closes the tab.
    pub(super) fn replace_project(&mut self, new: Option<PathBuf>) {
        let old = self.settings.project_dir.clone();
        if let Some(d) = &new {
            self.show_project(d);
        }
        if let Some(o) = old
            && new.as_deref().is_none_or(|n| !same_dir(&o, n))
        {
            self.close_project(&o);
        }
    }

    fn close_project(&mut self, dir: &Path) {
        self.stop_logger(Some(dir));
        self.settings.close_project(dir);
        self.project_shown();
    }

    /// What the window showed of the project before does not count for this one.
    fn project_shown(&mut self) {
        self.message = None;
        self.sandbox.containers.project_changed();
        self.host.project_changed();
        self.save();
    }

    pub(super) fn projects_bar(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let open = self.settings.open_projects();
        let mut show = None;
        let mut close = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for e in &open {
                let front = self
                    .settings
                    .project_dir
                    .as_deref()
                    .is_some_and(|d| same_dir(d, &e.dir));
                let name = folder_name(&e.dir);
                // Two folders with one name: say which.
                let twin = open
                    .iter()
                    .any(|o| o.slug != e.slug && folder_name(&o.dir).eq_ignore_ascii_case(&name));
                let name = match e.dir.parent().filter(|_| twin) {
                    Some(up) => format!("{name} ({})", folder_name(up)),
                    None => name,
                };
                let logging = self.loggers.contains_key(&crate::compose::key(&e.dir));
                let in_sandbox = self.sandbox.projects().iter().any(|q| q.path == e.path);
                let state = match (in_sandbox, logging) {
                    (true, true) => "In the running sandbox, and logging on this computer",
                    (true, false) => "In the running sandbox",
                    (false, true) => "Logging on this computer",
                    (false, false) => "Nothing runs for it",
                };
                let mut text = egui::text::LayoutJob::default();
                let font = egui::TextStyle::Button.resolve(ui.style());
                if in_sandbox || logging {
                    text.append(
                        "● ",
                        0.0,
                        egui::TextFormat::simple(font.clone(), p.success),
                    );
                }
                text.append(
                    &name,
                    0.0,
                    egui::TextFormat::simple(font, if front { p.strong } else { p.muted }),
                );
                // Name and ✕ stay together when the row wraps.
                egui::Frame::new()
                    .fill(if front { p.raised } else { p.surface })
                    .stroke(Stroke::new(1.0, if front { p.accent } else { p.border }))
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if ui
                                .add(egui::Button::new(text).frame(false))
                                .on_hover_text(format!("{}\n{state}", e.dir.display()))
                                .clicked()
                            {
                                show = Some(e.dir.clone());
                            }
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("✕").small().color(p.muted))
                                        .frame(false),
                                )
                                .on_hover_text(
                                    "Close this tab. Its files, settings and chats are kept.",
                                )
                                .clicked()
                            {
                                close = Some(e.dir.clone());
                            }
                        });
                    });
            }
            if ui
                .button("+ Add project")
                .on_hover_text("Work on another folder at the same time. It starts with the account of the project shown.")
                .clicked()
            {
                show = rfd::FileDialog::new().pick_folder();
            }
        });
        if let Some(d) = show {
            self.show_project(&d);
        }
        if let Some(d) = close {
            let runs = self.loggers.contains_key(&crate::compose::key(&d))
                || self.sandbox.projects().iter().any(|p| same_dir(&p.dir, &d));
            if runs {
                self.projects_ui.closing = Some(d);
            } else {
                self.close_project(&d);
            }
        }
    }

    /// While the sandbox runs: the open projects that are not in it, and the ones in it that
    /// are not open, with a way to put that right.
    pub(super) fn sandbox_changes_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let want = self.settings.sandbox_projects();
        let add = missing(&want, self.sandbox.projects());
        let gone = missing(self.sandbox.projects(), &want);
        if add.is_empty() && gone.is_empty() {
            return;
        }
        ui.add_space(theme::S2);
        if !add.is_empty() {
            theme::note(
                ui,
                &format!(
                    "Not in the sandbox yet: {}. Docker can add a folder only when the sandbox starts.",
                    names(&add)
                ),
                p.warn,
                p.text,
            );
        }
        if !gone.is_empty() {
            theme::note(
                ui,
                &format!(
                    "Still in the sandbox: {}. Agents can read and change it until the sandbox stops or restarts.",
                    names(&gone)
                ),
                p.warn,
                p.text,
            );
        }
        if want.is_empty() {
            return; // nothing to start it with: Stop is what is left
        }
        let text = match (add.as_slice(), self.shown_in_sandbox()) {
            ([_], None) => "Restart the sandbox to add this project…",
            _ => "Restart the sandbox with the open projects…",
        };
        if ui
            .add_enabled(
                self.sandbox.idle(),
                theme::secondary_button(text)
                    .min_size(egui::vec2(ui.available_width(), theme::BUTTON_H)),
            )
            .clicked()
        {
            self.projects_ui.confirm_restart = true;
        }
    }

    pub(super) fn projects_windows(&mut self, ctx: &egui::Context) {
        if let Some(dir) = self.projects_ui.closing.clone() {
            let logging = self.loggers.contains_key(&crate::compose::key(&dir));
            let in_sandbox = self
                .sandbox
                .projects()
                .iter()
                .any(|p| same_dir(&p.dir, &dir));
            let title = format!("Close {}?", folder_name(&dir));
            let mut lines = vec![];
            if logging {
                lines.push("Logging for its agent on this computer stops, and that agent can no longer reach its model.");
            }
            if in_sandbox {
                lines.push("Its folder stays in the sandbox, and its terminals keep working, until you stop or restart the sandbox.");
            }
            lines.push("Its files, settings and chats are kept.");
            match ask(ctx, &title, &lines, "Close the tab") {
                Some(true) => {
                    self.projects_ui.closing = None;
                    self.close_project(&dir);
                }
                Some(false) => self.projects_ui.closing = None,
                None => {}
            }
        }
        if self.projects_ui.confirm_restart {
            let with = format!(
                "It starts again with: {}.",
                names(&self.settings.sandbox_projects())
            );
            let lines = [
                "This closes every agent terminal in the sandbox, in all projects, and stops what the agents and their programs on this computer are doing.",
                &with,
                "Files, sign-ins and chats are kept. In a new terminal, `claude --continue` carries on the last chat of that project.",
            ];
            if let Some(yes) = ask(ctx, "Restart the sandbox?", &lines, "Restart now") {
                self.projects_ui.confirm_restart = false;
                if yes && self.sandbox.running() && self.sandbox.idle() {
                    self.sandbox_restart();
                }
            }
        }
    }

    /// One status for the loggers of all projects.
    pub(super) fn loggers_badge(&self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let text = match self.loggers.values().collect::<Vec<_>>().as_slice() {
            [] => return,
            [r] => format!("● Logging on {}", r.handle.addr),
            all => format!("● Logging {} projects", all.len()),
        };
        let list: Vec<String> = self
            .loggers
            .values()
            .map(|r| format!("{}: {} → {}", r.project, r.handle.addr, r.route))
            .collect();
        badge(ui, text, p.success)
            .on_hover_text(format!("For agents on this computer.\n{}", list.join("\n")));
    }
}

/// A question with a yes button and Cancel. None while it waits.
fn ask(ctx: &egui::Context, title: &str, lines: &[&str], yes: &str) -> Option<bool> {
    let mut answer = None;
    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .default_width(440.0)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            let p = pal(ui);
            for l in lines {
                ui.label(RichText::new(*l).color(p.text));
                ui.add_space(4.0);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.add(primary_button(&p, yes)).clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    answer = Some(false);
                }
            });
        });
    answer
}
