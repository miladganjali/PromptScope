//! The window: where the agent runs and its steps on the left, the live request list on
//! the right with the request viewer below it, and a Settings window for what is set once.

mod accounts_ui;
mod chart_ui;
mod containers_ui;
mod help_ui;
mod host_ui;
mod plugins_ui;
mod projects_ui;
mod sandbox_ui;
mod theme;
mod usage_ui;
mod viewer;

use std::collections::BTreeMap;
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

/// What the right side shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Requests,
    Usage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProxyMode {
    Auto,
    Manual,
    Off,
}

// Almost every row is a capture, so boxing them would only add indirection.
#[allow(clippy::large_enum_variant)]
enum Row {
    Capture(Meta),
    Note {
        at: DateTime<Utc>,
        text: String,
        kind: NoteKind,
        /// The project folder it is about, when known.
        project: Option<String>,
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
    /// An agent in the sandbox finished or waits for the user.
    Agent,
}

fn call_row(c: &crate::mcp::Call) -> Row {
    Row::Note {
        at: c.at,
        text: c.text(),
        kind: NoteKind::Tool { ok: c.ok },
        project: c.project.clone(),
    }
}

/// Whether the list shows a row when it is limited to one project's folder. Notes that name
/// no project stay: they may be about it.
fn row_in(row: &Row, only: Option<&str>) -> bool {
    let Some(only) = only else {
        return true;
    };
    match row {
        Row::Capture(m) => m.project.as_deref() == Some(only),
        Row::Note { project, .. } => project.as_deref().is_none_or(|p| p == only),
    }
}

/// A logger for an agent on this computer.
struct Running {
    /// The project's name, for the status.
    project: String,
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
    /// By project folder (`compose::key`; empty when no project is chosen).
    loggers: BTreeMap<String, Running>,
    projects_ui: projects_ui::ProjectsState,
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
    show_settings: bool,
    show_about: bool,
    /// Open the Prices section the next time the Settings window opens.
    show_prices: bool,
    tab: Tab,
    usage: usage_ui::UsageState,
    session_filter: Option<usage_ui::SessionFilter>,
    host: host_ui::HostState,
    accounts_ui: accounts_ui::AccountsState,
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
            loggers: Default::default(),
            projects_ui: Default::default(),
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
            show_settings: false,
            show_about: false,
            show_prices: false,
            tab: Tab::Requests,
            usage: Default::default(),
            session_filter: None,
            host: Default::default(),
            accounts_ui: Default::default(),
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
        app.host_watch();
        app
    }

    fn log_dir(&self) -> PathBuf {
        self.settings.log_dir()
    }

    /// Where the shown captures are: a logger's folder while one runs, else the setting.
    fn shown_log_dir(&self) -> PathBuf {
        self.loggers
            .values()
            .next()
            .map(|r| r.log_dir.clone())
            .unwrap_or_else(|| self.log_dir())
    }

    fn capture_count(&self, only: Option<&str>) -> usize {
        self.rows
            .iter()
            .filter(|r| matches!(r, Row::Capture(_)) && row_in(r, only))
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
            ui.label(RichText::new(concat!("v", env!("CARGO_PKG_VERSION"))).color(p.muted));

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
                            .min_size(egui::vec2(32.0, 28.0)),
                    )
                    .on_hover_text(tip)
                    .clicked()
                {
                    self.settings.dark = !dark;
                    theme::apply(ui.ctx(), self.settings.dark);
                    self.save();
                }
                if ui
                    .add(egui::Button::new("Settings").min_size(egui::vec2(0.0, 28.0)))
                    .on_hover_text("Port, log folder, company proxy, reset the sandbox")
                    .clicked()
                {
                    self.show_settings = !self.show_settings;
                }
                self.help_menu(ui);
                ui.add_space(10.0);
                // One status for everything that runs.
                let mut any = false;
                if self.sandbox.mic_live() {
                    badge(ui, "● Sandbox is listening", p.error).on_hover_text(
                        "An agent in the sandbox is using your microphone. Turn off \"Let agents use my microphone\" to stop it.",
                    );
                }
                if self.sandbox.running() {
                    badge(ui, "● Sandbox is running", p.success)
                        .on_hover_text("Its model calls appear in the list");
                    any = true;
                }
                self.loggers_badge(ui);
                any |= !self.loggers.is_empty();
                if !any {
                    badge(ui, "Nothing is running", p.muted);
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
                let project = self.settings.project_dir.as_deref();
                self.keep_logger(Running {
                    project: project
                        .map(crate::projects::folder_name)
                        .unwrap_or_else(|| "No project".into()),
                    handle,
                    route: p.route(),
                    log_dir: p.log_dir.clone(),
                });
            }
            Err(e) => self.message = Some((true, format!("Could not start: {e:#}"))),
        }
    }

    fn stop(&mut self) {
        let dir = self.settings.project_dir.clone();
        if self.stop_logger(dir.as_deref()) {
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
                    project: None,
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
                    project: None,
                    kind: NoteKind::Error,
                },
                ProxyEvent::BurstSuppressed { at, key } => Row::Note {
                    at,
                    text: format!("{key} repeating fast; captures paused until it calms down"),
                    project: None,
                    kind: NoteKind::Warning,
                },
                ProxyEvent::WriteError { at, message } => Row::Note {
                    at,
                    text: format!("could not write capture: {message}"),
                    project: None,
                    kind: NoteKind::Error,
                },
                ProxyEvent::ToolCall(c) => {
                    self.sandbox_tool_called(&c.tool, c.project.as_deref());
                    call_row(&c)
                }
                ProxyEvent::Microphone(e) => Row::Note {
                    at: e.at(),
                    text: e.text(),
                    project: None,
                    kind: match e {
                        crate::mic::Event::Refused { .. } => NoteKind::Warning,
                        crate::mic::Event::Failed { .. } => NoteKind::Error,
                        _ => NoteKind::Agent,
                    },
                },
                ProxyEvent::AgentNotice(n) => {
                    // The desktop notification is shown already; also flash the taskbar.
                    self.ctx
                        .send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                            egui::UserAttentionType::Informational,
                        ));
                    Row::Note {
                        at: n.at,
                        text: n.text(),
                        project: None,
                        kind: NoteKind::Agent,
                    }
                }
            };
            self.rows.push(row);
        }
    }

    // ------------------------------------------------------------ setup panel

    fn setup_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let sandbox = self.settings.run_in_sandbox;
        card(ui, |ui| {
            section_title(ui, "Where does the agent run?");
            ui.add_space(theme::S2);
            let w = (ui.available_width() - 4.0) / 2.0;
            if let Some(i) = theme::segmented(
                ui,
                &["In the sandbox", "On this computer"],
                if sandbox { 0 } else { 1 },
                w,
            ) {
                self.settings.run_in_sandbox = i == 0;
                self.save();
            }
            ui.add_space(theme::S1);
            theme::hint(
                ui,
                if sandbox {
                    "Recommended. The agent runs in a Docker box, and you see every call it makes."
                } else {
                    "The agent runs here as usual. Works only for agents that let you change their server address."
                },
            );
            // What runs in the other mode keeps running: say so, with a way back.
            let other = if sandbox {
                self.logger()
                    .is_some()
                    .then_some("Logging for an agent on this computer is running.")
            } else {
                self.shown_in_sandbox()
                    .is_some()
                    .then_some("This project is in the running sandbox.")
            };
            if let Some(text) = other {
                ui.add_space(theme::S2);
                theme::note(
                    ui,
                    &format!("{text} Switch back to use or stop it."),
                    p.accent,
                    p.text,
                );
            }
        });
        ui.add_space(theme::S3);
        if sandbox {
            card(ui, |ui| self.sandbox_ui(ui));
            // The extras, folded away: each row says how it stands.
            ui.add_space(theme::S3);
            card(ui, |ui| {
                section_title(ui, "More");
                theme::hint(ui, "Optional. What else the agents in the sandbox may use.");
                ui.add_space(theme::S2);
                if self.sandbox_ready() {
                    self.containers_ui(ui);
                    ui.separator();
                }
                // Installing plugins and their settings need no sandbox yet.
                self.plugins_ui(ui);
                if self.settings.project_dir.is_some() {
                    ui.separator();
                    self.host_ui(ui);
                }
            });
        } else {
            card(ui, |ui| self.local_ui(ui));
        }
    }

    /// The steps for an agent on this computer: agent and project, start logging, start
    /// the agent.
    fn local_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let running = self.logger().is_some();
        let agent_chosen = self
            .settings
            .agent_id
            .as_deref()
            .and_then(find_agent)
            .is_some();

        section_title(ui, "Get started");
        ui.add_space(theme::S2);
        theme::step(
            ui,
            1,
            "Agent and project",
            agent_chosen && self.settings.project_dir.is_some(),
        );
        ui.add_enabled_ui(!running, |ui| self.agent_fields_ui(ui));
        ui.add_space(4.0);
        ui.label(
            RichText::new("Project folder")
                .small()
                .strong()
                .color(p.muted),
        )
        .on_hover_text("Where \"Launch agent\" opens a terminal");
        let mut project = self.settings.project_dir.clone();
        if ui
            .add_enabled_ui(!running, |ui| {
                folder_row(ui, &mut project, "not set", "project")
            })
            .inner
        {
            self.replace_project(project);
        }

        ui.add_space(theme::S4);
        theme::step(ui, 2, "Start logging", running);
        let size = egui::vec2(ui.available_width(), theme::BUTTON_H);
        if running {
            if ui
                .add(theme::danger_button(&p, "Stop logging").min_size(size))
                .clicked()
            {
                self.stop();
            }
        } else if ui
            .add_enabled(
                agent_chosen,
                primary_button(&p, "Start logging").min_size(size),
            )
            .on_disabled_hover_text("Choose an agent first")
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

        ui.add_space(theme::S4);
        theme::step(ui, 3, "Start your agent", false);
        if !agent_chosen {
            theme::hint(ui, "Choose an agent in step 1 to see how to start it.");
            return;
        }
        self.sync_proxy_setting();
        match plan(&self.settings, &self.env) {
            Ok(plan) => self.agent_ui(ui, &plan),
            Err(e) => theme::note(ui, &format!("{e:#}"), p.warn, p.text),
        }
    }

    /// Agent, sign-in and the sign-in's own fields.
    fn agent_fields_ui(&mut self, ui: &mut egui::Ui) {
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
            });
    }

    /// Settings that are set once: a window opened from the header.
    fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 70.0])
            .show(ctx, |ui| {
                let p = pal(ui);
                let busy = !self.loggers.is_empty() || self.sandbox.running();
                section_title(ui, "Logging");
                ui.add_enabled_ui(self.logger().is_none(), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Port").color(p.muted))
                            .on_hover_text("Where an agent on this computer sends its calls. Each project has its own port.");
                        if ui
                            .add(egui::DragValue::new(&mut self.settings.port).range(1..=65535))
                            .changed()
                        {
                            self.save();
                        }
                    });
                });
                ui.label(RichText::new("Log folder").small().strong().color(p.muted))
                    .on_hover_text("Where captures are written");
                let mut logs = self.settings.log_dir.clone();
                let default = default_log_dir().display().to_string();
                if ui
                    .add_enabled_ui(!busy, |ui| {
                        folder_row(ui, &mut logs, &format!("default: {default}"), "logs")
                    })
                    .inner
                {
                    self.settings.log_dir = logs;
                    self.save();
                    self.reload_rows();
                }

                ui.add_space(10.0);
                section_title(ui, "Company proxy");
                ui.label(
                    RichText::new("How PromptScope itself reaches the provider, for both ways of running an agent.")
                        .small()
                        .color(p.muted),
                );
                ui.add_enabled_ui(!busy, |ui| self.proxy_ui(ui));
                if busy {
                    ui.label(
                        RichText::new("Stop logging and the sandbox to change the log folder or the proxy.")
                            .small()
                            .weak(),
                    );
                }

                ui.add_space(10.0);
                section_title(ui, "Sandbox");
                self.sandbox_settings_ui(ui);

                ui.add_space(10.0);
                let prices = egui::CollapsingHeader::new(
                    RichText::new("Prices").small().strong().color(p.muted),
                )
                .id_salt("settings-prices");
                let prices = if std::mem::take(&mut self.show_prices) {
                    prices.open(Some(true))
                } else {
                    prices
                };
                prices.show(ui, |ui| self.prices_settings_ui(ui));

                ui.add_space(10.0);
                section_title(ui, "Settings file");
                ui.label(
                    RichText::new("Extra sandbox packages (extra_packages) and hosts the sandbox reaches without decryption (passthrough_hosts) are set in the settings file.")
                        .small()
                        .color(p.muted),
                );
                if let Some(path) = crate::settings::settings_path()
                    && ui.button("Open settings folder").on_hover_text(path.display().to_string()).clicked()
                    && let Some(dir) = path.parent()
                {
                    let _ = std::fs::create_dir_all(dir);
                    if let Err(e) = open_path(dir) {
                        self.message = Some((true, format!("{e:#}")));
                    }
                }
            });
        self.show_settings = open;
    }

    /// Auto / Manual / Off for the company proxy, with what it means.
    fn proxy_ui(&mut self, ui: &mut egui::Ui) {
        let modes = [ProxyMode::Auto, ProxyMode::Manual, ProxyMode::Off];
        let chosen = modes.iter().position(|m| *m == self.mode).unwrap_or(0);
        if let Some(i) = theme::segmented(ui, &["Auto", "Manual", "Off"], chosen, 72.0) {
            self.mode = modes[i];
            self.sync_proxy_setting();
            self.save();
        }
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
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.manual_proxy)
                        .hint_text("http://user:password@proxy.company.com:8080")
                        .desired_width(f32::INFINITY),
                );
                if r.lost_focus() {
                    self.sync_proxy_setting();
                    self.save();
                }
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
        if crate::accounts::supports(p.agent.id) {
            self.account_picker(ui, "host", false);
            ui.add_space(6.0);
        }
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
        caption(ui, "PowerShell");
        code_box(ui, &ps, "ps");
        caption(ui, "Bash or zsh");
        code_box(ui, &sh, "sh");
        for n in &p.setup.notes {
            ui.label(RichText::new(format!("Note: {n}")).small().weak());
        }
        ui.add_space(8.0);
        self.terminal_picker(ui);
        let can_launch = self.logger().is_some() && self.settings.project_dir.is_some();
        let resp = ui.add_enabled(
            can_launch,
            primary_button(&pal(ui), "Open the agent in a terminal")
                .min_size(egui::vec2(ui.available_width(), theme::BUTTON_H)),
        );
        let resp = if self.logger().is_none() {
            resp.on_disabled_hover_text("Start the logger first")
        } else {
            resp.on_disabled_hover_text("Choose a project folder first")
        };
        if resp.clicked()
            && let Some(dir) = &self.settings.project_dir
        {
            self.message = Some(
                match p.prepare_account().and_then(|()| {
                    launch_agent(
                        dir,
                        &p.setup.env,
                        p.setup.command.as_deref(),
                        self.settings.terminal.as_deref(),
                    )
                }) {
                    Ok(term) => (false, format!("Opened {term} in {}", dir.display())),
                    Err(e) => (true, format!("{e:#}")),
                },
            );
        }
        ui.label(RichText::new("Agents read their base URL at startup, so restart the agent if it was already running.").small().weak());
    }

    // ------------------------------------------------------------ request list

    /// Open the capture at `i` in the viewer.
    fn select(&mut self, i: usize, dir: &std::path::Path) {
        self.selected = Some(i);
        if let Some(Row::Capture(m)) = self.rows.get(i) {
            let data = load_normalised(dir, m).map_err(|e| format!("{e:#}"));
            self.viewer = Some(Viewer {
                meta: m.clone(),
                log_dir: dir.to_path_buf(),
                data,
            });
        }
    }

    fn requests_ui(&mut self, ui: &mut egui::Ui) {
        let dir = self.shown_log_dir();
        let several = self.settings.projects.iter().filter(|e| e.open).count() > 1;
        let only = self
            .settings
            .project_dir
            .as_ref()
            .filter(|_| several && self.projects_ui.only_this)
            .map(|d| d.display().to_string());
        let only = only.as_deref();
        let p = pal(ui);
        // Wraps when the panel is narrow: the buttons move to a line of their own rather than
        // being drawn on top of the count.
        ui.horizontal_wrapped(|ui| {
            let n = self.capture_count(only);
            self.tabs_ui(ui);
            ui.add_space(6.0);
            match &self.session_filter {
                Some(f) => {
                    let shown = format!("{} of {n}", f.bases.len());
                    theme::wrapping(ui, "count", |ui| badge(ui, shown, p.accent));
                    if ui
                        .button(format!("{}  ✕", f.label))
                        .on_hover_text("Show every request again")
                        .clicked()
                    {
                        self.session_filter = None;
                    }
                }
                None => {
                    theme::wrapping(ui, "count", |ui| {
                        badge(ui, format!("{n} captured"), p.muted)
                    });
                    ui.add_space(6.0);
                    ui.checkbox(&mut self.hide_housekeeping, "Hide housekeeping")
                        .on_hover_text("Token counts and other calls that are not logged");
                    if several {
                        ui.add_space(6.0);
                        let labels = ["All projects", "This project"];
                        let chosen = self.projects_ui.only_this as usize;
                        if let Some(i) = theme::segmented(ui, &labels, chosen, 92.0) {
                            self.projects_ui.only_this = i == 1;
                        }
                    }
                }
            }
            theme::wrapping_right(ui, "buttons", |ui| {
                if ui
                    .button("⟳  Reload")
                    .on_hover_text("Read the captures in the log folder again")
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
        });
        ui.add_space(6.0);

        // Fixed columns; the path takes the rest. The heading stays put above the list.
        let mut cols = vec![
            ("Time", 78.0),
            ("From", 112.0),
            ("Model", 220.0),
            ("Status", 62.0),
            ("Duration", 84.0),
            ("Tokens in → out", 150.0),
        ];
        let show_project = several && only.is_none();
        if show_project {
            cols[2].1 = 160.0;
            cols[5].1 = 120.0;
            cols.push(("Project", 90.0));
        }
        let row_h = 26.0;
        let font = egui::TextStyle::Body.resolve(ui.style());
        let mono = egui::TextStyle::Monospace.resolve(ui.style());
        let small = egui::TextStyle::Small.resolve(ui.style());
        let cells = |rect: egui::Rect| -> Vec<egui::Rect> {
            let mut x = rect.left() + 10.0;
            let mut out = vec![];
            for (_, w) in &cols {
                out.push(egui::Rect::from_min_max(
                    egui::pos2(x, rect.top()),
                    egui::pos2((x + w - 8.0).min(rect.right()), rect.bottom()),
                ));
                x += w;
            }
            out.push(egui::Rect::from_min_max(
                egui::pos2(x.min(rect.right()), rect.top()),
                egui::pos2(rect.right() - 6.0, rect.bottom()),
            ));
            out
        };
        let (head, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 18.0), egui::Sense::hover());
        let names: Vec<&str> = cols.iter().map(|(n, _)| *n).chain(["Path"]).collect();
        for (cell, name) in cells(head).into_iter().zip(names) {
            ui.painter_at(cell).text(
                cell.left_center(),
                egui::Align2::LEFT_CENTER,
                name,
                small.clone(),
                p.muted,
            );
        }
        ui.painter().hline(
            head.x_range(),
            head.bottom() + 2.0,
            Stroke::new(1.0, p.border),
        );
        ui.add_space(4.0);

        // ↑ / ↓ move the selection when no text field has the keyboard.
        let typing = ui.ctx().memory(|m| m.focused().is_some());
        let step = if typing {
            0
        } else {
            ui.input(|i| {
                i.key_pressed(egui::Key::ArrowDown) as i32
                    - i.key_pressed(egui::Key::ArrowUp) as i32
            })
        };

        let mut clicked: Option<usize> = None;
        let mut scroll_to: Option<usize> = None;
        if step != 0 {
            let captures: Vec<usize> = self
                .rows
                .iter()
                .enumerate()
                .filter(|(_, r)| match (r, &self.session_filter) {
                    (Row::Capture(m), Some(f)) => f.bases.contains(&m.base),
                    (Row::Capture(_), None) => row_in(r, only),
                    _ => false,
                })
                .map(|(i, _)| i)
                .collect();
            let next = match self
                .selected
                .and_then(|s| captures.iter().position(|&c| c == s))
            {
                Some(pos) => captures.get((pos as i32 + step).max(0) as usize).copied(),
                None => captures.last().copied(),
            };
            if let Some(n) = next {
                clicked = Some(n);
                scroll_to = Some(n);
            }
        }

        let icon = self.icon.clone();
        let empty_hint = if self.settings.run_in_sandbox {
            "Start the sandbox on the left, then use an agent in its desktop."
        } else {
            "Start logging on the left, then start your agent with the command shown there."
        };
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if self.rows.is_empty() {
                    empty_state(ui, icon.as_ref(), "No calls yet", empty_hint);
                    return;
                }
                ui.spacing_mut().item_spacing.y = 1.0;
                let mut stripe = false;
                let filter = self.session_filter.as_ref();
                for (i, row) in self.rows.iter().enumerate() {
                    if let Some(f) = filter {
                        match row {
                            Row::Capture(m) if f.bases.contains(&m.base) => {}
                            _ => continue,
                        }
                    } else if !row_in(row, only) {
                        continue;
                    }
                    if let Row::Note {
                        kind: NoteKind::Housekeeping,
                        ..
                    } = row
                        && self.hide_housekeeping
                    {
                        continue;
                    }
                    stripe = !stripe;
                    let w = ui.available_width();
                    // Only the rows on screen are drawn: with thousands of captures, laying
                    // them all out every frame made the window lag behind the mouse and
                    // behind its own size. The others just take their room.
                    let h = if matches!(row, Row::Capture(_)) {
                        row_h
                    } else {
                        NOTE_H
                    };
                    let next = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(w, h));
                    if !ui.is_rect_visible(next) {
                        ui.add_space(h + ui.spacing().item_spacing.y);
                        if scroll_to == Some(i) {
                            ui.scroll_to_rect(next, None);
                        }
                        continue;
                    }
                    match row {
                        Row::Capture(m) => {
                            let (rect, resp) =
                                ui.allocate_exact_size(egui::vec2(w, row_h), egui::Sense::click());
                            let selected = self.selected == Some(i);
                            let fill = if selected {
                                theme::mix(p.surface, p.accent, 0.20)
                            } else if resp.hovered() {
                                theme::mix(p.surface, p.accent, 0.08)
                            } else if stripe {
                                p.surface
                            } else {
                                theme::mix(p.surface, p.raised, 0.7)
                            };
                            ui.painter().rect_filled(rect, 5, fill);
                            if selected {
                                ui.painter().rect_stroke(
                                    rect,
                                    5,
                                    Stroke::new(1.0, p.accent),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let c = cells(rect);
                            let text = |cell: egui::Rect, s: String, f: &egui::FontId, color| {
                                ui.painter_at(cell).text(
                                    cell.left_center(),
                                    egui::Align2::LEFT_CENTER,
                                    s,
                                    f.clone(),
                                    color,
                                );
                            };
                            text(c[0], local_time(m.started_at), &mono, p.text);
                            let (from, from_color) = if m.agent == "sandbox" {
                                ("Sandbox".to_string(), p.text)
                            } else {
                                (
                                    find_agent(&m.agent)
                                        .map(|a| a.label.to_string())
                                        .unwrap_or_else(|| m.agent.clone()),
                                    p.slate,
                                )
                            };
                            // The named account, after the agent: "Claude Code · Company".
                            let from = match &m.account {
                                Some(a) => format!(
                                    "{from} · {}",
                                    crate::accounts::label(&self.settings.accounts, Some(a))
                                ),
                                None => from,
                            };
                            text(c[1], from, &font, from_color);
                            text(
                                c[2],
                                m.model.clone().unwrap_or_else(|| "?".into()),
                                &font,
                                p.strong,
                            );
                            // Status as a small pill.
                            let color = theme::status_color(&p, m.status);
                            let g = ui.painter().layout_no_wrap(
                                m.status.to_string(),
                                small.clone(),
                                color,
                            );
                            let pill = egui::Rect::from_min_size(
                                egui::pos2(c[3].left(), rect.center().y - g.size().y / 2.0 - 2.0),
                                g.size() + egui::vec2(14.0, 4.0),
                            );
                            ui.painter()
                                .rect_filled(pill, 8, theme::mix(fill, color, 0.18));
                            ui.painter()
                                .galley(pill.min + egui::vec2(7.0, 2.0), g, color);
                            text(c[4], format!("{} ms", m.duration_ms), &mono, p.text);
                            text(
                                c[5],
                                match (m.input_tokens, m.output_tokens) {
                                    (Some(a), Some(b)) => format!("{a} → {b}"),
                                    _ => "–".into(),
                                },
                                &mono,
                                p.muted,
                            );
                            let project = m
                                .project
                                .as_deref()
                                .map(|d| crate::projects::folder_name(std::path::Path::new(d)));
                            let path = url_path(&m.url);
                            if show_project {
                                let name = project.clone().unwrap_or_else(|| "–".into());
                                text(c[6], name, &font, p.text);
                            }
                            text(c[c.len() - 1], path.to_string(), &mono, p.muted);
                            let resp = resp
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(format!(
                                    "{} {}\nProject: {}",
                                    m.method,
                                    m.url.split('?').next().unwrap_or(""),
                                    project.as_deref().unwrap_or("not recorded")
                                ));
                            if resp.clicked() {
                                clicked = Some(i);
                            }
                            if scroll_to == Some(i) {
                                ui.scroll_to_rect(rect, None);
                            }
                        }
                        Row::Note { at, text, kind, .. } => {
                            let (color, tag) = match kind {
                                NoteKind::Housekeeping => (p.muted, None),
                                NoteKind::Warning => (p.warn, Some("warning")),
                                NoteKind::Error => (p.error, Some("error")),
                                NoteKind::Tool { ok: true } => (p.accent, Some("containers")),
                                NoteKind::Tool { ok: false } => (p.warn, Some("containers")),
                                NoteKind::Agent => (p.accent, Some("agent")),
                            };
                            let (rect, resp) =
                                ui.allocate_exact_size(egui::vec2(w, NOTE_H), egui::Sense::hover());
                            let c = cells(rect);
                            ui.painter_at(c[0]).text(
                                c[0].left_center(),
                                egui::Align2::LEFT_CENTER,
                                local_time(*at),
                                mono.clone(),
                                color,
                            );
                            let rest = egui::Rect::from_min_max(
                                c[1].min,
                                egui::pos2(rect.right() - 6.0, rect.bottom()),
                            );
                            let painter = ui.painter_at(rest);
                            let mut x = rest.left();
                            if let Some(tag) = tag {
                                let g =
                                    painter.layout_no_wrap(tag.to_string(), small.clone(), color);
                                let pill = egui::Rect::from_min_size(
                                    egui::pos2(x, rect.center().y - g.size().y / 2.0 - 2.0),
                                    g.size() + egui::vec2(14.0, 4.0),
                                );
                                painter.rect_filled(pill, 8, theme::mix(p.surface, color, 0.16));
                                painter.galley(pill.min + egui::vec2(7.0, 2.0), g, color);
                                x = pill.right() + 8.0;
                            }
                            painter.text(
                                egui::pos2(x, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                text,
                                small.clone(),
                                color,
                            );
                            resp.on_hover_text(text.as_str());
                        }
                    }
                }
            });

        if let Some(i) = clicked {
            self.select(i, &dir);
        }
    }
}

/// The height of a note row in the Requests list (a capture row is 26).
const NOTE_H: f32 = 22.0;

/// The path of a URL, without the host and query: `/v1/messages`.
fn url_path(url: &str) -> &str {
    let u = url.split('?').next().unwrap_or("");
    match u.find("://") {
        Some(i) => {
            let rest = &u[i + 3..];
            rest.find('/').map(|j| &rest[j..]).unwrap_or("/")
        }
        None => u,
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
        if self.settings.projects.iter().any(|e| e.open) {
            egui::Panel::top("projects")
                .frame(
                    Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, p.border))
                        .inner_margin(Margin::symmetric(14, 6)),
                )
                .show_separator_line(false)
                .show(ui, |ui| self.projects_bar(ui));
        }
        egui::Panel::left("setup")
            .resizable(true)
            .default_size(420.0)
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
                if self.tab == Tab::Usage {
                    theme::card(ui, |ui| {
                        ui.set_min_size(ui.available_size());
                        self.usage_ui(ui);
                    });
                    return;
                }
                let h = ui.available_height();
                egui::Panel::top("requests")
                    .resizable(true)
                    .default_size((h * 0.42).max(220.0))
                    .min_size(140.0)
                    .show_separator_line(true)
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
                            "Pick a call",
                            "Click a call above, or use the arrow keys, to see what the agent sent and what came back.",
                        ),
                    });
            });
        let ctx = ui.ctx().clone();
        self.settings_window(&ctx);
        self.about_window(&ctx);
        self.projects_windows(&ctx);
        self.host_approval_window(&ctx);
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
impl App {
    /// "Opens in: [terminal]", on Windows, where the user picks the terminal to open.
    pub(super) fn terminal_picker(&mut self, ui: &mut egui::Ui) {
        use crate::launch::Terminal;
        let found = Terminal::available();
        if found.is_empty() {
            return;
        }
        let current = self
            .settings
            .terminal
            .as_deref()
            .and_then(Terminal::from_id)
            .filter(|t| found.contains(t))
            .unwrap_or(Terminal::PowerShell);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Opens in").small().color(pal(ui).muted));
            egui::ComboBox::from_id_salt(("terminal", ui.scope_id()))
                .selected_text(current.label())
                .show_ui(ui, |ui| {
                    for t in found {
                        if ui.selectable_label(*t == current, t.label()).clicked() && *t != current
                        {
                            self.settings.terminal = Some(t.id().to_string());
                            self.save();
                        }
                    }
                });
        });
    }
}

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
