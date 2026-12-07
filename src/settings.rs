//! Settings saved between runs (OS config folder, `settings.json`). A company-proxy password
//! is never written to disk.

use std::path::PathBuf;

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
    pub project_dir: Option<PathBuf>,
    pub company_proxy: CompanyProxy,
    /// Dark window theme (the default) or light.
    pub dark: bool,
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
            company_proxy: CompanyProxy::Auto,
            dark: true,
        }
    }
}

fn project_dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", "PromptScope")
}

pub fn settings_path() -> Option<PathBuf> {
    project_dirs().map(|d| d.config_dir().join("settings.json"))
}

/// Where captures go unless the user picks another folder.
pub fn default_log_dir() -> PathBuf {
    project_dirs()
        .map(|d| d.data_dir().join("logs"))
        .unwrap_or_else(|| PathBuf::from("request-logs"))
}

impl Settings {
    pub fn load() -> Self {
        settings_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = settings_path() else {
            return Ok(());
        };
        let mut copy = self.clone();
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

    pub fn log_dir(&self) -> PathBuf {
        self.log_dir.clone().unwrap_or_else(default_log_dir)
    }
}
