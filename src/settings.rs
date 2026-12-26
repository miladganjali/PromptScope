//! Settings saved between runs (OS config folder, `settings.json`). A company-proxy password
//! is never written to disk.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::agents::Values;
use crate::net::{CompanyProxy, strip_password};

pub const DEFAULT_PORT: u16 = 8787;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub agent_id: Option<String>,
    pub provider_id: Option<String>,
    pub values: Values,
    pub port: u16,
    pub log_dir: Option<PathBuf>,
    /// The project shown (`projects.rs`); the fields for the agent, the account, the port and
    /// where it runs are this project's.
    pub project_dir: Option<PathBuf>,
    /// Every project opened so far, with its choices.
    pub projects: Vec<crate::projects::Entry>,
    pub company_proxy: CompanyProxy,
    /// Dark window theme (the default) or light.
    pub dark: bool,
    /// Port of the sandbox's intercept proxy, on 127.0.0.1.
    pub sandbox_proxy_port: u16,
    /// Port of the sandbox desktop (noVNC), on 127.0.0.1.
    pub sandbox_desktop_port: u16,
    /// Hosts the sandbox reaches without decryption (e.g. apps that pin certificates).
    pub passthrough_hosts: Vec<String>,
    /// Extra apt packages, or `npm:<package>`, added to the sandbox image.
    pub extra_packages: Vec<String>,
    /// Terminal only or full desktop. `None` until decided: see `resolve_sandbox_kind`.
    pub sandbox_kind: Option<crate::sandbox::SandboxKind>,
    /// The user's bash script, run as root at the end of the sandbox image build.
    pub build_script: String,
    /// Send everything copied on this computer to the sandbox's clipboard (off: only on a click).
    pub clipboard_auto_sync: bool,
    /// The terminal "Open terminal" uses on Windows (`launch::Terminal::id`). None: PowerShell.
    pub terminal: Option<String>,
    /// Project containers (Docker Compose) that sandbox agents may manage, per project folder.
    pub containers: crate::compose::PerProject,
    /// The window shows the sandbox steps (the default) or those for an agent on this
    /// computer.
    pub run_in_sandbox: bool,
    /// Prices that win over the built-in ones, for the usage totals.
    pub prices: Vec<crate::prices::PriceOverride>,
    /// Named Claude Code / Codex sign-ins, each with its own folders.
    pub accounts: Vec<crate::accounts::Account>,
    /// The slug of the account last chosen; `None` is the usual sign-in.
    pub account: Option<String>,
    /// Installed plugins (`plugins.rs`). Their secrets are in the OS credential store.
    pub plugins: Vec<crate::plugins::PluginEntry>,
    /// Agents in the sandbox tell this computer when they finish or wait for the user.
    pub notify_agents: bool,
    /// Agents in the sandbox may use this computer's microphone (while they listen).
    pub sandbox_mic: bool,
    /// Shorten the output of agents' commands with rtk: in the sandbox, and here if rtk is
    /// installed (`shorten.rs`).
    pub shorten_output: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            agent_id: None,
            provider_id: None,
            values: Values::new(),
            port: DEFAULT_PORT,
            log_dir: None,
            project_dir: None,
            projects: vec![],
            company_proxy: CompanyProxy::Auto,
            dark: true,
            sandbox_proxy_port: crate::sandbox::DEFAULT_PROXY_PORT,
            sandbox_desktop_port: crate::sandbox::DEFAULT_DESKTOP_PORT,
            passthrough_hosts: vec![],
            extra_packages: vec![],
            sandbox_kind: None,
            build_script: String::new(),
            clipboard_auto_sync: false,
            terminal: None,
            containers: Default::default(),
            run_in_sandbox: true,
            prices: vec![],
            accounts: vec![],
            account: None,
            plugins: vec![],
            notify_agents: true,
            sandbox_mic: false,
            shorten_output: false,
        }
    }
}

fn project_dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", "PromptScope")
}

pub fn settings_path() -> Option<PathBuf> {
    project_dirs().map(|d| d.config_dir().join("settings.json"))
}

/// Where installed plugins are kept, one folder each.
pub fn plugins_dir() -> PathBuf {
    project_dirs()
        .map(|d| d.config_dir().join("plugins"))
        .unwrap_or_else(|| PathBuf::from("plugins"))
}

/// The app's data folder (captures, the sandbox CA).
pub fn data_dir() -> PathBuf {
    project_dirs()
        .map(|d| d.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Where captures go unless the user picks another folder.
pub fn default_log_dir() -> PathBuf {
    project_dirs()
        .map(|d| d.data_dir().join("logs"))
        .unwrap_or_else(|| PathBuf::from("request-logs"))
}

impl Settings {
    pub fn load() -> Self {
        let mut s: Self = settings_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        s.sync_project();
        s
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = settings_path() else {
            return Ok(());
        };
        let mut copy = self.clone();
        copy.sync_project();
        if let CompanyProxy::Manual { url } = &copy.company_proxy {
            copy.company_proxy = CompanyProxy::Manual {
                url: strip_password(url),
            };
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(&copy)? + "\n")?;
        Ok(())
    }

    /// What the sandbox image is made of.
    pub fn image_spec(&self) -> crate::sandbox::ImageSpec {
        crate::sandbox::ImageSpec {
            kind: self.sandbox_kind.unwrap_or_default(),
            extra_packages: self.extra_packages.clone(),
            build_script: self.build_script.clone(),
        }
    }

    /// Choose the sandbox kind once, for settings from before there was a choice: someone
    /// who already has a sandbox image keeps the desktop they know, others get the terminal.
    /// Returns true when it chose (save then). Asks Docker, so it waits while Docker is
    /// not running.
    pub fn resolve_sandbox_kind(&mut self) -> bool {
        if self.sandbox_kind.is_some() {
            return false;
        }
        match crate::sandbox::has_desktop_image() {
            Some(true) => self.sandbox_kind = Some(crate::sandbox::SandboxKind::Desktop),
            Some(false) => self.sandbox_kind = Some(crate::sandbox::SandboxKind::Terminal),
            None => return false,
        }
        true
    }

    /// The containers settings of the current project folder.
    pub fn containers(&self) -> crate::compose::ProjectContainers {
        self.project_dir
            .as_deref()
            .map(|d| self.containers_of(d))
            .unwrap_or_default()
    }

    /// Change the containers settings of the current project folder.
    pub fn set_containers(&mut self, pc: crate::compose::ProjectContainers) {
        if let Some(d) = self.project_dir.clone() {
            self.set_containers_of(&d, pc);
        }
    }

    pub fn set_containers_of(&mut self, dir: &Path, pc: crate::compose::ProjectContainers) {
        self.containers.insert(crate::compose::key(dir), pc);
    }

    /// The chosen account, if it still exists.
    pub fn current_account(&self) -> Option<&crate::accounts::Account> {
        let slug = self.account.as_deref()?;
        self.accounts.iter().find(|a| a.slug == slug)
    }

    pub fn log_dir(&self) -> PathBuf {
        self.log_dir.clone().unwrap_or_else(default_log_dir)
    }
}
