//! The catalogue of AI coding agents the logger can sit in front of.
//!
//! Each agent has one or more providers (where its model traffic normally goes). For each
//! provider we know the real upstream to forward to, and how to point the agent at the
//! logger instead (env vars, CLI flags or a config file). Request paths are forwarded
//! verbatim, so the base URL given to the agent is `http://127.0.0.1:<port>` plus the same
//! path prefix it would use with the real upstream.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Context, Result, bail};

pub type Values = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    pub https: bool,
    pub host: String,
    pub port: u16,
}

impl Upstream {
    pub fn https(host: &str) -> Self {
        Self {
            https: true,
            host: host.to_string(),
            port: 443,
        }
    }

    /// e.g. `https://api.anthropic.com` (port left out when it is the default).
    pub fn base_url(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        let default = if self.https { 443 } else { 80 };
        if self.port == default {
            format!("{scheme}://{}", self.host)
        } else {
            format!("{scheme}://{}:{}", self.host, self.port)
        }
    }
}

#[derive(Debug, Clone)]
pub struct SetupFile {
    pub path: String,
    pub content: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Setup {
    /// Environment variables to set before starting the agent.
    pub env: Vec<(String, String)>,
    /// The command that starts the agent. `None` when the user must start it themselves.
    pub command: Option<String>,
    /// Config-file snippets the user must add before starting the agent.
    pub files: Vec<SetupFile>,
    pub notes: Vec<String>,
}

pub struct ProviderInput {
    pub key: &'static str,
    pub message: &'static str,
    pub placeholder: &'static str,
    pub initial: &'static str,
}

pub struct Provider {
    pub id: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    /// Extra values the setup asks for (a Vertex region, a custom URL).
    pub inputs: &'static [ProviderInput],
    pub upstream: fn(&Values) -> Result<Upstream>,
    pub setup: fn(&str, &Values) -> Setup,
}

pub struct Agent {
    pub id: &'static str,
    pub label: &'static str,
    pub providers: Vec<Provider>,
    /// Set when the agent cannot be logged by a local proxy.
    pub unsupported: Option<&'static str>,
}

fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn command(c: &str) -> Option<String> {
    Some(c.to_string())
}

fn value<'a>(values: &'a Values, key: &str) -> Result<&'a str> {
    values
        .get(key)
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("missing value: {key}"))
}

/// Split a base URL such as `http://localhost:11434/v1/` into upstream + path prefix (`/v1`).
pub fn parse_upstream_url(raw: &str) -> Result<(Upstream, String)> {
    let url = reqwest::Url::parse(raw.trim()).context("not a valid URL")?;
    let https = match url.scheme() {
        "https" => true,
        "http" => false,
        _ => bail!("URL must start with http:// or https://"),
    };
    let host = url.host_str().context("URL has no host")?.to_string();
    let port = url
        .port_or_known_default()
        .unwrap_or(if https { 443 } else { 80 });
    Ok((
        Upstream { https, host, port },
        url.path().trim_end_matches('/').to_string(),
    ))
}

const NOT_LOCAL: &str =
    "builds the system prompt on its own servers, so a local proxy never sees it.";

const VERTEX_INPUTS: &[ProviderInput] = &[ProviderInput {
    key: "region",
    message: "Vertex region (the value of CLOUD_ML_REGION)",
    placeholder: "us-east5",
    initial: "us-east5",
}];

const CUSTOM_INPUTS: &[ProviderInput] = &[ProviderInput {
    key: "customUrl",
    message: "The base URL your agent normally talks to",
    placeholder: "https://api.example.com/v1",
    initial: "",
}];

fn opencode_file(provider: &str, base: &str) -> SetupFile {
    let json = serde_json::json!({
        "$schema": "https://opencode.ai/config.json",
        "provider": { provider: { "options": { "baseURL": format!("{base}/v1") } } }
    });
    SetupFile {
        path: "opencode.json (in your project folder)".into(),
        content: serde_json::to_string_pretty(&json).unwrap_or_default(),
        note: Some("Delete it again when you stop logging.".into()),
    }
}

fn copilot(
    id: &'static str,
    label: &'static str,
    upstream: fn(&Values) -> Result<Upstream>,
) -> Provider {
    Provider {
        id,
        label,
        hint: "",
        inputs: &[],
        upstream,
        setup: |base, _| Setup {
            env: env(&[("COPILOT_API_URL", base)]),
            command: command("copilot"),
            ..Default::default()
        },
    }
}

pub static AGENTS: LazyLock<Vec<Agent>> = LazyLock::new(|| {
    vec![
        Agent {
            id: "claude-code",
            label: "Claude Code",
            unsupported: None,
            providers: vec![
                Provider {
                    id: "anthropic",
                    label: "Anthropic API / Claude subscription login",
                    hint: "the default: api.anthropic.com",
                    inputs: &[],
                    upstream: |_| Ok(Upstream::https("api.anthropic.com")),
                    setup: |base, _| {
                        Setup {
                        env: env(&[("ANTHROPIC_BASE_URL", base), ("ENABLE_TOOL_SEARCH", "true")]),
                        command: command("claude"),
                        notes: vec!["ENABLE_TOOL_SEARCH=true keeps tool search on: Claude Code turns it off by default when the base URL is not Anthropic's.".into()],
                        ..Default::default()
                    }
                    },
                },
                Provider {
                    id: "vertex",
                    label: "Google Vertex AI",
                    hint: "only if you already run Claude Code with CLAUDE_CODE_USE_VERTEX=1",
                    inputs: VERTEX_INPUTS,
                    upstream: |v| {
                        let region = value(v, "region")?;
                        Ok(Upstream::https(&if region == "global" {
                            "aiplatform.googleapis.com".to_string()
                        } else {
                            format!("{region}-aiplatform.googleapis.com")
                        }))
                    },
                    setup: |base, _| {
                        Setup {
                        env: env(&[("ANTHROPIC_VERTEX_BASE_URL", &format!("{base}/v1")), ("ENABLE_TOOL_SEARCH", "true")]),
                        command: command("claude"),
                        notes: vec!["CLAUDE_CODE_USE_VERTEX=1, CLOUD_ML_REGION and ANTHROPIC_VERTEX_PROJECT_ID must already be set.".into()],
                        ..Default::default()
                    }
                    },
                },
            ],
        },
        Agent {
            id: "codex",
            label: "OpenAI Codex CLI",
            unsupported: None,
            providers: vec![
                Provider {
                    id: "chatgpt",
                    label: "ChatGPT login",
                    hint: "chatgpt.com/backend-api/codex",
                    inputs: &[],
                    upstream: |_| Ok(Upstream::https("chatgpt.com")),
                    setup: |base, _| Setup {
                        command: Some(format!("codex -c openai_base_url={base}/backend-api/codex")),
                        ..Default::default()
                    },
                },
                Provider {
                    id: "openai-api",
                    label: "OpenAI API key",
                    hint: "api.openai.com",
                    inputs: &[],
                    upstream: |_| Ok(Upstream::https("api.openai.com")),
                    setup: |base, _| Setup {
                        command: Some(format!("codex -c openai_base_url={base}/v1")),
                        ..Default::default()
                    },
                },
            ],
        },
        Agent {
            id: "gemini-cli",
            label: "Gemini CLI",
            unsupported: None,
            providers: vec![
                Provider {
                    id: "google-login",
                    label: "Login with Google",
                    hint: "cloudcode-pa.googleapis.com",
                    inputs: &[],
                    upstream: |_| Ok(Upstream::https("cloudcode-pa.googleapis.com")),
                    setup: |base, _| Setup {
                        env: env(&[("CODE_ASSIST_ENDPOINT", base)]),
                        command: command("gemini"),
                        ..Default::default()
                    },
                },
                Provider {
                    id: "api-key",
                    label: "Gemini API key",
                    hint: "generativelanguage.googleapis.com",
                    inputs: &[],
                    upstream: |_| Ok(Upstream::https("generativelanguage.googleapis.com")),
                    setup: |base, _| Setup {
                        env: env(&[("GOOGLE_GEMINI_BASE_URL", base)]),
                        command: command("gemini"),
                        ..Default::default()
                    },
                },
            ],
        },
        Agent {
            id: "copilot",
            label: "GitHub Copilot CLI",
            unsupported: None,
            providers: vec![
                copilot("individual", "Copilot Individual / Pro", |_| {
                    Ok(Upstream::https("api.githubcopilot.com"))
                }),
                copilot("business", "Copilot Business", |_| {
                    Ok(Upstream::https("api.business.githubcopilot.com"))
                }),
                copilot("enterprise", "Copilot Enterprise", |_| {
                    Ok(Upstream::https("api.enterprise.githubcopilot.com"))
                }),
            ],
        },
        Agent {
            id: "opencode",
            label: "OpenCode",
            unsupported: None,
            providers: vec![
                Provider {
                    id: "anthropic",
                    label: "Anthropic",
                    hint: "",
                    inputs: &[],
                    upstream: |_| Ok(Upstream::https("api.anthropic.com")),
                    setup: |base, _| Setup {
                        command: command("opencode"),
                        files: vec![opencode_file("anthropic", base)],
                        ..Default::default()
                    },
                },
                Provider {
                    id: "openai",
                    label: "OpenAI",
                    hint: "",
                    inputs: &[],
                    upstream: |_| Ok(Upstream::https("api.openai.com")),
                    setup: |base, _| Setup {
                        command: command("opencode"),
                        files: vec![opencode_file("openai", base)],
                        ..Default::default()
                    },
                },
            ],
        },
        Agent {
            id: "mistral-vibe",
            label: "Mistral Vibe",
            unsupported: None,
            providers: vec![Provider {
                id: "mistral",
                label: "Mistral API",
                hint: "",
                inputs: &[],
                upstream: |_| Ok(Upstream::https("api.mistral.ai")),
                setup: |base, _| {
                    Setup {
                    command: command("vibe"),
                    files: vec![SetupFile {
                        path: "~/.vibe/config.toml".into(),
                        content: format!("[[providers]]\nname = \"mistral\"\napi_base = \"{base}/v1\"\napi_key_env_var = \"MISTRAL_API_KEY\""),
                        note: Some("Replace the existing mistral provider block; put the old api_base back when you are done.".into()),
                    }],
                    ..Default::default()
                }
                },
            }],
        },
        Agent {
            id: "custom",
            label: "Other agent (custom base URL)",
            unsupported: None,
            providers: vec![Provider {
                id: "custom",
                label: "Custom upstream",
                hint: "",
                inputs: CUSTOM_INPUTS,
                upstream: |v| Ok(parse_upstream_url(value(v, "customUrl")?)?.0),
                setup: |base, v| {
                    let path = v
                        .get("customUrl")
                        .and_then(|u| parse_upstream_url(u).ok())
                        .map(|(_, p)| p)
                        .unwrap_or_default();
                    Setup {
                        command: None,
                        notes: vec![
                            format!("Point your agent's base URL setting at {base}{path}"),
                            "Only Anthropic Messages, OpenAI Chat Completions, OpenAI Responses and Gemini requests are captured; other traffic is forwarded but not logged.".into(),
                        ],
                        ..Default::default()
                    }
                },
            }],
        },
        Agent {
            id: "cursor",
            label: "Cursor CLI",
            providers: vec![],
            unsupported: Some(NOT_LOCAL),
        },
        Agent {
            id: "amp",
            label: "Amp",
            providers: vec![],
            unsupported: Some(NOT_LOCAL),
        },
    ]
});

pub fn find_agent(id: &str) -> Option<&'static Agent> {
    AGENTS.iter().find(|a| a.id == id)
}

pub fn find_provider<'a>(agent: &'a Agent, id: &str) -> Option<&'a Provider> {
    agent.providers.iter().find(|p| p.id == id)
}

/// Look up a supported agent + provider pair and check the required inputs are present.
pub fn resolve(
    agent_id: &str,
    provider_id: &str,
    values: &Values,
) -> Result<(&'static Agent, &'static Provider)> {
    let agent = find_agent(agent_id)
        .with_context(|| format!("unknown agent '{agent_id}' (see `promptscope agents`)"))?;
    if let Some(reason) = agent.unsupported {
        bail!("{} can't be logged: it {reason}", agent.label);
    }
    let provider = find_provider(agent, provider_id).with_context(|| {
        format!(
            "unknown provider '{provider_id}' for {} (see `promptscope agents`)",
            agent.label
        )
    })?;
    for input in provider.inputs {
        value(values, input.key)?;
    }
    (provider.upstream)(values)?;
    Ok((agent, provider))
}

fn ps_quote(v: &str) -> String {
    format!("\"{}\"", v.replace('`', "``").replace('"', "`\""))
}

fn sh_quote(v: &str) -> String {
    if v.chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./:=,@".contains(c))
    {
        v.to_string()
    } else {
        format!("'{}'", v.replace('\'', "'\\''"))
    }
}

/// Copy-pasteable commands for PowerShell and for bash/zsh.
pub fn setup_commands(setup: &Setup) -> (String, String) {
    let cmd = setup
        .command
        .clone()
        .unwrap_or_else(|| "<start your agent>".into());
    let ps: Vec<String> = setup
        .env
        .iter()
        .map(|(k, v)| format!("$env:{k}={}", ps_quote(v)))
        .chain([cmd.clone()])
        .collect();
    let sh: Vec<String> = setup
        .env
        .iter()
        .map(|(k, v)| format!("{k}={}", sh_quote(v)))
        .chain([cmd])
        .collect();
    (ps.join("; "), sh.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_commands() {
        let s = Setup {
            env: env(&[("A", "1"), ("B", "x y")]),
            command: command("claude"),
            ..Default::default()
        };
        let (ps, sh) = setup_commands(&s);
        assert_eq!(ps, r#"$env:A="1"; $env:B="x y"; claude"#);
        assert_eq!(sh, "A=1 B='x y' claude");
    }

    #[test]
    fn parses_custom_urls() {
        let (up, path) = parse_upstream_url("http://localhost:11434/v1/").unwrap();
        assert_eq!(
            up,
            Upstream {
                https: false,
                host: "localhost".into(),
                port: 11434
            }
        );
        assert_eq!(path, "/v1");
        assert!(parse_upstream_url("ftp://x").is_err());
    }

    #[test]
    fn every_supported_agent_resolves() {
        for agent in AGENTS.iter().filter(|a| a.unsupported.is_none()) {
            for p in &agent.providers {
                let mut v = Values::new();
                v.insert("region".into(), "us-east5".into());
                v.insert("customUrl".into(), "https://api.example.com/v1".into());
                assert!(
                    resolve(agent.id, p.id, &v).is_ok(),
                    "{} / {}",
                    agent.id,
                    p.id
                );
            }
        }
        assert!(resolve("cursor", "x", &Values::new()).is_err());
    }
}
