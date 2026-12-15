//! Plugins, a card below the sandbox steps: install one from a git URL or a folder after
//! approving what it runs on this computer, turn it on or off, fill in its settings (secrets
//! go to the OS credential store), update or remove it.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, RichText};

use super::theme::{self, pal, primary_button};
use super::{App, code_box};
use crate::plugins::{self as pl, Manifest, Staged};
use crate::sandbox as sb;

/// What the window knows of an installed plugin, read on a thread (the credential store
/// and the program lookup are slow for every frame).
#[derive(Clone)]
struct Info {
    manifest: Option<Manifest>,
    /// Why it can't run, or None when it is ready.
    problem: Option<String>,
    /// The secret settings that have a value.
    saved: Vec<String>,
}

enum Msg {
    Infos(HashMap<String, Info>),
    /// A plugin fetched for install or update, to approve.
    Fetched(Result<Staged, String>),
    Note(bool, String),
}

pub(super) struct PluginsState {
    open: bool,
    source: String,
    busy: bool,
    infos: Option<HashMap<String, Info>>,
    loading: bool,
    /// Fetched, waiting for the user to approve it.
    staged: Option<Staged>,
    /// What the user types in the settings fields, by (plugin, setting).
    edits: HashMap<(String, String), String>,
    /// An installed plugin whose changed commands the user is looking at: (name, summary).
    reviewing: Option<(String, String)>,
    /// The plugin whose Remove was clicked once.
    removing: Option<String>,
    note: Option<(bool, String)>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl Default for PluginsState {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            open: false,
            source: String::new(),
            busy: false,
            infos: None,
            loading: false,
            staged: None,
            edits: HashMap::new(),
            reviewing: None,
            removing: None,
            note: None,
            tx,
            rx,
        }
    }
}

impl App {
    fn plugins_reload(&mut self) {
        let s = &mut self.sandbox.plugins;
        if s.loading {
            return;
        }
        s.loading = true;
        let tx = s.tx.clone();
        let ctx = self.ctx.clone();
        let entries = self.settings.plugins.clone();
        std::thread::spawn(move || {
            let root = crate::settings::plugins_dir();
            let secret = pl::os_secrets();
            let infos = entries
                .iter()
                .map(|e| {
                    let manifest = pl::read_manifest(&root.join(&e.name)).ok();
                    let saved = manifest
                        .iter()
                        .flat_map(|m| &m.settings)
                        .filter(|s| s.secret && secret(&e.name, &s.name).is_some())
                        .map(|s| s.name.clone())
                        .collect();
                    let info = Info {
                        problem: pl::problem(&root, e, &*secret),
                        manifest,
                        saved,
                    };
                    (e.name.clone(), info)
                })
                .collect();
            let _ = tx.send(Msg::Infos(infos));
            ctx.request_repaint();
        });
    }

    /// Save, read the plugins again, and give the change to a running sandbox's agents.
    fn plugins_changed(&mut self) {
        self.save();
        self.sandbox.plugins.infos = None;
        if !self.sandbox.running() {
            return;
        }
        let tx = self.sandbox.plugins.tx.clone();
        let ctx = self.ctx.clone();
        let (pc, plugins, accounts) = (
            self.settings.containers(),
            self.settings.plugins.clone(),
            self.settings.accounts.clone(),
        );
        std::thread::spawn(move || {
            let m = match sb::configure_agents(&pc, &plugins, &accounts) {
                Ok(_) => Msg::Note(
                    false,
                    "Agents in the sandbox are updated: start a new agent session to see the change."
                        .into(),
                ),
                Err(e) => Msg::Note(true, format!("Could not update the agents' settings: {e:#}")),
            };
            let _ = tx.send(m);
            ctx.request_repaint();
        });
    }

    fn plugins_fetch(&mut self, source: String) {
        let s = &mut self.sandbox.plugins;
        s.busy = true;
        s.note = None;
        let tx = s.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let r =
                pl::fetch(&crate::settings::plugins_dir(), &source).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Fetched(r));
            ctx.request_repaint();
        });
    }

    pub(super) fn drain_plugins(&mut self) {
        while let Ok(m) = self.sandbox.plugins.rx.try_recv() {
            match m {
                Msg::Infos(i) => {
                    self.sandbox.plugins.loading = false;
                    self.sandbox.plugins.infos = Some(i);
                }
                Msg::Fetched(Err(e)) => {
                    self.sandbox.plugins.busy = false;
                    self.sandbox.plugins.note = Some((true, e));
                }
                Msg::Fetched(Ok(staged)) => {
                    self.sandbox.plugins.busy = false;
                    let installed = self
                        .settings
                        .plugins
                        .iter()
                        .find(|e| e.name == staged.manifest.name);
                    match installed {
                        // An update that runs the same commands needs no new approval.
                        Some(e) if e.approved == staged.manifest.approval_hash() => {
                            self.plugins_install(staged)
                        }
                        _ => self.sandbox.plugins.staged = Some(staged),
                    }
                }
                Msg::Note(err, t) => self.sandbox.plugins.note = Some((err, t)),
            }
        }
    }

    fn plugins_install(&mut self, staged: Staged) {
        let name = staged.manifest.name.clone();
        let update = self.settings.plugins.iter().any(|e| e.name == name);
        match pl::install(
            &crate::settings::plugins_dir(),
            staged,
            &mut self.settings.plugins,
        ) {
            Ok(()) => {
                self.sandbox.plugins.source.clear();
                self.sandbox.plugins.note = Some((
                    false,
                    format!("{} {name}.", if update { "Updated" } else { "Installed" }),
                ));
                self.plugins_changed();
            }
            Err(e) => self.sandbox.plugins.note = Some((true, format!("{e:#}"))),
        }
    }

    pub(super) fn plugins_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        if self.sandbox.plugins.infos.is_none() {
            self.plugins_reload();
        }
        let count = self.settings.plugins.len();
        let open = self.sandbox.plugins.open;
        let header = egui::CollapsingHeader::new(
            RichText::new(format!("🧩  Plugins ({count})")).strong(),
        )
        .id_salt("plugins")
        .open(Some(open))
        .show(ui, |ui| {
            ui.label(
                RichText::new(
                    "A plugin adds MCP servers and skills to every agent in the sandbox, for example Jira. \
                     Its servers run on this computer, with your internet and VPN, so its tokens never enter \
                     the sandbox. Install only plugins you trust.",
                )
                .small()
                .color(p.muted),
            );
            ui.add_space(6.0);
            let infos = self.sandbox.plugins.infos.clone().unwrap_or_default();
            let mut changed = false;
            let mut action: Option<(String, &'static str)> = None;
            for i in 0..self.settings.plugins.len() {
                let name = self.settings.plugins[i].name.clone();
                let info = infos.get(&name).cloned();
                ui.separator();
                ui.horizontal(|ui| {
                    let mut on = self.settings.plugins[i].enabled;
                    if ui.checkbox(&mut on, RichText::new(&name).strong()).changed() {
                        self.settings.plugins[i].enabled = on;
                        changed = true;
                    }
                    match info.as_ref().map(|i| i.problem.clone()) {
                        None => {
                            ui.label(RichText::new("…").color(p.muted));
                        }
                        Some(None) => {
                            ui.label(RichText::new("ready").color(p.success));
                        }
                        Some(Some(_)) => {
                            ui.label(RichText::new("not ready").color(p.warn));
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let removing = self.sandbox.plugins.removing.as_deref() == Some(&name);
                        let label = if removing { "Really remove?" } else { "Remove" };
                        if ui.small_button(label).clicked() {
                            if removing {
                                action = Some((name.clone(), "remove"));
                            } else {
                                self.sandbox.plugins.removing = Some(name.clone());
                            }
                        }
                        if ui
                            .add_enabled(!self.sandbox.plugins.busy, egui::Button::new("Update").small())
                            .on_hover_text(&self.settings.plugins[i].source)
                            .clicked()
                        {
                            action = Some((name.clone(), "update"));
                        }
                    });
                });
                let Some(info) = info else { continue };
                if let Some(m) = &info.manifest
                    && !m.description.is_empty()
                {
                    ui.label(RichText::new(&m.description).small().color(p.muted));
                }
                if let Some(problem) = &info.problem {
                    theme::note(ui, problem, p.warn, p.text);
                    if problem.contains("approve") && ui.button("Review and approve…").clicked() {
                        action = Some((name.clone(), "approve"));
                    }
                }
                let Some(m) = info.manifest.clone() else { continue };
                if m.settings.is_empty() {
                    continue;
                }
                egui::CollapsingHeader::new("Settings")
                    .id_salt(("plugin-settings", &name))
                    .show(ui, |ui| {
                        egui::Grid::new(("plugin-grid", &name))
                            .num_columns(3)
                            .spacing([8.0, 4.0])
                            .show(ui, |ui| {
                                for s in &m.settings {
                                    let label = ui.label(&s.name);
                                    if !s.description.is_empty() {
                                        label.on_hover_text(&s.description);
                                    }
                                    let key = (name.clone(), s.name.clone());
                                    let current = if s.secret {
                                        String::new()
                                    } else {
                                        self.settings.plugins[i]
                                            .values
                                            .get(&s.name)
                                            .cloned()
                                            .unwrap_or_default()
                                    };
                                    let text = self
                                        .sandbox
                                        .plugins
                                        .edits
                                        .entry(key.clone())
                                        .or_insert(current);
                                    let hint = if s.secret && info.saved.contains(&s.name) {
                                        "saved (type to replace)"
                                    } else if s.optional {
                                        "optional"
                                    } else {
                                        ""
                                    };
                                    ui.add(
                                        egui::TextEdit::singleline(text)
                                            .password(s.secret)
                                            .hint_text(hint)
                                            .desired_width(260.0),
                                    );
                                    if ui.small_button("Save").clicked() {
                                        let value = text.trim().to_string();
                                        let r = pl::set_value(
                                            &crate::settings::plugins_dir(),
                                            &mut self.settings.plugins[i],
                                            &s.name,
                                            &value,
                                        );
                                        match r {
                                            Ok(()) => {
                                                if s.secret {
                                                    self.sandbox.plugins.edits.remove(&key);
                                                }
                                                self.sandbox.plugins.note = Some((
                                                    false,
                                                    format!("{} saved.", s.name),
                                                ));
                                                changed = true;
                                            }
                                            Err(e) => {
                                                self.sandbox.plugins.note =
                                                    Some((true, format!("{e:#}")))
                                            }
                                        }
                                    }
                                    ui.end_row();
                                }
                            });
                        ui.label(
                            RichText::new("Secrets are kept in this computer's credential store, never in the sandbox.")
                                .small()
                                .color(p.muted),
                        );
                    });
            }
            if let Some((name, what)) = action {
                let root = crate::settings::plugins_dir();
                match what {
                    "remove" => {
                        self.sandbox.plugins.removing = None;
                        match pl::remove(&root, &name, &mut self.settings.plugins) {
                            Ok(()) => {
                                self.sandbox.plugins.note = Some((false, format!("Removed {name}.")));
                                changed = true;
                            }
                            Err(e) => self.sandbox.plugins.note = Some((true, format!("{e:#}"))),
                        }
                    }
                    "update" => {
                        if let Some(e) = self.settings.plugins.iter().find(|e| e.name == name) {
                            let source = e.source.clone();
                            self.plugins_fetch(source);
                        }
                    }
                    _ => match pl::read_manifest(&root.join(&name)) {
                        // Show what it runs now, as for an install.
                        Ok(m) => self.sandbox.plugins.reviewing = Some((name, m.summary())),
                        Err(err) => self.sandbox.plugins.note = Some((true, format!("{err:#}"))),
                    },
                }
            }
            if changed {
                self.plugins_changed();
            }

            ui.separator();
            // Waiting for approval: what it runs, and the choice.
            let review = self
                .sandbox
                .plugins
                .staged
                .as_ref()
                .map(|s| s.manifest.summary())
                .or_else(|| self.sandbox.plugins.reviewing.as_ref().map(|r| r.1.clone()));
            if let Some(summary) = review {
                theme::note(
                    ui,
                    "Approve what this plugin runs on this computer. It has your internet, VPN and files, like any program you run.",
                    p.warn,
                    p.text,
                );
                code_box(ui, summary.trim_end(), "plugin-summary");
                let mut decided = None;
                ui.horizontal(|ui| {
                    let label = if self.sandbox.plugins.staged.is_some() { "Install and allow" } else { "Approve" };
                    if ui.add(primary_button(&p, label)).clicked() {
                        decided = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decided = Some(false);
                    }
                });
                match decided {
                    Some(true) => {
                        if let Some(staged) = self.sandbox.plugins.staged.take() {
                            self.plugins_install(staged);
                        } else if let Some((name, _)) = self.sandbox.plugins.reviewing.take()
                            && let Some(e) = self.settings.plugins.iter_mut().find(|e| e.name == name)
                        {
                            match pl::approve(&crate::settings::plugins_dir(), e) {
                                Ok(()) => {
                                    self.sandbox.plugins.note = Some((false, format!("Approved {name}.")));
                                    self.plugins_changed();
                                }
                                Err(err) => self.sandbox.plugins.note = Some((true, format!("{err:#}"))),
                            }
                        }
                    }
                    Some(false) => {
                        self.sandbox.plugins.staged = None;
                        self.sandbox.plugins.reviewing = None;
                    }
                    None => {}
                }
            } else {
                ui.label(RichText::new("Add a plugin").strong());
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.sandbox.plugins.source)
                            .hint_text("https://github.com/you/jira-plugin or a folder")
                            .desired_width(300.0),
                    );
                    if ui.button("Folder…").clicked()
                        && let Some(dir) = rfd::FileDialog::new().pick_folder()
                    {
                        self.sandbox.plugins.source = dir.to_string_lossy().to_string();
                    }
                    let source = self.sandbox.plugins.source.trim().to_string();
                    let busy = self.sandbox.plugins.busy;
                    if ui
                        .add_enabled(!busy && !source.is_empty(), egui::Button::new(if busy { "Getting…" } else { "Get" }))
                        .clicked()
                    {
                        self.plugins_fetch(source);
                    }
                });
            }
            if let Some((err, t)) = &self.sandbox.plugins.note {
                let color = if *err { p.error } else { p.success };
                theme::note(ui, t, color, if *err { p.error } else { p.text });
            }
        });
        if header.header_response.clicked() {
            self.sandbox.plugins.open = !open;
        }
    }
}
