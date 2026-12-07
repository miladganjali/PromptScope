//! Company / outbound proxy handling: reading HTTPS_PROXY / HTTP_PROXY / NO_PROXY, `.env`
//! loading, and hiding proxy passwords in anything we print.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agents::Upstream;

pub type EnvMap = BTreeMap<String, String>;

/// How the logger reaches the AI provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum CompanyProxy {
    /// Use HTTPS_PROXY / HTTP_PROXY / NO_PROXY from the shell or `.env`.
    #[default]
    Auto,
    /// Always use this proxy URL.
    Manual { url: String },
    /// Always connect directly.
    Off,
}

impl CompanyProxy {
    /// Parse a CLI value: `auto`, `off`, or a proxy URL.
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Self::Auto,
            "off" | "none" | "direct" => Self::Off,
            _ => Self::Manual {
                url: s.trim().to_string(),
            },
        }
    }
}

/// Load `.env` from the current folder, then from next to the executable. Variables already
/// set in the environment win. Returns the files that were read.
pub fn load_dotenv() -> Vec<PathBuf> {
    let mut candidates = vec![];
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(".env"));
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        candidates.push(dir.join(".env"));
    }
    candidates.dedup();
    candidates
        .into_iter()
        .filter(|p| p.is_file() && dotenvy::from_path(p).is_ok())
        .collect()
}

pub fn process_env() -> EnvMap {
    std::env::vars().collect()
}

fn get<'a>(env: &'a EnvMap, lower: &str) -> Option<&'a str> {
    env.get(lower)
        .or_else(|| env.get(&lower.to_ascii_uppercase()))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
}

fn host_matches_no_proxy(host: &str, no_proxy: Option<&str>) -> bool {
    let host = host.to_ascii_lowercase();
    no_proxy
        .unwrap_or("")
        .split([',', ' '])
        .filter(|e| !e.is_empty())
        .any(|entry| {
            if entry == "*" {
                return true;
            }
            let bare = entry.trim_start_matches("*.").trim_start_matches('.');
            let bare = bare
                .rsplit_once(':')
                .filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit()))
                .map_or(bare, |(h, _)| h);
            let bare = bare.to_ascii_lowercase();
            host == bare || host.ends_with(&format!(".{bare}"))
        })
}

/// The proxy that applies to this upstream according to the environment, honouring NO_PROXY.
pub fn outbound_proxy_for(upstream: &Upstream, env: &EnvMap) -> Option<String> {
    let proxy = if upstream.https {
        get(env, "https_proxy")
    } else {
        get(env, "http_proxy")
    }?;
    if host_matches_no_proxy(&upstream.host, get(env, "no_proxy")) {
        return None;
    }
    Some(proxy.to_string())
}

/// The proxy to use for this upstream given the user's choice.
pub fn resolve_company_proxy(
    mode: &CompanyProxy,
    upstream: &Upstream,
    env: &EnvMap,
) -> Option<String> {
    match mode {
        CompanyProxy::Auto => outbound_proxy_for(upstream, env),
        CompanyProxy::Manual { url } if !url.trim().is_empty() => Some(url.trim().to_string()),
        CompanyProxy::Manual { .. } | CompanyProxy::Off => None,
    }
}

/// Hide credentials in URLs: `http://user:pass@host` → `http://***@host`.
pub fn redact_proxy_url(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("//") {
        out.push_str(&rest[..i + 2]);
        rest = &rest[i + 2..];
        let end = rest
            .find(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == ')')
            .unwrap_or(rest.len());
        if let Some(at) = rest[..end].rfind('@') {
            out.push_str("***");
            rest = &rest[at..];
        }
    }
    out.push_str(rest);
    out
}

/// Remove the password (keep the user name) so a proxy URL can be saved to disk.
pub fn strip_password(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut u) if u.password().is_some() => {
            let _ = u.set_password(None);
            u.to_string().trim_end_matches('/').to_string()
        }
        _ => url.to_string(),
    }
}

/// NO_PROXY for the agent: its existing value plus 127.0.0.1 and localhost, without duplicates.
pub fn merge_no_proxy(existing: Option<&str>) -> String {
    let mut entries: Vec<String> = vec![];
    for e in existing
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .chain(["127.0.0.1", "localhost"])
    {
        if !e.is_empty() && !entries.iter().any(|x| x == e) {
            entries.push(e.to_string());
        }
    }
    entries.join(",")
}

/// Env vars for the agent so it reaches the logger directly, not through the company proxy.
pub fn agent_no_proxy_env(env: &EnvMap) -> Vec<(String, String)> {
    let v = merge_no_proxy(get(env, "no_proxy"));
    vec![("NO_PROXY".into(), v.clone()), ("no_proxy".into(), v)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> EnvMap {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn picks_proxy_and_honours_no_proxy() {
        let up = Upstream::https("api.anthropic.com");
        assert_eq!(outbound_proxy_for(&up, &env(&[])), None);
        assert_eq!(
            outbound_proxy_for(&up, &env(&[("HTTPS_PROXY", "http://corp:8080")])).as_deref(),
            Some("http://corp:8080")
        );
        assert_eq!(
            outbound_proxy_for(
                &up,
                &env(&[
                    ("https_proxy", "http://corp:8080"),
                    ("NO_PROXY", "localhost,.anthropic.com")
                ])
            ),
            None
        );
        assert_eq!(
            outbound_proxy_for(&up, &env(&[("HTTP_PROXY", "http://corp:8080")])),
            None
        );
        assert_eq!(
            outbound_proxy_for(
                &up,
                &env(&[("HTTPS_PROXY", "http://c:1"), ("NO_PROXY", "*")])
            ),
            None
        );
    }

    #[test]
    fn manual_and_off_override_env() {
        let up = Upstream::https("api.anthropic.com");
        let e = env(&[("HTTPS_PROXY", "http://corp:8080")]);
        assert_eq!(resolve_company_proxy(&CompanyProxy::Off, &up, &e), None);
        assert_eq!(
            resolve_company_proxy(&CompanyProxy::parse("http://other:3128"), &up, &e).as_deref(),
            Some("http://other:3128")
        );
        assert_eq!(
            resolve_company_proxy(&CompanyProxy::parse("auto"), &up, &e).as_deref(),
            Some("http://corp:8080")
        );
    }

    #[test]
    fn redacts_and_strips_passwords() {
        assert_eq!(
            redact_proxy_url("via http://alice:s3cret@corp:8080 (x)"),
            "via http://***@corp:8080 (x)"
        );
        assert_eq!(
            redact_proxy_url("http://corp:8080/path"),
            "http://corp:8080/path"
        );
        assert_eq!(
            strip_password("http://alice:s3cret@corp:8080"),
            "http://alice@corp:8080"
        );
    }

    #[test]
    fn merges_no_proxy() {
        assert_eq!(
            merge_no_proxy(Some("localhost, 127.0.0.1,corp.local")),
            "localhost,127.0.0.1,corp.local"
        );
        assert_eq!(merge_no_proxy(None), "127.0.0.1,localhost");
    }
}
