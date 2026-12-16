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
    /// How many plugins needed the user last frame.
    needing: usize,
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
    /// Plugins whose Save was refused: their empty required fields are marked.
    refused: std::collections::HashSet<String>,
    note: Option<(bool, String)>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl Default for PluginsState {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            open: false,
            needing: 0,
            source: String::new(),
            busy: false,
            infos: None,
            loading: false,
            staged: None,
            edits: HashMap::new(),
            reviewing: None,
            refused: Default::default(),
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
        let (summary, color, needing) = {
            let infos = self.sandbox.plugins.infos.clone().unwrap_or_default();
            let (mut ready, mut need) = (0, 0);
            for e in &self.settings.plugins {
                match infos.get(&e.name).map(|i| i.problem.is_some()) {
                    Some(false) => ready += 1,
                    Some(true) if e.enabled => need += 1,
                    _ => {}
                }
            }
            if self.settings.plugins.is_empty() {
                ("None".to_string(), p.muted, 0)
            } else if need > 0 {
                (
                    format!("{need} need{} attention", if need == 1 { "s" } else { "" }),
                    p.warn,
                    need,
                )
            } else {
                (format!("{ready} ready"), p.success, 0)
            }
        };
        // Opens by itself when a plugin starts needing the user.
        if needing > self.sandbox.plugins.needing {
            self.sandbox.plugins.open = true;
        }
        self.sandbox.plugins.needing = needing;
        let mut open = self.sandbox.plugins.open;
        theme::more_row(ui, "Plugins", &summary, color, &mut open, |ui| {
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
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(theme::mix(p.surface, p.raised, 0.6))
                    .stroke(egui::Stroke::new(1.0, p.border))
                    .corner_radius(8)
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let missing: Vec<String> = match (&info, info.as_ref().and_then(|i| i.manifest.as_ref())) {
                            (Some(inf), Some(m)) => m
                                .settings
                                .iter()
                                .filter(|s| !s.optional)
                                .filter(|s| {
                                    if s.secret {
                                        !inf.saved.contains(&s.name)
                                    } else {
                                        self.settings.plugins[i].values.get(&s.name).is_none_or(|v| v.is_empty())
                                    }
                                })
                                .map(|s| s.name.clone())
                                .collect(),
                            _ => vec![],
                        };
                        // Name, version, state, and the actions.
                        ui.horizontal(|ui| {
                            let mut on = self.settings.plugins[i].enabled;
                            if ui.checkbox(&mut on, "").on_hover_text("On or off for the agents").changed() {
                                self.settings.plugins[i].enabled = on;
                                changed = true;
                            }
                            ui.label(RichText::new(&name).strong().size(15.0));
                            if let Some(v) = info.as_ref().and_then(|i| i.manifest.as_ref()).map(|m| m.version.clone())
                                && !v.is_empty()
                            {
                                ui.label(RichText::new(format!("v{v}")).small().color(p.muted));
                            }
                            let (text, color) = match info.as_ref().map(|i| i.problem.is_some()) {
                                None => ("checking…", p.muted),
                                Some(false) => ("Ready", p.success),
                                Some(true) if !self.settings.plugins[i].enabled => ("Off", p.muted),
                                Some(true) => ("Needs attention", p.warn),
                            };
                            egui::Frame::new()
                                .fill(theme::mix(p.surface, color, 0.15))
                                .corner_radius(10)
                                .inner_margin(egui::Margin::symmetric(8, 2))
                                .show(ui, |ui| ui.label(RichText::new(text).small().color(color)));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let removing = self.sandbox.plugins.removing.as_deref() == Some(&name);
                                let label = if removing { "Really remove?" } else { "Remove" };
                                if ui.button(label).clicked() {
                                    if removing {
                                        action = Some((name.clone(), "remove"));
                                    } else {
                                        self.sandbox.plugins.removing = Some(name.clone());
                                    }
                                }
                                if ui
                                    .add_enabled(!self.sandbox.plugins.busy, egui::Button::new("Update"))
                                    .on_hover_text(format!("Get it again from {}", self.settings.plugins[i].source))
                                    .clicked()
                                {
                                    action = Some((name.clone(), "update"));
                                }
                            });
                        });
                        let Some(info) = info.clone() else { return };
                        if let Some(m) = &info.manifest
                            && !m.description.is_empty()
                        {
                            ui.label(RichText::new(&m.description).color(p.muted));
                        }
                        // What to do, in words for this window.
                        if self.settings.plugins[i].enabled {
                            if !missing.is_empty() {
                                ui.add_space(4.0);
                                theme::note(
                                    ui,
                                    &format!("Fill in {} below to use it.", missing.join(", ")),
                                    p.warn,
                                    p.text,
                                );
                            } else if let Some(problem) = &info.problem {
                                ui.add_space(4.0);
                                if problem.contains("approve") {
                                    theme::note(ui, "What it runs on this computer changed since you approved it.", p.warn, p.text);
                                    if ui.button("Review and approve…").clicked() {
                                        action = Some((name.clone(), "approve"));
                                    }
                                } else {
                                    let first = problem[..1].to_uppercase() + &problem[1..];
                                    theme::note(ui, &format!("{first}."), p.warn, p.text);
                                }
                            }
                        }
                        ui.add_space(4.0);
                        let mut direct = self.settings.plugins[i].direct;
                        if ui
                            .checkbox(&mut direct, "Connect directly, not through the company proxy")
                            .on_hover_text("For a service on your VPN or network that the company proxy can't reach, such as an internal Jira. Applies to the plugin's next call.")
                            .changed()
                        {
                            self.settings.plugins[i].direct = direct;
                            self.save();
                        }
                        let Some(m) = info.manifest.clone() else { return };
                        if m.settings.is_empty() {
                            return;
                        }
                        ui.add_space(6.0);
                        egui::CollapsingHeader::new(RichText::new(format!("Settings ({})", m.settings.len())).strong())
                            .id_salt(("plugin-settings", &name))
                            .default_open(!missing.is_empty())
                            .show(ui, |ui| {
                                // What the fields hold now: typed, or as saved.
                                let mut typed: Vec<String> = vec![];
                                for s in &m.settings {
                                    let key = (name.clone(), s.name.clone());
                                    let current = if s.secret {
                                        String::new()
                                    } else {
                                        self.settings.plugins[i].values.get(&s.name).cloned().unwrap_or_default()
                                    };
                                    typed.push(self.sandbox.plugins.edits.entry(key).or_insert(current).trim().to_string());
                                }
                                // Required, and empty: a secret already saved counts as filled in.
                                let empty: Vec<&str> = m
                                    .settings
                                    .iter()
                                    .zip(&typed)
                                    .filter(|(s, t)| !s.optional && t.is_empty() && !(s.secret && info.saved.contains(&s.name)))
                                    .map(|(s, _)| s.name.as_str())
                                    .collect();
                                let refused = self.sandbox.plugins.refused.contains(&name);
                                let mut save = false;
                                for s in &m.settings {
                                    ui.add_space(6.0);
                                    let marked = refused && empty.contains(&s.name.as_str());
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&s.name).monospace().strong());
                                        if s.secret {
                                            ui.label(RichText::new("secret").small().color(p.muted));
                                            if info.saved.contains(&s.name) {
                                                ui.label(RichText::new("saved").small().color(p.success));
                                            }
                                        }
                                        if s.optional {
                                            ui.label(RichText::new("optional").small().color(p.muted));
                                        } else {
                                            ui.label(RichText::new("required").small().color(if marked { p.error } else { p.warn }));
                                        }
                                    });
                                    if !s.description.is_empty() {
                                        ui.label(RichText::new(&s.description).small().color(p.muted));
                                    }
                                    let saved_secret = s.secret && info.saved.contains(&s.name);
                                    let text = self
                                        .sandbox
                                        .plugins
                                        .edits
                                        .get_mut(&(name.clone(), s.name.clone()))
                                        .expect("filled in above");
                                    let hint = if saved_secret { "Saved. Type a new one to replace it" } else { "" };
                                    let mut edit = egui::TextEdit::singleline(text)
                                        .password(s.secret)
                                        .hint_text(hint)
                                        .desired_width(f32::INFINITY);
                                    if marked {
                                        edit = edit.background_color(theme::mix(p.code_bg, p.error, 0.18));
                                    }
                                    let r = ui.add(edit);
                                    if marked {
                                        ui.painter().rect_stroke(r.rect, 4, egui::Stroke::new(1.5, p.error), egui::StrokeKind::Outside);
                                    }
                                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                        save = true;
                                    }
                                }
                                ui.add_space(8.0);
                                if refused && !empty.is_empty() {
                                    theme::note(ui, &format!("Fill in {} first: it is required.", empty.join(", ")), p.error, p.text);
                                }
                                if ui.add(primary_button(&p, "Save settings")).clicked() {
                                    save = true;
                                }
                                if save {
                                    if !empty.is_empty() {
                                        self.sandbox.plugins.refused.insert(name.clone());
                                    } else {
                                        self.sandbox.plugins.refused.remove(&name);
                                        let root = crate::settings::plugins_dir();
                                        let mut failed = None;
                                        for (s, value) in m.settings.iter().zip(&typed) {
                                            // An empty secret field keeps the saved secret.
                                            if s.secret && value.is_empty() {
                                                continue;
                                            }
                                            if let Err(e) = pl::set_value(&root, &mut self.settings.plugins[i], &s.name, value) {
                                                failed = Some(format!("{}: {e:#}", s.name));
                                                break;
                                            }
                                            if s.secret {
                                                self.sandbox.plugins.edits.remove(&(name.clone(), s.name.clone()));
                                            }
                                        }
                                        self.sandbox.plugins.note = Some(match failed {
                                            Some(e) => (true, e),
                                            None => (false, format!("{name}: settings saved.")),
                                        });
                                        changed = true;
                                    }
                                }
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new("Secrets are kept in this computer's credential store. They never enter the sandbox.")
                                        .small()
                                        .color(p.muted),
                                );
                            });
                    });
            }
            if let Some((name, what)) = action {
                let root = crate::settings::plugins_dir();
                match what {
                    "remove" => {
                        self.sandbox.plugins.removing = None;
                        match pl::remove(&root, &name, &mut self.settings.plugins) {
                            Ok(()) => {
                                self.sandbox.plugins.note =
                                    Some((false, format!("Removed {name}.")));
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
                    let label = if self.sandbox.plugins.staged.is_some() {
                        "Install and allow"
                    } else {
                        "Approve"
                    };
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
                            && let Some(e) =
                                self.settings.plugins.iter_mut().find(|e| e.name == name)
                        {
                            match pl::approve(&crate::settings::plugins_dir(), e) {
                                Ok(()) => {
                                    self.sandbox.plugins.note =
                                        Some((false, format!("Approved {name}.")));
                                    self.plugins_changed();
                                }
                                Err(err) => {
                                    self.sandbox.plugins.note = Some((true, format!("{err:#}")))
                                }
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
                        .add_enabled(
                            !busy && !source.is_empty(),
                            egui::Button::new(if busy { "Getting…" } else { "Get" }),
                        )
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
        self.sandbox.plugins.open = open;
    }
}
