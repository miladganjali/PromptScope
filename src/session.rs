//! Turns saved settings into everything needed to run: upstream, company proxy, the agent's
//! setup (with NO_PROXY added when a company proxy is in use) and the proxy config.

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::agents::{self, Agent, Provider, Setup, Upstream};
use crate::net::{EnvMap, agent_no_proxy_env, redact_proxy_url, resolve_company_proxy};
use crate::proxy::ProxyConfig;
use crate::settings::Settings;

pub struct Plan {
    pub agent: &'static Agent,
    pub provider: &'static Provider,
    pub upstream: Upstream,
    pub company_proxy: Option<String>,
    pub setup: Setup,
    pub proxy_base: String,
    pub log_dir: PathBuf,
    pub port: u16,
    pub project: Option<PathBuf>,
}

impl Plan {
    pub fn proxy_config(&self) -> ProxyConfig {
        ProxyConfig {
            upstream: self.upstream.clone(),
            agent: self.agent.id.to_string(),
            log_dir: self.log_dir.clone(),
            company_proxy: self.company_proxy.clone(),
            port: self.port,
            project: self.project.clone(),
        }
    }

    /// "http://***@corp:8080 (company proxy)" or "direct connection".
    pub fn route(&self) -> String {
        match &self.company_proxy {
            Some(p) => format!("{} (company proxy)", redact_proxy_url(p)),
            None => "direct connection (no company proxy)".into(),
        }
    }
}

pub fn plan(settings: &Settings, env: &EnvMap) -> Result<Plan> {
    let agent_id = settings
        .agent_id
        .as_deref()
        .context("choose an agent first")?;
    let provider_id = settings
        .provider_id
        .as_deref()
        .context("choose how you sign in first")?;
    let (agent, provider) = agents::resolve(agent_id, provider_id, &settings.values)?;
    let upstream = (provider.upstream)(&settings.values)?;
    let company_proxy = resolve_company_proxy(&settings.company_proxy, &upstream, env);
    let proxy_base = format!("http://127.0.0.1:{}", settings.port);
    let mut setup = (provider.setup)(&proxy_base, &settings.values);
    if company_proxy.is_some() {
        // The agent must reach the logger on 127.0.0.1 directly, not through the company proxy.
        setup.env.extend(agent_no_proxy_env(env));
    }
    Ok(Plan {
        agent,
        provider,
        upstream,
        company_proxy,
        setup,
        proxy_base,
        log_dir: settings.log_dir(),
        port: settings.port,
        project: settings.project_dir.clone(),
    })
}
