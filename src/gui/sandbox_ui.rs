//! The sandbox steps: build, start and stop the Docker sandbox and open its desktop.
//! Docker commands can take minutes, so they run on threads and report back on a channel.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};

use super::theme::{self, badge, pal, primary_button};
use super::{App, code_box};
use crate::clipboard;
use crate::launch::{launch_agent, open_url};
use crate::mitm::{self, InterceptHandle};
use crate::projects::SandboxProject;
use crate::proxy;
use crate::sandbox::{self as sb, Status};
use crate::shorten::{self, PcRtk};

const STATUS_EVERY: Duration = Duration::from_secs(5);

pub(super) const UPDATE_AGENTS_TIP: &str = "Installs the newest Claude Code, Codex, Gemini, Copilot and OpenCode in the sandbox's home folder, which is kept when it stops. The downloads go through PromptScope and your company proxy.";

enum Msg {
    Status(Status),
    /// Settings from before there was a choice of kind: the kind to keep.
    Kind(sb::SandboxKind),
    Line(String),
    /// A long job finished: (what, error).
    Done(&'static str, Option<String>),
    /// A clipboard transfer finished: Ok(message) or Err(error). `manual` when a button
    /// started it.
    Clip {
        result: Result<String, String>,
        manual: bool,
    },
}

pub(super) struct SandboxState {
    status: Option<Status>,
    checked: Option<Instant>,
    checking: bool,
    busy: Option<&'static str>,
    log: Vec<String>,
    show_log: bool,
    intercept: Option<InterceptHandle>,
    /// The projects it started with; they stay the same until it stops.
    projects: Vec<SandboxProject>,
    confirm_reset: bool,
    message: Option<(bool, String)>,
    /// The last clipboard transfer's note: (is error, text).
    clip_note: Option<(bool, String)>,
    /// The rtk on this computer, once looked for.
    pc_rtk: Option<PcRtk>,
    clip_busy: bool,
    /// Fingerprint of the last clip moved either way (see `sandbox::sync_clipboard`).
    clip_last: Arc<Mutex<u64>>,
    /// Stops the automatic clipboard sync thread, while one runs.
    clip_sync: Option<Arc<AtomicBool>>,
    /// The build script as the Settings window's editor shows it, while it differs.
    script_edit: Option<String>,
    script_note: Option<(bool, String)>,
    /// This computer's microphone for the running sandbox (`mic.rs`).
    mic: Option<Arc<crate::mic::Mic>>,
    pub(super) containers: super::containers_ui::ContainersState,
    pub(super) plugins: super::plugins_ui::PluginsState,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl Default for SandboxState {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            status: None,
            checked: None,
            checking: false,
            busy: None,
            log: vec![],
            show_log: false,
            intercept: None,
            projects: vec![],
            confirm_reset: false,
            message: None,
            clip_note: None,
            pc_rtk: None,
            clip_busy: false,
            clip_last: Arc::new(Mutex::new(0)),
            clip_sync: None,
            script_edit: None,
            script_note: None,
            mic: None,
            containers: Default::default(),
            plugins: Default::default(),
            tx,
            rx,
        }
    }
}

impl SandboxState {
    pub(super) fn running(&self) -> bool {
        self.intercept.is_some()
    }

    /// No long job is going on.
    pub(super) fn idle(&self) -> bool {
        self.busy.is_none()
    }

    /// The projects in the running sandbox. Empty when it does not run.
    pub(super) fn projects(&self) -> &[SandboxProject] {
        if self.running() { &self.projects } else { &[] }
    }

    /// An agent in the sandbox is using the microphone right now.
    pub(super) fn mic_live(&self) -> bool {
        self.mic.as_ref().is_some_and(|m| m.live())
    }
}

impl App {
    fn sandbox_job(
        &mut self,
        what: &'static str,
        job: impl FnOnce(&Sender<Msg>) -> anyhow::Result<()> + Send + 'static,
    ) {
        let tx = self.sandbox.tx.clone();
        let ctx = self.ctx.clone();
        self.sandbox.busy = Some(what);
        self.sandbox.message = None;
        std::thread::spawn(move || {
            let err = job(&tx).err().map(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Done(what, err));
            ctx.request_repaint();
        });
    }

    /// Move the clipboard one way on a thread: `to_sandbox` sends this computer's clipboard,
    /// otherwise the sandbox's is copied here.
    fn sandbox_clip(&mut self, to_sandbox: bool) {
        let tx = self.sandbox.tx.clone();
        let ctx = self.ctx.clone();
        let last = self.sandbox.clip_last.clone();
        self.sandbox.clip_busy = true;
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<String> {
                if to_sandbox {
                    let clip = clipboard::read_host()?.ok_or_else(|| {
                        anyhow::anyhow!("Your clipboard holds no text or picture. Copy or take a screenshot (Win+Shift+S) first.")
                    })?;
                    let saved = sb::push_clip(&clip)?;
                    *last.lock().unwrap_or_else(|e| e.into_inner()) = clip.hash();
                    Ok(sb::sent_message(&clip, saved.as_deref()))
                } else {
                    let clip = sb::pull_clip()?.ok_or_else(|| {
                        anyhow::anyhow!(
                            "The sandbox's clipboard is empty: copy something there first."
                        )
                    })?;
                    *last.lock().unwrap_or_else(|e| e.into_inner()) = clip.hash();
                    // On Linux a thread keeps serving the copy; it ends on the next copy.
                    let _serving = clipboard::write_host(&clip)?;
                    Ok(format!(
                        "Copied {} from the sandbox: paste it here.",
                        clip.describe()
                    ))
                }
            })();
            let _ = tx.send(Msg::Clip {
                result: result.map_err(|e| format!("{e:#}")),
                manual: true,
            });
            ctx.request_repaint();
        });
    }

    /// Start or stop the automatic clipboard sync to match the setting and the sandbox.
    fn sandbox_clip_sync(&mut self) {
        let want = self.settings.clipboard_auto_sync
            && self.sandbox.running()
            && self.sandbox.busy.is_none()
            && self.sandbox.status == Some(Status::Running);
        match (&self.sandbox.clip_sync, want) {
            (None, true) => {
                let stop = Arc::new(AtomicBool::new(false));
                let (flag, last) = (stop.clone(), self.sandbox.clip_last.clone());
                let tx = self.sandbox.tx.clone();
                let ctx = self.ctx.clone();
                std::thread::spawn(move || {
                    sb::sync_clipboard(&flag, &last, |r| {
                        let _ = tx.send(Msg::Clip {
                            result: r.map_err(|e| format!("{e:#}")),
                            manual: false,
                        });
                        ctx.request_repaint();
                    });
                });
                self.sandbox.clip_sync = Some(stop);
            }
            (Some(stop), false) => {
                stop.store(true, Ordering::Relaxed);
                self.sandbox.clip_sync = None;
            }
            _ => {}
        }
    }

    pub(super) fn drain_sandbox(&mut self) {
        self.sandbox_clip_sync();
        self.drain_containers();
        self.drain_plugins();
        let s = &mut self.sandbox;
        if !s.checking && s.busy.is_none() && s.checked.is_none_or(|t| t.elapsed() >= STATUS_EVERY)
        {
            s.checking = true;
            let tx = s.tx.clone();
            let ctx = self.ctx.clone();
            let mut spec = self.settings.image_spec();
            let undecided = self.settings.sandbox_kind.is_none();
            std::thread::spawn(move || {
                if undecided && let Some(has_desktop) = sb::has_desktop_image() {
                    spec.kind = if has_desktop {
                        sb::SandboxKind::Desktop
                    } else {
                        sb::SandboxKind::Terminal
                    };
                    let _ = tx.send(Msg::Kind(spec.kind));
                }
                let _ = tx.send(Msg::Status(sb::status(&spec)));
                ctx.request_repaint();
            });
        }
        self.ctx.request_repaint_after(STATUS_EVERY);
        while let Ok(m) = self.sandbox.rx.try_recv() {
            let s = &mut self.sandbox;
            match m {
                Msg::Status(st) => {
                    s.checking = false;
                    s.checked = Some(Instant::now());
                    // The container went away (Docker stopped, removed by hand): stop
                    // the intercept proxy too.
                    if st != Status::Running && s.intercept.is_some() && s.busy.is_none() {
                        if let Some(h) = s.intercept.take() {
                            self.rt.block_on(h.stop());
                        }
                        s.message = Some((true, "The sandbox stopped.".into()));
                    }
                    s.status = Some(st);
                }
                Msg::Kind(k) => {
                    if self.settings.sandbox_kind.is_none() {
                        self.settings.sandbox_kind = Some(k);
                        self.save();
                    }
                }
                Msg::Clip { result, manual } => {
                    if manual {
                        s.clip_busy = false;
                    }
                    s.clip_note = Some(match result {
                        Ok(m) => (false, m),
                        Err(e) => (true, e),
                    });
                }
                Msg::Line(l) => {
                    s.log.push(l);
                    if s.log.len() > 400 {
                        s.log.drain(..100);
                    }
                }
                Msg::Done(what, err) => {
                    s.busy = None;
                    s.checked = None; // refresh now
                    match err {
                        Some(e) => {
                            if what == "Starting"
                                && let Some(h) = s.intercept.take()
                            {
                                self.rt.block_on(h.stop());
                            }
                            s.message = Some((true, e));
                        }
                        None => {
                            s.message = Some((
                                false,
                                match what {
                                    "Setting up" => "Sandbox image ready.".to_string(),
                                    "Starting" if self.settings.image_spec().kind
                                        == sb::SandboxKind::Terminal =>
                                    {
                                        "Sandbox running. Its model calls appear in the list. Open a terminal below to use the agents.".to_string()
                                    }
                                    "Starting" => format!(
                                        "Sandbox running. Its model calls appear in the list. Desktop: {}",
                                        sb::desktop_url(self.settings.sandbox_desktop_port)
                                    ),
                                    "Updating agents" => "Agents updated. Close and reopen agent terminals to use the new versions.".to_string(),
                                    "Stopping" => "Sandbox stopped.".to_string(),
                                    _ => "Sandbox reset: sign-ins inside it are gone.".to_string(),
                                },
                            ));
                            if what == "Starting"
                                && self.settings.image_spec().kind == sb::SandboxKind::Desktop
                            {
                                // Give the desktop a moment, then open it.
                                let port = self.settings.sandbox_desktop_port;
                                std::thread::spawn(move || {
                                    std::thread::sleep(Duration::from_secs(3));
                                    if let Ok(link) = sb::desktop_link(port) {
                                        let _ = open_url(&link);
                                    }
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    fn sandbox_start(&mut self) {
        self.sandbox_start_after(false);
    }

    /// Start it again with the projects that are open now. The user said yes to losing the
    /// terminals in it.
    pub(super) fn sandbox_restart(&mut self) {
        if let Some(m) = self.sandbox.mic.take() {
            m.set_allowed(false);
        }
        if let Some(h) = self.sandbox.intercept.take() {
            self.rt.block_on(h.stop());
        }
        self.sandbox_start_after(true);
    }

    /// Start the sandbox with every open project that uses it, stopping the one that runs
    /// first when `stop`.
    fn sandbox_start_after(&mut self, stop: bool) {
        let projects = self.settings.sandbox_projects();
        if projects.is_empty() {
            self.sandbox.message = Some((true, "Choose a project folder first.".into()));
            return;
        }
        self.sync_proxy_setting();
        self.save();
        let token = mitm::new_token();
        let cfg = sb::intercept_config(&self.settings, &projects, &self.env, &token);
        let ca_cert = mitm::Ca::cert_path(&cfg.ca_dir);
        self.sandbox.mic = cfg.mic.clone();
        if self.loaded_dir.as_ref() != Some(&cfg.log_dir) {
            self.reload_rows();
        }
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let sink: proxy::EventSink = Arc::new(move |ev| {
            let _ = tx.send(ev);
            ctx.request_repaint();
        });
        let handle = match self.rt.block_on(mitm::start(cfg, sink)) {
            Ok(h) => h,
            Err(e) => {
                self.sandbox.message =
                    Some((true, format!("Could not start the intercept proxy: {e:#}")));
                return;
            }
        };
        let proxy_port = handle.addr.port();
        self.sandbox.intercept = Some(handle);
        self.sandbox.projects = projects.clone();
        let spec = self.settings.image_spec();
        let desktop_port = self.settings.sandbox_desktop_port;
        let settings = self.settings.with_containers(&projects);
        let accounts = self.settings.accounts.clone();
        let plugins = self.settings.plugins.clone();
        self.sandbox_job("Starting", move |tx| {
            if stop {
                sb::stop()?;
            }
            sb::start(&sb::StartOptions {
                spec: &spec,
                projects: &projects,
                ca_cert: &ca_cert,
                proxy_port,
                desktop_port,
                token: &token,
            })?;
            for line in sb::prepare_containers(&settings, &plugins, &accounts) {
                let _ = tx.send(Msg::Line(line));
            }
            Ok(())
        });
    }

    pub(super) fn can_update_agents(&self) -> bool {
        self.sandbox.running() && self.sandbox.busy.is_none()
    }

    /// Update the CLI agents in the running sandbox. The sandbox's card shows how it goes.
    pub(super) fn update_agents(&mut self) {
        if !self.settings.run_in_sandbox
            && let Some(p) = self.sandbox.projects().first().cloned()
        {
            self.show_project(&p.dir);
        }
        self.sandbox.log.clear();
        self.sandbox.show_log = true;
        self.sandbox_job("Updating agents", |tx| {
            sb::update_agents(|l| {
                let _ = tx.send(Msg::Line(l));
            })
        });
    }

    fn sandbox_stop(&mut self) {
        if let Some(m) = self.sandbox.mic.take() {
            m.set_allowed(false);
        }
        if let Some(h) = self.sandbox.intercept.take() {
            self.rt.block_on(h.stop());
        }
        self.sandbox_job("Stopping", |_| sb::stop());
    }

    /// Stop the container when the window closes: without PromptScope it has no network.
    pub(super) fn sandbox_on_exit(&mut self) {
        if self.sandbox.intercept.is_some() {
            let _ = sb::stop();
        }
    }

    /// The sandbox status as a short label and its colour, for the header and step 2.
    pub(super) fn sandbox_badge(&self, p: &theme::Palette) -> (String, egui::Color32) {
        match (&self.sandbox.busy, &self.sandbox.status) {
            (Some(what), _) => (format!("{what}…"), p.accent),
            (None, None) => ("Checking…".into(), p.muted),
            (None, Some(Status::Running)) if self.sandbox.running() => {
                ("Running".into(), p.success)
            }
            (None, Some(Status::Running)) => ("Running (old run)".into(), p.warn),
            (None, Some(Status::Stopped)) => ("Not running".into(), p.muted),
            (None, Some(st)) => (st.label().to_string(), p.warn),
        }
    }

    /// Whether the project-containers card makes sense now.
    pub(super) fn sandbox_ready(&self) -> bool {
        matches!(
            self.sandbox.status,
            Some(Status::Stopped) | Some(Status::Running)
        )
    }

    /// The sandbox's four steps: project folder, kind of sandbox, start, work in it.
    pub(super) fn sandbox_ui(&mut self, ui: &mut egui::Ui) {
        if self.sandbox.running() {
            self.sandbox_running_head(ui);
            ui.add_space(theme::S3);
            self.sandbox_work_ui(ui);
            ui.add_space(theme::S4);
            self.sandbox_start_ui(ui, false);
        } else {
            theme::section_title(ui, "Get started");
            ui.add_space(theme::S2);
            self.sandbox_setup_ui(ui);
            ui.add_space(theme::S4);
            self.sandbox_start_ui(ui, true);
            ui.add_space(theme::S4);
            self.sandbox_next_ui(ui);
        }
    }

    /// While it runs: what runs, in one line, instead of steps 1 and 2.
    fn sandbox_running_head(&mut self, ui: &mut egui::Ui) {
        let kind = self.settings.image_spec().kind;
        theme::section_title(ui, "Sandbox is running");
        let projects: Vec<String> = self
            .sandbox
            .projects()
            .iter()
            .map(SandboxProject::name)
            .collect();
        theme::hint(
            ui,
            &format!(
                "{} · {} · Stop it to change the kind.",
                projects.join(", "),
                kind.label()
            ),
        );
        self.sandbox_changes_ui(ui);
    }

    /// Steps 1 and 2: the project folder and the kind of sandbox.
    fn sandbox_setup_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let busy = self.sandbox.busy.is_some();
        let running = self.sandbox.running();
        // 1. Project folder
        theme::step(ui, 1, "Project folder", self.settings.project_dir.is_some());
        let open = self.settings.sandbox_projects();
        let path = open
            .iter()
            .find(|p| Some(&p.dir) == self.settings.project_dir.as_ref())
            .map_or(crate::projects::WORKSPACE, |p| p.path.as_str());
        ui.label(
            RichText::new(format!(
                "The folder with your code. The sandbox sees it as {path}."
            ))
            .small()
            .color(p.muted),
        );
        let mut project = self.settings.project_dir.clone();
        if ui
            .add_enabled_ui(!running && !busy, |ui| {
                super::folder_row(ui, &mut project, "not set", "sb-project")
            })
            .inner
        {
            self.replace_project(project);
        }
        if running {
            ui.label(
                RichText::new("Stop the sandbox to change it.")
                    .small()
                    .weak(),
            );
        }

        // 2. Which sandbox
        ui.add_space(theme::S4);
        let kind = self.settings.image_spec().kind;
        theme::step(ui, 2, "Choose the sandbox", true);
        let can_switch = !running && !busy;
        let kinds = [sb::SandboxKind::Terminal, sb::SandboxKind::Desktop];
        let about = |k: sb::SandboxKind| match k {
            sb::SandboxKind::Terminal => (
                "⌨",
                "CLI agents in a terminal · smaller",
                "bash and the CLI agents (Claude Code, Codex, Gemini, Copilot, opencode). Smaller and quicker to set up. Copy and paste of text and screenshots still works.",
            ),
            sb::SandboxKind::Desktop => (
                "🖥",
                "Linux desktop with VS Code, Firefox",
                "A Linux desktop in your browser with Firefox and VS Code, plus everything in Terminal only.",
            ),
        };
        let cards: Vec<(bool, String, String)> = kinds
            .iter()
            .map(|&k| {
                let (_, line, _) = about(k);
                (kind == k, k.label().to_string(), line.to_string())
            })
            .collect();
        let clicked = theme::choice_cards(ui, "sandbox-kind", can_switch, &cards);
        for (k, resp) in kinds.into_iter().zip(clicked) {
            let resp = resp
                .on_hover_text(about(k).2)
                .on_disabled_hover_text("Stop the sandbox to switch. Nothing is deleted.");
            if resp.clicked() && kind != k {
                self.settings.sandbox_kind = Some(k);
                self.save();
                self.sandbox.checked = None; // the other kind may need setting up
                self.sandbox.message = Some((
                    false,
                    format!(
                        "Switched to {}. Your project, sign-ins and the other image are kept.",
                        k.label()
                    ),
                ));
            }
        }
        if running {
            ui.label(
                RichText::new("Stop the sandbox to switch. Nothing is deleted.")
                    .small()
                    .weak(),
            );
        }
    }

    /// Step 3: set up, start or stop, with the messages and the log.
    fn sandbox_start_ui(&mut self, ui: &mut egui::Ui, numbered: bool) {
        let p = pal(ui);
        let busy = self.sandbox.busy.is_some();
        let running = self.sandbox.running();
        let size = egui::vec2(ui.available_width(), theme::BUTTON_H);
        // 3. Start
        let kind = self.settings.image_spec().kind;
        if numbered {
            ui.horizontal(|ui| {
                theme::step(ui, 3, "Start the sandbox", running);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (text, color) = self.sandbox_badge(&p);
                    badge(ui, text, color);
                });
            });
        }
        match self.sandbox.status.clone() {
            Some(Status::NoDocker) => theme::note(
                ui,
                "Install Docker Desktop (or Docker Engine on Linux), then come back here.",
                p.warn,
                p.text,
            ),
            Some(Status::EngineDown(why)) => theme::note(
                ui,
                &format!("Start Docker Desktop first. ({why})"),
                p.warn,
                p.text,
            ),
            Some(Status::NoImage) => {
                let (size_text, hover) = match kind {
                    sb::SandboxKind::Terminal => (
                        "First, set up the sandbox image once (about 1 GB to download).",
                        "Downloads the terminal and the open-source agents from GitHub, then installs Claude Code and Copilot from their vendors, then your build script if you have one.",
                    ),
                    sb::SandboxKind::Desktop => (
                        "First, set up the sandbox image once (about 1.5 GB).",
                        "Downloads the desktop and the open-source agents from GitHub (about 1.5 GB), then installs VS Code, Claude Code and Copilot from their vendors, then your build script if you have one.",
                    ),
                };
                ui.label(RichText::new(size_text).small().color(p.muted));
                let download = ui
                    .add_enabled(
                        !busy,
                        primary_button(&p, "Set up the sandbox").min_size(size),
                    )
                    .on_hover_text(hover)
                    .clicked();
                let local = ui
                    .add_enabled(!busy, egui::Button::new("Build it on this computer instead").small())
                    .on_hover_text("Skip the download from GitHub and build the base on this computer. Slower, unless Docker already has most of it cached.")
                    .clicked();
                if download || local {
                    let extra = self.settings.image_spec();
                    self.sync_proxy_setting();
                    let proxy = sb::company_proxy(&self.settings, &self.env);
                    self.sandbox.log.clear();
                    self.sandbox.show_log = true;
                    self.sandbox_job("Setting up", move |tx| {
                        sb::build(&extra, proxy.as_deref(), local, |l| {
                            let _ = tx.send(Msg::Line(l));
                        })
                    });
                }
            }
            Some(Status::Stopped) | Some(Status::Running) | None => {
                if running {
                    if ui
                        .add_enabled(
                            !busy,
                            theme::danger_button(&p, "Stop sandbox").min_size(size),
                        )
                        .clicked()
                    {
                        self.sandbox_stop();
                    }
                } else {
                    let open = self.settings.sandbox_projects();
                    if open.len() > 1 {
                        let names: Vec<String> = open.iter().map(SandboxProject::name).collect();
                        ui.label(
                            RichText::new(format!(
                                "Starts one sandbox with your {} open projects: {}. Agents in it can read and change all of them.",
                                open.len(),
                                names.join(", ")
                            ))
                            .small()
                            .color(p.muted),
                        );
                    }
                    let can = !busy
                        && self.sandbox.status.is_some()
                        && self.settings.project_dir.is_some();
                    let resp =
                        ui.add_enabled(can, primary_button(&p, "Start sandbox").min_size(size));
                    let resp = if self.settings.project_dir.is_none() {
                        resp.on_disabled_hover_text("Choose a project folder first")
                    } else if kind == sb::SandboxKind::Terminal {
                        resp.on_hover_text(
                            "Shares the open projects' folders. Then open a terminal in it.",
                        )
                    } else {
                        resp.on_hover_text("Shares the open projects' folders and opens the desktop in your browser.")
                    };
                    if resp.clicked() {
                        self.sandbox_start();
                    }
                }
            }
        }
        if let Some((is_err, msg)) = &self.sandbox.message {
            ui.add_space(2.0);
            if *is_err {
                theme::note(ui, msg, p.error, p.error);
            } else {
                theme::note(ui, msg, p.accent, p.text);
            }
        }
        if !self.sandbox.log.is_empty() {
            let label = if self.sandbox.show_log {
                "Hide log"
            } else {
                "Show log"
            };
            if ui.small_button(label).clicked() {
                self.sandbox.show_log = !self.sandbox.show_log;
            }
            if self.sandbox.show_log {
                let start = self.sandbox.log.len().saturating_sub(12);
                code_box(ui, &self.sandbox.log[start..].join("\n"), "sandbox-log");
            }
        }
    }

    /// Step 4 before it runs: what comes next.
    fn sandbox_next_ui(&mut self, ui: &mut egui::Ui) {
        let kind = self.settings.image_spec().kind;
        theme::step(ui, 4, "Work in the sandbox", false);
        {
            let text = match kind {
                sb::SandboxKind::Terminal => {
                    "Once it runs, open a terminal in it: claude, codex, gemini, copilot and opencode are ready there. Every model call they make appears on the right."
                }
                sb::SandboxKind::Desktop => {
                    "Once it runs, open its desktop: Claude Code, Codex, Gemini, VS Code and Firefox are ready inside. Every model call they make appears on the right."
                }
            };
            theme::hint(ui, text);
        }
    }

    /// The command that opens a terminal in the sandbox for this project and its account.
    fn sandbox_terminal_command(&self, project: &crate::projects::SandboxProject) -> String {
        let account = self.settings.current_account().map(|a| a.slug.clone());
        if account.is_some() {
            // Make the account's folders and give the agents in them the tools.
            let _ = sb::configure_agents(
                &self.settings.with_containers(self.sandbox.projects()),
                &self.settings.plugins,
                &self.settings.accounts,
            );
        }
        sb::shell_command(project, account.as_deref())
    }

    /// Copies what "Open terminal" runs, for a terminal PromptScope cannot open itself.
    /// Without a project the button is disabled and `not_ready` says why.
    fn copy_command_button(
        &self,
        ui: &mut egui::Ui,
        project: Option<&crate::projects::SandboxProject>,
        not_ready: &str,
        w: f32,
    ) {
        // "Copied" on the button for a moment after a click.
        let copied_id = egui::Id::unique("terminal-command-copied");
        let now = ui.input(|i| i.time);
        let copied_for = ui
            .data(|d| d.get_temp::<f64>(copied_id))
            .map(|at| now - at)
            .filter(|s| *s < 2.0);
        if let Some(s) = copied_for {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(2.0 - s));
        }
        let copy = theme::secondary_button(if copied_for.is_some() {
            "Copied"
        } else {
            "Copy command"
        });
        let copy = ui
            .add_enabled(project.is_some(), copy.min_size(egui::vec2(w, theme::BUTTON_H)))
            .on_disabled_hover_text(not_ready)
            .on_hover_text("Copy the command that opens this terminal, to paste into any other terminal on this computer.");
        if copy.clicked()
            && let Some(project) = project
        {
            let command = self.sandbox_terminal_command(project);
            ui.ctx().copy_text(command);
            ui.data_mut(|d| d.insert_temp(copied_id, now));
        }
    }

    /// While it runs: open it, sign-in, clipboard.
    fn sandbox_work_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let busy = self.sandbox.busy.is_some();
        let kind = self.settings.image_spec().kind;
        // Which sign-in Claude Code and Codex use in the terminal opened below.
        self.account_picker(ui, "sandbox", true);
        self.terminal_picker(ui);
        ui.add_space(4.0);
        let desktop = kind == sb::SandboxKind::Desktop;
        let shown = self.shown_in_sandbox().cloned();
        let ready = !busy && shown.is_some();
        let not_ready = if busy {
            "Wait until the sandbox is ready"
        } else {
            "This project is not in the running sandbox"
        };
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 8.0) / 2.0;
            if desktop
                && ui
                    .add_enabled(
                        !busy,
                        primary_button(&p, "Open desktop").min_size(egui::vec2(w, theme::BUTTON_H)),
                    )
                    .on_hover_text(sb::desktop_url(self.settings.sandbox_desktop_port))
                    .clicked()
                && let Err(e) = sb::desktop_link(self.settings.sandbox_desktop_port)
                    .and_then(|link| open_url(&link))
            {
                self.sandbox.message = Some((true, format!("{e:#}")));
            }
            let terminal = if desktop {
                theme::secondary_button("Open terminal")
            } else {
                primary_button(&p, "Open terminal")
            };
            let r = ui
                .add_enabled(ready, terminal.min_size(egui::vec2(w, theme::BUTTON_H)))
                .on_disabled_hover_text(not_ready)
                .on_hover_text(format!(
                    "A shell inside the sandbox, in {}: run claude, codex, gemini, copilot or opencode there",
                    shown.as_ref().map_or("the project", |p| p.path.as_str())
                ));
            if r.clicked()
                && let Some(project) = &shown
            {
                let dir = std::env::temp_dir();
                self.sandbox.message = match launch_agent(
                    &dir,
                    &[],
                    Some(&self.sandbox_terminal_command(project)),
                    self.settings.terminal.as_deref(),
                ) {
                    Ok(_) => None,
                    Err(e) => Some((true, format!("{e:#}"))),
                };
            }
            if !desktop {
                self.copy_command_button(ui, shown.as_ref().filter(|_| ready), not_ready, w);
            }
        });
        // Three buttons do not fit in one row.
        if desktop {
            let w = ui.available_width();
            self.copy_command_button(ui, shown.as_ref().filter(|_| ready), not_ready, w);
        }
        ui.add_space(4.0);
        ui.label(RichText::new("Clipboard").small().strong().color(p.muted));
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 8.0) / 2.0;
            let free = !busy && !self.sandbox.clip_busy;
            if ui
                .add_enabled(free, theme::secondary_button("Send my clipboard").min_size(egui::vec2(w, 30.0)))
                .on_hover_text("Put the text or screenshot you copied here on the sandbox's clipboard, then press Ctrl+V in the sandbox (Claude Code takes pictures too). Pictures are also saved in ~/Pictures/Clipboard there.")
                .clicked()
            {
                self.sandbox_clip(true);
            }
            if ui
                .add_enabled(free, theme::secondary_button("Get its clipboard").min_size(egui::vec2(w, 30.0)))
                .on_hover_text("Copy what is on the sandbox's clipboard (text or a picture) to this computer.")
                .clicked()
            {
                self.sandbox_clip(false);
            }
        });
        let mut auto = self.settings.clipboard_auto_sync;
        if ui
            .checkbox(&mut auto, "Send every copy automatically")
            .on_hover_text("Everything you copy on this computer, passwords included, goes to the sandbox, where its agents can read it. Off: only the button sends.")
            .changed()
        {
            self.settings.clipboard_auto_sync = auto;
            self.save();
        }
        if let Some((is_err, msg)) = &self.sandbox.clip_note {
            if *is_err {
                theme::note(ui, msg, p.error, p.error);
            } else {
                theme::note(ui, msg, p.accent, p.text);
            }
        }
        ui.add_space(4.0);
        ui.label(RichText::new("Agents").small().strong().color(p.muted));
        if ui
            .add_enabled(
                !busy,
                theme::secondary_button("Update agents")
                    .min_size(egui::vec2(ui.available_width(), 30.0)),
            )
            .on_hover_text(UPDATE_AGENTS_TIP)
            .clicked()
        {
            self.update_agents();
        }
        let mut notify = self.settings.notify_agents;
        if ui
            .checkbox(&mut notify, "Notify me when an agent finishes or needs me")
            .on_hover_text("Claude Code and Codex in the sandbox show a notification on this computer when they finish a task or wait for your answer or permission.")
            .changed()
        {
            self.settings.notify_agents = notify;
            self.save();
            self.configure_running_agents();
        }
        self.shorten_ui(ui);
        let mut mic = self.settings.sandbox_mic;
        if ui
            .checkbox(&mut mic, "Let agents use my microphone")
            .on_hover_text("For Claude Code's and Codex's voice input in the sandbox. Your microphone opens only while an agent there listens, and the top bar says so. Off: they hear silence.")
            .changed()
        {
            self.settings.sandbox_mic = mic;
            self.save();
            if let Some(m) = &self.sandbox.mic {
                m.set_allowed(mic);
            }
        }
    }

    /// Give the agents in the running sandbox what the saved settings say; agents started
    /// from now on use it.
    fn configure_running_agents(&mut self) {
        if !self.sandbox.running() {
            return;
        }
        if let Err(e) = sb::configure_agents(
            &self.settings.with_containers(self.sandbox.projects()),
            &self.settings.plugins,
            &self.settings.accounts,
        ) {
            self.sandbox.message = Some((true, format!("{e:#}")));
        }
    }

    /// The switch for shorter command output, and the rtk on this computer it needs for the
    /// commands agents run here.
    pub(super) fn shorten_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let mut on = self.settings.shorten_output;
        if ui
            .checkbox(&mut on, "Shorten command output (rtk)")
            .on_hover_text("Agents get a short version of long output from tests, builds and git, which saves tokens on every later turn. The commands and their results stay the same, and agents can still read the full output.\n\nIn the sandbox: Claude Code, Codex, Gemini CLI and Copilot, in new sessions. Codex asks you once to review the hook.")
            .changed()
        {
            self.settings.shorten_output = on;
            self.save();
            self.configure_running_agents();
        }
        if !on {
            return;
        }
        let missing = match self.sandbox.pc_rtk.get_or_insert_with(shorten::find_rtk) {
            PcRtk::Ready { version, .. } => {
                ui.label(
                    RichText::new(format!(
                        "On this computer: rtk {version}. Test runs agents start here are shortened too."
                    ))
                    .small()
                    .color(p.muted),
                );
                return;
            }
            PcRtk::Old(version) => {
                format!("rtk {version} on this computer is too old: update it to 1.4 or newer")
            }
            PcRtk::Missing => "rtk is not installed on this computer: install it".into(),
        };
        theme::note(
            ui,
            &format!(
                "{missing} to shorten the output of commands agents run here. Commands in the sandbox do not need it."
            ),
            p.warn,
            p.text,
        );
        ui.horizontal(|ui| {
            ui.hyperlink_to("How to install rtk", shorten::RTK_URL);
            if ui.small_button("Check again").clicked() {
                self.sandbox.pc_rtk = None;
            }
        });
    }

    /// The sandbox part of the Settings window: the image build script, and reset.
    pub(super) fn sandbox_settings_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        ui.label(RichText::new("Image build script").strong());
        ui.label(
            RichText::new("Bash, run as root at the end of the sandbox image build, for either kind. For tools you want ready in every start, e.g. apt-get update && apt-get install -y wget.")
                .small()
                .color(p.muted),
        );
        theme::note(
            ui,
            "PromptScope does not check this script or guarantee what it installs: a failing script stops the build, and what it installs runs next to your agents.",
            p.warn,
            p.text,
        );
        let saved = self.settings.build_script.clone();
        let text = self
            .sandbox
            .script_edit
            .get_or_insert_with(|| saved.clone());
        ui.add(
            egui::TextEdit::multiline(text)
                .code_editor()
                .desired_rows(4)
                .desired_width(f32::INFINITY)
                .hint_text("apt-get update && apt-get install -y wget"),
        );
        let changed = *text != saved;
        ui.horizontal(|ui| {
            if ui.add_enabled(changed, egui::Button::new("Save")).clicked() {
                let new = self.sandbox.script_edit.clone().unwrap_or_default();
                match sb::check_script(&new) {
                    Ok(()) => {
                        self.settings.build_script = new;
                        self.save();
                        self.sandbox.checked = None;
                        self.sandbox.script_note = Some((
                            false,
                            if self.sandbox.running() {
                                "Saved. It goes into the image the next time you set it up: stop the sandbox, then Set up sandbox image.".into()
                            } else {
                                "Saved. Set up the sandbox image again to use it.".into()
                            },
                        ));
                    }
                    Err(e) => self.sandbox.script_note = Some((true, format!("{e:#}"))),
                }
            }
            if ui.add_enabled(changed, egui::Button::new("Undo")).clicked() {
                self.sandbox.script_edit = Some(saved.clone());
            }
        });
        if let Some((is_err, msg)) = &self.sandbox.script_note {
            let c = if *is_err { p.error } else { p.accent };
            theme::note(ui, msg, c, p.text);
        }
        ui.add_space(8.0);
        let can_reset = self.sandbox.busy.is_none()
            && !self.sandbox.running()
            && matches!(self.sandbox.status, Some(Status::Stopped));
        ui.label(
            RichText::new("Reset removes the sandbox's home folder: sign-ins, agent settings and VS Code state. Your project folder is not touched.")
                .small()
                .color(p.muted),
        );
        if !self.sandbox.confirm_reset {
            let r = ui.add_enabled(can_reset, theme::danger_button(&p, "Reset sandbox…"));
            if r.on_disabled_hover_text("Stop the sandbox first").clicked() {
                self.sandbox.confirm_reset = true;
            }
            return;
        }
        theme::note(
            ui,
            "Remove the sandbox's home folder? Sign-ins inside it are lost. This cannot be undone.",
            p.warn,
            p.text,
        );
        ui.horizontal(|ui| {
            if ui.add(theme::danger_button(&p, "Remove")).clicked() {
                self.sandbox.confirm_reset = false;
                self.sandbox_job("Resetting", |_| sb::reset());
            }
            if ui.button("Cancel").clicked() {
                self.sandbox.confirm_reset = false;
            }
        });
    }
}
