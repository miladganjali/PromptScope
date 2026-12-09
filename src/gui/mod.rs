//! The window: setup + start/stop on the left, live request list on top, viewer below.

mod containers_ui;
mod sandbox_ui;
mod theme;
mod viewer;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use anyhow::anyhow;
use chrono::{DateTime, Local, Utc};
use eframe::egui::{self, Frame, Margin, RichText, Stroke};

use theme::{badge, card, pal, primary_button, section_title};

use crate::agents::{AGENTS, find_agent, setup_commands};
use crate::capture::{Meta, list_captures, load_normalised};
use crate::launch::{launch_agent, open_path};
use crate::net::{
    CompanyProxy, EnvMap, load_dotenv, outbound_proxy_for, process_env, redact_proxy_url,
    strip_password,
};
use crate::proxy::{self, ProxyEvent, ProxyHandle};
use crate::session::{Plan, plan};
use crate::settings::{Settings, default_log_dir};

pub fn run() -> anyhow::Result<()> {
    let dotenv = load_dotenv();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("PromptScope")
            .with_inner_size([1280.0, 840.0])
            .with_min_inner_size([900.0, 520.0])
            .with_app_id("promptscope")
            .with_icon(eframe::icon_data::from_png_bytes(ICON_PNG).unwrap_or_default()),
        ..Default::default()
    };
    // The windowing library panics when a system library (e.g. libxkbcommon) is missing.
    // Turn that into an error that says what to install.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        eframe::run_native(
            "PromptScope",
            options,
            Box::new(move |cc| Ok(Box::new(App::new(cc, dotenv)))),
        )
    }));
    std::panic::set_hook(default_hook);
    match result {
        Ok(r) => r.map_err(|e| anyhow!("could not open the window: {e}{}", LINUX_HINT)),
        Err(panic) => {
            let msg = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            Err(anyhow!("could not open the window: {msg}{}", LINUX_HINT))
        }
    }
}

const ICON_PNG: &[u8] = include_bytes!("../../assets/icon.png");

#[cfg(all(unix, not(target_os = "macos")))]
const LINUX_HINT: &str = "\n\nThe window needs these system libraries:\n  \
    Debian/Ubuntu: sudo apt install libxkbcommon0 libxkbcommon-x11-0 libegl1 libgl1 libwayland-client0 libx11-6 libxcursor1 libxrandr2 libxi6\n  \
    Fedora:        sudo dnf install libxkbcommon libxkbcommon-x11 mesa-libEGL mesa-libGL libwayland-client libX11 libXcursor libXrandr libXi\n\
    Or use the command line instead: promptscope run";
#[cfg(not(all(unix, not(target_os = "macos"))))]
const LINUX_HINT: &str = "";

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProxyMode {
    Auto,
    Manual,
    Off,
}

enum Row {
    Capture(Meta),
    Note {
        at: DateTime<Utc>,
        text: String,
        kind: NoteKind,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum NoteKind {
    Housekeeping,
    Warning,
    Error,
    /// An agent used a project-containers tool.
    Tool {
        ok: bool,
    },
}

fn call_row(c: &crate::mcp::Call) -> Row {
    Row::Note {
        at: c.at,
        text: c.text(),
        kind: NoteKind::Tool { ok: c.ok },
    }
}

struct Running {
    handle: ProxyHandle,
    route: String,
    log_dir: PathBuf,
}

pub(crate) struct Viewer {
    meta: Meta,
    log_dir: PathBuf,
    data: Result<crate::render::Normalised, String>,
}

struct App {
    settings: Settings,
    env: EnvMap,
    dotenv: Vec<PathBuf>,
    mode: ProxyMode,
    manual_proxy: String,
    rt: tokio::runtime::Runtime,
    running: Option<Running>,
    tx: Sender<ProxyEvent>,
    rx: Receiver<ProxyEvent>,
    ctx: egui::Context,
    rows: Vec<Row>,
    loaded_dir: Option<PathBuf>,
    selected: Option<usize>,
    viewer: Option<Viewer>,
    hide_housekeeping: bool,
    message: Option<(bool, String)>,
    icon: Option<egui::TextureHandle>,
    sandbox: sandbox_ui::SandboxState,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, dotenv: Vec<PathBuf>) -> Self {
        let settings = Settings::load();
        let (mode, manual_proxy) = match &settings.company_proxy {
            CompanyProxy::Auto => (ProxyMode::Auto, String::new()),
            CompanyProxy::Manual { url } => (ProxyMode::Manual, url.clone()),
            CompanyProxy::Off => (ProxyMode::Off, String::new()),
        };
        let (tx, rx) = channel();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let mut app = Self {
            settings,
            env: process_env(),
            dotenv,
            mode,
            manual_proxy,
            rt,
            running: None,
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
            rows: vec![],
            loaded_dir: None,
            selected: None,
            viewer: None,
            hide_housekeeping: true,
            message: None,
            sandbox: Default::default(),
            icon: eframe::icon_data::from_png_bytes(ICON_PNG).ok().map(|i| {
                let img = egui::ColorImage::from_rgba_unmultiplied(
                    [i.width as usize, i.height as usize],
                    &i.rgba,
                );
                cc.egui_ctx
                    .load_texture("app-icon", img, egui::TextureOptions::LINEAR)
            }),
        };
        theme::apply(&cc.egui_ctx, app.settings.dark);
        app.reload_rows();
        app
    }

    fn log_dir(&self) -> PathBuf {
        self.settings.log_dir()
    }

    fn capture_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| matches!(r, Row::Capture(_)))
            .count()
    }

    // ------------------------------------------------------------ top bar

    fn header_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            if let Some(tex) = &self.icon {
                ui.add(egui::Image::new(egui::load::SizedTexture::new(
                    tex.id(),
                    [26.0, 26.0],
                )));
            }
            ui.label(
                RichText::new("PromptScope")
                    .size(18.0)
                    .strong()
                    .color(p.strong),
            );
            ui.label(RichText::new("see what your agent sends to the model").color(p.muted));

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let dark = self.settings.dark;
                let (icon, tip) = if dark {
                    ("☀", "Switch to the light theme")
                } else {
                    ("🌙", "Switch to the dark theme")
                };
                if ui
                    .add(
                        egui::Button::new(RichText::new(icon).size(15.0))
                            .min_size(egui::vec2(30.0, 26.0)),
                    )
                    .on_hover_text(tip)
                    .clicked()
                {
                    self.settings.dark = !dark;
                    theme::apply(ui.ctx(), self.settings.dark);
                    self.save();
                }
                ui.add_space(6.0);
                if self.sandbox.running() {
                    badge(ui, "● Sandbox", p.teal)
                        .on_hover_text("The Docker sandbox is running; its calls are captured too");
                }
                match &self.running {
                    Some(r) => {
                        badge(ui, format!("● Listening  ·  {}", r.handle.addr), p.success)
                            .on_hover_text(format!("Sending traffic to {}", r.route));
                    }
                    None => {
                        badge(ui, "○ Stopped", p.muted);
                    }
                }
            });
        });
    }

    fn reload_rows(&mut self) {
        let dir = self.log_dir();
        let mut rows: Vec<(DateTime<Utc>, Row)> = list_captures(&dir)
            .into_iter()
            .map(|m| (m.started_at, Row::Capture(m)))
            .collect();
        rows.extend(
            crate::mcp::list_calls(&dir)
                .iter()
                .map(|c| (c.at, call_row(c))),
        );
        rows.sort_by_key(|(at, _)| *at);
        self.rows = rows.into_iter().map(|(_, r)| r).collect();
        self.loaded_dir = Some(dir);
        self.selected = None;
        self.viewer = None;
    }

    fn sync_proxy_setting(&mut self) {
        self.settings.company_proxy = match self.mode {
            ProxyMode::Auto => CompanyProxy::Auto,
            ProxyMode::Off => CompanyProxy::Off,
            ProxyMode::Manual => CompanyProxy::Manual {
                url: self.manual_proxy.trim().to_string(),
            },
        };
    }

    fn save(&mut self) {
        if let Err(e) = self.settings.save() {
            self.message = Some((true, format!("Could not save settings: {e:#}")));
        }
    }

    fn start(&mut self) {
        self.sync_proxy_setting();
        let p = match plan(&self.settings, &self.env) {
            Ok(p) => p,
            Err(e) => {
                self.message = Some((true, format!("{e:#}")));
                return;
            }
        };
        self.save();
        if self.loaded_dir.as_ref() != Some(&p.log_dir) {
            self.reload_rows();
        }
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let sink: proxy::EventSink = Arc::new(move |ev| {
            let _ = tx.send(ev);
            ctx.request_repaint();
        });
        match self.rt.block_on(proxy::start(p.proxy_config(), sink)) {
            Ok(handle) => {
                self.message = Some((
                    false,
                    format!("Listening on http://{} · {}", handle.addr, p.route()),
                ));
                self.running = Some(Running {
                    handle,
                    route: p.route(),
                    log_dir: p.log_dir.clone(),
                });
            }
            Err(e) => self.message = Some((true, format!("Could not start: {e:#}"))),
        }
    }

    fn stop(&mut self) {
        if let Some(r) = self.running.take() {
            self.rt.block_on(r.handle.stop());
            self.message = Some((false, "Stopped.".into()));
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            let row = match ev {
                ProxyEvent::Captured(m) => Row::Capture(m),
                ProxyEvent::Housekeeping {
                    at,
                    method,
                    path,
                    status,
                } => Row::Note {
                    at,
                    text: format!("{method} {path} → {status} (housekeeping, not logged)"),
                    kind: NoteKind::Housekeeping,
                },
                ProxyEvent::UpstreamError {
                    at,
                    method,
                    path,
                    message,
                } => Row::Note {
                    at,
                    text: format!("{method} {path} → upstream error: {message}"),
                    kind: NoteKind::Error,
                },
                ProxyEvent::BurstSuppressed { at, key } => Row::Note {
                    at,
                    text: format!("{key} repeating fast; captures paused until it calms down"),
                    kind: NoteKind::Warning,
                },
                ProxyEvent::WriteError { at, message } => Row::Note {
                    at,
                    text: format!("could not write capture: {message}"),
                    kind: NoteKind::Error,
                },
                ProxyEvent::ToolCall(c) => {
                    self.sandbox_tool_called(&c.tool);
                    call_row(&c)
                }
            };
            self.rows.push(row);
        }
    }

    // ------------------------------------------------------------ setup panel

    fn setup_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let running = self.running.is_some();
        card(ui, |ui| {
            section_title(ui, "Setup");
            ui.add_space(2.0);
            ui.add_enabled_ui(!running, |ui| self.settings_ui(ui));

            ui.add_space(10.0);
            let size = egui::vec2(ui.available_width(), 34.0);
            if running {
                if ui
                    .add(theme::danger_button(&p, "■  Stop logging").min_size(size))
                    .clicked()
                {
                    self.stop();
                }
            } else if ui
                .add(primary_button(&p, "▶  Start logging").min_size(size))
                .clicked()
            {
                self.start();
            }
            if let Some((is_err, msg)) = &self.message {
                ui.add_space(2.0);
                if *is_err {
                    theme::note(ui, msg, p.error, p.error);
                } else {
                    theme::note(ui, msg, p.accent, p.text);
                }
            }
        });

        ui.add_space(10.0);
        card(ui, |ui| self.sandbox_ui(ui));

        ui.add_space(10.0);
        card(ui, |ui| {
            section_title(ui, "Start your agent");
            ui.add_space(2.0);
            self.sync_proxy_setting();
            match plan(&self.settings, &self.env) {
                Ok(plan) => self.agent_ui(ui, &plan),
                Err(e) => theme::note(ui, &format!("{e:#}"), p.warn, p.text),
            }
        });
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let field = |s: &str| RichText::new(s.to_owned()).color(p.muted);
        let agent = self.settings.agent_id.as_deref().and_then(find_agent);
        egui::Grid::new("setup_grid")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label(field("Agent"));
                egui::ComboBox::from_id_salt("agent")
                    .width(240.0)
                    .selected_text(agent.map(|a| a.label).unwrap_or("Choose…"))
                    .show_ui(ui, |ui| {
                        for a in AGENTS.iter() {
                            if let Some(reason) = a.unsupported {
                                ui.add_enabled(
                                    false,
                                    egui::Button::new(format!("{} (not supported)", a.label))
                                        .frame(false),
                                )
                                .on_disabled_hover_text(format!("It {reason}"));
                            } else if ui
                                .selectable_label(agent.is_some_and(|x| x.id == a.id), a.label)
                                .clicked()
                            {
                                self.settings.agent_id = Some(a.id.into());
                                self.settings.provider_id =
                                    a.providers.first().map(|p| p.id.into());
                            }
                        }
                    });
                ui.end_row();

                if let Some(agent) = agent {
                    let provider = self
                        .settings
                        .provider_id
                        .as_deref()
                        .and_then(|id| agent.providers.iter().find(|p| p.id == id));
                    ui.label(field("Sign-in"));
                    egui::ComboBox::from_id_salt("provider")
                        .width(240.0)
                        .selected_text(provider.map(|p| p.label).unwrap_or("Choose…"))
                        .show_ui(ui, |ui| {
                            for p in &agent.providers {
                                let r = ui.selectable_label(
                                    provider.is_some_and(|x| x.id == p.id),
                                    p.label,
                                );
                                let r = if p.hint.is_empty() {
                                    r
                                } else {
                                    r.on_hover_text(p.hint)
                                };
                                if r.clicked() {
                                    self.settings.provider_id = Some(p.id.into());
                                }
                            }
                        });
                    ui.end_row();
                    if let Some(p) = provider {
                        for input in p.inputs {
                            ui.label(field(input.key)).on_hover_text(input.message);
                            let v = self
                                .settings
                                .values
                                .entry(input.key.into())
                                .or_insert_with(|| input.initial.into());
                            ui.add(
                                egui::TextEdit::singleline(v)
                                    .hint_text(input.placeholder)
                                    .desired_width(240.0),
                            )
                            .on_hover_text(input.message);
                            ui.end_row();
                        }
                    }
                }

                ui.label(field("Port"));
                ui.add(egui::DragValue::new(&mut self.settings.port).range(1..=65535));
                ui.end_row();
            });

        ui.add_space(8.0);
        ui.label(RichText::new("Project folder").strong())
            .on_hover_text("Where \"Launch agent\" opens a terminal");
        let mut project = self.settings.project_dir.clone();
        if folder_row(ui, &mut project, "not set", "project") {
            self.settings.project_dir = project;
            self.save();
        }
        ui.label(RichText::new("Log folder").strong())
            .on_hover_text("Where captures are written");
        let mut logs = self.settings.log_dir.clone();
        let default = default_log_dir().display().to_string();
        if folder_row(ui, &mut logs, &format!("default: {default}"), "logs") {
            self.settings.log_dir = logs;
            self.save();
            self.reload_rows();
        }

        ui.add_space(8.0);
        ui.label(RichText::new("Company proxy").strong());
        // A segmented control: one row of buttons, the chosen one filled.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (mode, label) in [
                (ProxyMode::Auto, "Auto"),
                (ProxyMode::Manual, "Manual"),
                (ProxyMode::Off, "Off"),
            ] {
                let on = self.mode == mode;
                let text = RichText::new(label).strong();
                let b = if on {
                    primary_button(&p, label)
                } else {
                    egui::Button::new(text)
                };
                if ui.add(b.min_size(egui::vec2(72.0, 26.0))).clicked() {
                    self.mode = mode;
                }
            }
        });
        match self.mode {
            ProxyMode::Auto => {
                let upstream = self
                    .settings
                    .agent_id
                    .as_deref()
                    .and_then(find_agent)
                    .and_then(|a| {
                        let p = self
                            .settings
                            .provider_id
                            .as_deref()
                            .and_then(|id| a.providers.iter().find(|p| p.id == id))?;
                        (p.upstream)(&self.settings.values).ok()
                    });
                let text = match upstream
                    .as_ref()
                    .and_then(|u| outbound_proxy_for(u, &self.env))
                {
                    Some(p) => format!(
                        "Using {} from HTTPS_PROXY / HTTP_PROXY",
                        redact_proxy_url(&p)
                    ),
                    None if upstream.is_some() => {
                        "No proxy found in HTTPS_PROXY / HTTP_PROXY: connecting directly.".into()
                    }
                    None => "Reads HTTPS_PROXY / HTTP_PROXY / NO_PROXY.".into(),
                };
                ui.label(RichText::new(text).small());
                if !self.dotenv.is_empty() {
                    let files: Vec<String> = self
                        .dotenv
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect();
                    ui.label(
                        RichText::new(format!(".env read from {}", files.join(", ")))
                            .small()
                            .weak(),
                    );
                }
            }
            ProxyMode::Manual => {
                ui.add(
                    egui::TextEdit::singleline(&mut self.manual_proxy)
                        .hint_text("http://user:password@proxy.company.com:8080")
                        .desired_width(f32::INFINITY),
                );
                if strip_password(&self.manual_proxy) != self.manual_proxy {
                    ui.label(
                        RichText::new(
                            "The password is used for this session only and never saved.",
                        )
                        .small()
                        .weak(),
                    );
                }
            }
            ProxyMode::Off => {
                ui.label(RichText::new("Always connect directly to the provider.").small());
            }
        }
    }

    fn agent_ui(&mut self, ui: &mut egui::Ui, p: &Plan) {
        let (ps, sh) = setup_commands(&p.setup);
        for f in &p.setup.files {
            ui.label(RichText::new(format!("First add this to {}:", f.path)).strong());
            code_box(ui, &f.content, "file");
            if let Some(n) = &f.note {
                ui.label(RichText::new(n).small().weak());
            }
            if f.path.starts_with("opencode.json")
                && let Some(dir) = &self.settings.project_dir
                && ui
                    .button("Write opencode.json into the project folder")
                    .clicked()
            {
                let path = dir.join("opencode.json");
                self.message = Some(match std::fs::write(&path, &f.content) {
                    Ok(()) => (false, format!("Wrote {}", path.display())),
                    Err(e) => (true, format!("Could not write {}: {e}", path.display())),
                });
            }
            ui.add_space(4.0);
        }
        let caption = |ui: &mut egui::Ui, s: &str| {
            ui.label(RichText::new(s).small().strong().weak());
        };
        caption(ui, "POWERSHELL");
        code_box(ui, &ps, "ps");
        caption(ui, "BASH / ZSH");
        code_box(ui, &sh, "sh");
        for n in &p.setup.notes {
            ui.label(RichText::new(format!("Note: {n}")).small().weak());
        }
        ui.add_space(8.0);
        let can_launch = self.running.is_some() && self.settings.project_dir.is_some();
        let resp = ui.add_enabled(
            can_launch,
            primary_button(&pal(ui), "🚀  Launch agent in project folder")
                .min_size(egui::vec2(ui.available_width(), 34.0)),
        );
        let resp = if self.running.is_none() {
            resp.on_disabled_hover_text("Start the logger first")
        } else {
            resp.on_disabled_hover_text("Choose a project folder first")
        };
        if resp.clicked()
            && let Some(dir) = &self.settings.project_dir
        {
            self.message = Some(
                match launch_agent(dir, &p.setup.env, p.setup.command.as_deref()) {
                    Ok(term) => (false, format!("Opened {term} in {}", dir.display())),
                    Err(e) => (true, format!("{e:#}")),
                },
            );
        }
        ui.label(RichText::new("Agents read their base URL at startup, so restart the agent if it was already running.").small().weak());
    }

    // ------------------------------------------------------------ request list

    fn requests_ui(&mut self, ui: &mut egui::Ui) {
        let dir = self
            .running
            .as_ref()
            .map(|r| r.log_dir.clone())
            .unwrap_or_else(|| self.log_dir());
        let p = pal(ui);
        ui.horizontal(|ui| {
            let n = self.capture_count();
            section_title(ui, "Requests");
            badge(ui, format!("{n} captured"), p.accent);
            ui.add_space(6.0);
            ui.checkbox(&mut self.hide_housekeeping, "Hide housekeeping");
            if ui
                .button("Reload folder")
                .on_hover_text("Re-read captures from the log folder")
                .clicked()
            {
                self.reload_rows();
            }
            if ui.button("Open log folder").clicked() {
                let _ = std::fs::create_dir_all(&dir);
                if let Err(e) = open_path(&dir) {
                    self.message = Some((true, format!("{e:#}")));
                }
            }
        });
        ui.add_space(4.0);

        let mut clicked: Option<usize> = None;
        let icon = self.icon.clone();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if self.rows.is_empty() {
                    empty_state(
                        ui,
                        icon.as_ref(),
                        "No calls yet",
                        "Start the logger, then start your agent with the command on the left.",
                    );
                    return;
                }
                egui::Grid::new("requests")
                    .striped(true)
                    .num_columns(6)
                    .spacing([16.0, 6.0])
                    .min_col_width(40.0)
                    .show(ui, |ui| {
                        for h in [
                            "TIME",
                            "MODEL",
                            "STATUS",
                            "DURATION",
                            "TOKENS IN → OUT",
                            "PATH",
                        ] {
                            ui.label(RichText::new(h).small().strong().color(p.muted));
                        }
                        ui.end_row();
                        for (i, row) in self.rows.iter().enumerate() {
                            match row {
                                Row::Capture(m) => {
                                    let time = RichText::new(local_time(m.started_at)).monospace();
                                    if ui
                                        .selectable_label(self.selected == Some(i), time)
                                        .clicked()
                                    {
                                        clicked = Some(i);
                                    }
                                    ui.label(
                                        RichText::new(m.model.as_deref().unwrap_or("?"))
                                            .color(p.accent),
                                    );
                                    badge(
                                        ui,
                                        m.status.to_string(),
                                        theme::status_color(&p, m.status),
                                    );
                                    ui.label(
                                        RichText::new(format!("{} ms", m.duration_ms)).monospace(),
                                    );
                                    ui.label(
                                        RichText::new(match (m.input_tokens, m.output_tokens) {
                                            (Some(a), Some(b)) => format!("{a} → {b}"),
                                            _ => "–".into(),
                                        })
                                        .monospace()
                                        .color(p.muted),
                                    );
                                    ui.label(
                                        RichText::new(m.url.split('?').next().unwrap_or(""))
                                            .monospace()
                                            .small()
                                            .color(p.muted),
                                    );
                                    ui.end_row();
                                }
                                Row::Note { at, text, kind } => {
                                    if *kind == NoteKind::Housekeeping && self.hide_housekeeping {
                                        continue;
                                    }
                                    let (color, tag) = match kind {
                                        NoteKind::Housekeeping => (p.muted, None),
                                        NoteKind::Warning => (p.warn, Some("warning")),
                                        NoteKind::Error => (p.error, Some("error")),
                                        NoteKind::Tool { ok: true } => {
                                            (p.accent, Some("containers"))
                                        }
                                        NoteKind::Tool { ok: false } => {
                                            (p.warn, Some("containers"))
                                        }
                                    };
                                    ui.label(
                                        RichText::new(local_time(*at)).monospace().color(color),
                                    );
                                    ui.horizontal(|ui| {
                                        if let Some(tag) = tag {
                                            badge(ui, tag, color);
                                        }
                                        ui.label(RichText::new(text).color(color).small());
                                    });
                                    ui.end_row();
                                }
                            }
                        }
                    });
            });

        if let Some(i) = clicked {
            self.selected = Some(i);
            if let Row::Capture(m) = &self.rows[i] {
                let data = load_normalised(&dir, m).map_err(|e| format!("{e:#}"));
                self.viewer = Some(Viewer {
                    meta: m.clone(),
                    log_dir: dir,
                    data,
                });
            }
        }
    }
}

impl eframe::App for App {
    fn on_exit(&mut self) {
        self.sandbox_on_exit();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_events();
        self.drain_sandbox();
        let p = pal(ui);
        egui::Panel::top("header")
            .frame(
                Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .inner_margin(Margin::symmetric(14, 8)),
            )
            .show_separator_line(false)
            .show(ui, |ui| self.header_ui(ui));
        egui::Panel::left("setup")
            .resizable(true)
            .default_size(400.0)
            .show_separator_line(false)
            .frame(Frame::new().fill(p.bg).inner_margin(Margin {
                left: 12,
                right: 4,
                top: 12,
                bottom: 12,
            }))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.setup_ui(ui));
            });
        let icon = self.icon.clone();
        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(12))
            .show(ui, |ui| {
                egui::Panel::top("requests")
                    .resizable(true)
                    .default_size(280.0)
                    .show_separator_line(false)
                    .frame(theme::card_frame(&p).outer_margin(Margin { bottom: 10, ..Margin::ZERO }))
                    .show(ui, |ui| self.requests_ui(ui));
                egui::CentralPanel::default()
                    .frame(theme::card_frame(&p))
                    .show(ui, |ui| match &self.viewer {
                        Some(v) => {
                            if let Some(msg) = viewer::show(ui, v) {
                                self.message = Some((true, msg));
                            }
                        }
                        None => empty_state(
                            ui,
                            icon.as_ref(),
                            "Nothing selected",
                            "Select a request to see what the agent sent and what the model replied.",
                        ),
                    });
            });
    }
}

fn local_time(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local).format("%H:%M:%S").to_string()
}

/// A folder path with Choose / Open / Reset buttons. Returns true when it changed.
fn folder_row(ui: &mut egui::Ui, path: &mut Option<PathBuf>, placeholder: &str, id: &str) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        if ui.button("Choose…").clicked() {
            let mut dialog = rfd::FileDialog::new();
            if let Some(p) = path.as_ref() {
                dialog = dialog.set_directory(p);
            }
            if let Some(p) = dialog.pick_folder() {
                *path = Some(p);
                changed = true;
            }
        }
        if path.is_some() && ui.small_button("✕").on_hover_text("Reset").clicked() {
            *path = None;
            changed = true;
        }
        let text = path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| placeholder.to_string());
        ui.push_id(id, |ui| {
            ui.add(egui::Label::new(RichText::new(text).monospace().small()).truncate())
        });
    });
    changed
}

/// A centred placeholder with the app icon, a title and a hint.
fn empty_state(ui: &mut egui::Ui, icon: Option<&egui::TextureHandle>, title: &str, hint: &str) {
    let p = pal(ui);
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.3).clamp(12.0, 120.0));
        if let Some(tex) = icon {
            ui.add(
                egui::Image::new(egui::load::SizedTexture::new(tex.id(), [44.0, 44.0]))
                    .tint(egui::Color32::from_white_alpha(150)),
            );
            ui.add_space(4.0);
        }
        ui.label(RichText::new(title).size(16.0).strong().color(p.strong));
        ui.label(RichText::new(hint).color(p.muted));
    });
}

/// Read-only, selectable monospace text in a framed box, with a Copy button.
pub(crate) fn code_box(ui: &mut egui::Ui, text: &str, id: &str) {
    let p = pal(ui);
    ui.push_id(id, |ui| {
        Frame::new()
            .fill(p.code_bg)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(8)
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                // Right to left: the Copy button takes its width first, the text gets the rest,
                // so the row never asks for more than the panel has.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    if ui
                        .small_button("Copy")
                        .on_hover_text("Copy to clipboard")
                        .clicked()
                    {
                        ui.ctx().copy_text(text.to_string());
                    }
                    let mut t = text;
                    ui.add(
                        egui::TextEdit::multiline(&mut t)
                            .code_editor()
                            .frame(Frame::NONE)
                            .desired_rows(1)
                            .desired_width(ui.available_width()),
                    );
                });
            });
    });
}
