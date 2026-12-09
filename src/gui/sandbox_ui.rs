//! The Sandbox card: build, start and stop the Docker sandbox and open its desktop.
//! Docker commands can take minutes, so they run on threads and report back on a channel.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};

use super::theme::{self, badge, pal, primary_button, section_title};
use super::{App, code_box};
use crate::launch::{launch_agent, open_url};
use crate::mitm::{self, InterceptHandle};
use crate::proxy;
use crate::sandbox::{self as sb, Status};

const STATUS_EVERY: Duration = Duration::from_secs(5);

enum Msg {
    Status(Status),
    Line(String),
    /// A long job finished: (what, error).
    Done(&'static str, Option<String>),
}

pub(super) struct SandboxState {
    status: Option<Status>,
    checked: Option<Instant>,
    checking: bool,
    busy: Option<&'static str>,
    log: Vec<String>,
    show_log: bool,
    intercept: Option<InterceptHandle>,
    confirm_reset: bool,
    message: Option<(bool, String)>,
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
            confirm_reset: false,
            message: None,
            tx,
            rx,
        }
    }
}

impl SandboxState {
    pub(super) fn running(&self) -> bool {
        self.intercept.is_some()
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

    pub(super) fn drain_sandbox(&mut self) {
        let s = &mut self.sandbox;
        if !s.checking && s.busy.is_none() && s.checked.is_none_or(|t| t.elapsed() >= STATUS_EVERY)
        {
            s.checking = true;
            let tx = s.tx.clone();
            let ctx = self.ctx.clone();
            let extra = self.settings.extra_packages.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Msg::Status(sb::status(&extra)));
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
                                    "Building" => "Image built.".to_string(),
                                    "Starting" => format!(
                                        "Sandbox running. Its model calls appear in the list. Desktop: {}",
                                        sb::desktop_url(self.settings.sandbox_desktop_port)
                                    ),
                                    "Stopping" => "Sandbox stopped.".to_string(),
                                    _ => "Sandbox reset: sign-ins inside it are gone.".to_string(),
                                },
                            ));
                            if what == "Starting" {
                                // Give the desktop a moment, then open it.
                                let url = sb::desktop_url(self.settings.sandbox_desktop_port);
                                std::thread::spawn(move || {
                                    std::thread::sleep(Duration::from_secs(3));
                                    let _ = open_url(&url);
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    fn sandbox_start(&mut self) {
        let Some(project) = self.settings.project_dir.clone() else {
            self.sandbox.message = Some((
                true,
                "Choose a project folder first: it becomes /workspace.".into(),
            ));
            return;
        };
        self.sync_proxy_setting();
        self.save();
        let token = mitm::new_token();
        let cfg = sb::intercept_config(&self.settings, &self.env, &token);
        let ca_cert = mitm::Ca::cert_path(&cfg.ca_dir);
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
        let extra = self.settings.extra_packages.clone();
        let desktop_port = self.settings.sandbox_desktop_port;
        self.sandbox_job("Starting", move |_| {
            sb::start(&sb::StartOptions {
                extra: &extra,
                project_dir: &project,
                ca_cert: &ca_cert,
                proxy_port,
                desktop_port,
                token: &token,
            })
        });
    }

    fn sandbox_stop(&mut self) {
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

    pub(super) fn sandbox_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            section_title(ui, "Sandbox (Docker)");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (text, color) = match (&self.sandbox.busy, &self.sandbox.status) {
                    (Some(what), _) => (format!("{what}…"), p.accent),
                    (None, None) => ("Checking…".into(), p.muted),
                    (None, Some(Status::Running)) if self.sandbox.running() => {
                        ("● Running".into(), p.success)
                    }
                    (None, Some(Status::Running)) => ("Running (old run)".into(), p.warn),
                    (None, Some(Status::Stopped)) => ("○ Ready".into(), p.muted),
                    (None, Some(st)) => (st.label().to_string(), p.warn),
                };
                badge(ui, text, color);
            });
        });
        ui.label(
            RichText::new(
                "Run agents and their GUIs in a Linux desktop whose only way out is PromptScope. \
                 HTTPS is decrypted with a local certificate that only the sandbox trusts.",
            )
            .small()
            .color(p.muted),
        );
        ui.add_space(6.0);

        let busy = self.sandbox.busy.is_some();
        let size = egui::vec2(ui.available_width(), 34.0);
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
                if ui
                    .add_enabled(!busy, primary_button(&p, "⬇  Build sandbox image").min_size(size))
                    .on_hover_text("Downloads and installs the desktop, Node, the CLI agents and VS Code: a few GB, several minutes the first time.")
                    .clicked()
                {
                    let extra = self.settings.extra_packages.clone();
                    self.sync_proxy_setting();
                    let proxy = sb::company_proxy(&self.settings, &self.env);
                    self.sandbox.log.clear();
                    self.sandbox.show_log = true;
                    self.sandbox_job("Building", move |tx| {
                        sb::build(&extra, proxy.as_deref(), |l| {
                            let _ = tx.send(Msg::Line(l));
                        })
                    });
                }
            }
            Some(Status::Stopped) | Some(Status::Running) | None => {
                if self.sandbox.running() {
                    ui.horizontal(|ui| {
                        let w = (ui.available_width() - 8.0) / 2.0;
                        if ui
                            .add_enabled(!busy, primary_button(&p, "🖥  Open desktop").min_size(egui::vec2(w, 34.0)))
                            .clicked()
                            && let Err(e) = open_url(&sb::desktop_url(self.settings.sandbox_desktop_port))
                        {
                            self.sandbox.message = Some((true, format!("{e:#}")));
                        }
                        if ui
                            .add_enabled(!busy, egui::Button::new("⌨  Open terminal").min_size(egui::vec2(w, 34.0)))
                            .on_hover_text("A shell inside the sandbox, in /workspace")
                            .clicked()
                        {
                            let dir = std::env::temp_dir();
                            self.sandbox.message = match launch_agent(&dir, &[], Some(&sb::shell_command())) {
                                Ok(_) => None,
                                Err(e) => Some((true, format!("{e:#}"))),
                            };
                        }
                    });
                    ui.add_space(4.0);
                    if ui
                        .add_enabled(!busy, theme::danger_button(&p, "■  Stop sandbox").min_size(size))
                        .clicked()
                    {
                        self.sandbox_stop();
                    }
                } else {
                    let resp = ui.add_enabled(
                        !busy && self.sandbox.status.is_some(),
                        primary_button(&p, "▶  Start sandbox").min_size(size),
                    );
                    if resp
                        .on_hover_text("Mounts the project folder as /workspace and opens the desktop in your browser.")
                        .clicked()
                    {
                        self.sandbox_start();
                    }
                }
            }
        }

        if let Some((is_err, msg)) = &self.sandbox.message {
            ui.add_space(4.0);
            if *is_err {
                theme::note(ui, msg, p.error, p.error);
            } else {
                theme::note(ui, msg, p.accent, p.text);
            }
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if !self.sandbox.log.is_empty() {
                let label = if self.sandbox.show_log {
                    "Hide build log"
                } else {
                    "Show build log"
                };
                if ui.small_button(label).clicked() {
                    self.sandbox.show_log = !self.sandbox.show_log;
                }
            }
            let can_reset = !busy
                && !self.sandbox.running()
                && matches!(self.sandbox.status, Some(Status::Stopped));
            if can_reset
                && !self.sandbox.confirm_reset
                && ui
                    .small_button("Reset sandbox…")
                    .on_hover_text("Remove its home folder: sign-ins and VS Code state")
                    .clicked()
            {
                self.sandbox.confirm_reset = true;
            }
        });
        if self.sandbox.confirm_reset {
            theme::note(
                ui,
                "Remove the sandbox's home folder? Sign-ins inside it are lost. Your project folder is not touched.",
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
        if self.sandbox.show_log && !self.sandbox.log.is_empty() {
            let start = self.sandbox.log.len().saturating_sub(12);
            code_box(ui, &self.sandbox.log[start..].join("\n"), "sandbox-log");
        }
    }
}
