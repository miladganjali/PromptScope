//! Several sign-ins for Claude Code and Codex on one computer.
//!
//! Claude Code keeps its whole config folder, sign-in included, where `CLAUDE_CONFIG_DIR`
//! points, and Codex where `CODEX_HOME` points. Each named account gets its own pair of
//! folders, so every account stays signed in and the user picks one at launch. With no
//! account chosen ("Usual sign-in") nothing is set and the agents use `~/.claude` and
//! `~/.codex` as always.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// A named account. `slug` is used in folder names, the proxy path (`/@slug`) and the
/// sandbox proxy user name, so it holds only `a-z`, `0-9` and `-`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub name: String,
    pub slug: String,
}

/// What the user sees for "no account chosen".
pub const USUAL: &str = "Usual sign-in";

/// The agents that can use accounts.
pub fn supports(agent_id: &str) -> bool {
    matches!(agent_id, "claude-code" | "codex")
}

/// `My Company!` → `my-company`. Empty when nothing usable is left.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    out.chars()
        .take(32)
        .collect::<String>()
        .trim_end_matches('-')
        .to_string()
}

/// True for a value that may be used as a slug (as received from a proxy path or header).
pub fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
}

/// Add an account named `name` to `list`, with a slug no other account has.
pub fn add(list: &mut Vec<Account>, name: &str) -> Result<Account> {
    let name = name.trim();
    if name.is_empty() {
        bail!("give the account a name");
    }
    if list.iter().any(|a| a.name.eq_ignore_ascii_case(name)) {
        bail!("there is already an account called {name}");
    }
    let mut base = slugify(name);
    if base.is_empty() {
        base = "account".into();
    }
    let mut slug = base.clone();
    let mut n = 2;
    while list.iter().any(|a| a.slug == slug) {
        slug = format!("{base}-{n}");
        n += 1;
    }
    let a = Account {
        name: name.to_string(),
        slug,
    };
    list.push(a.clone());
    Ok(a)
}

/// Find an account by its name (any case) or slug.
pub fn find<'a>(list: &'a [Account], key: &str) -> Option<&'a Account> {
    let key = key.trim();
    list.iter()
        .find(|a| a.slug == key || a.name.eq_ignore_ascii_case(key))
}

/// The display name for a slug recorded on a capture.
pub fn label(list: &[Account], slug: Option<&str>) -> String {
    match slug {
        None => USUAL.into(),
        Some(s) => find(list, s)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| s.to_string()),
    }
}

/// An account's two folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    pub claude: String,
    pub codex: String,
}

/// The account's folders on this computer.
pub fn host_dirs(slug: &str) -> Dirs {
    let root = host_root().join(slug);
    Dirs {
        claude: root.join("claude").display().to_string(),
        codex: root.join("codex").display().to_string(),
    }
}

/// Where the accounts' folders on this computer are kept.
pub fn host_root() -> PathBuf {
    crate::settings::data_dir().join("accounts")
}

/// The account's folders in the sandbox's home volume.
pub fn sandbox_dirs(slug: &str) -> Dirs {
    Dirs {
        claude: format!("{SANDBOX_ROOT}/{slug}/claude"),
        codex: format!("{SANDBOX_ROOT}/{slug}/codex"),
    }
}

/// Where the accounts' folders in the sandbox are kept (in the home volume).
pub const SANDBOX_ROOT: &str = "/home/agent/.accounts";

/// The variables that point the agents at an account's folders.
pub fn env(dirs: &Dirs) -> Vec<(String, String)> {
    vec![
        ("CLAUDE_CONFIG_DIR".into(), dirs.claude.clone()),
        ("CODEX_HOME".into(), dirs.codex.clone()),
    ]
}

/// What a launch through the local proxy adds for `slug`: the variables, and the proxy base
/// URL with `/@slug` so the proxy can tag the captures.
pub fn base_for(base: &str, slug: Option<&str>) -> String {
    match slug {
        Some(s) => format!("{}/@{s}", base.trim_end_matches('/')),
        None => base.to_string(),
    }
}

/// Split `/@slug/rest` into `(slug, /rest)`. Anything else comes back unchanged.
pub fn split_path(path_and_query: &str) -> (Option<String>, String) {
    if let Some(rest) = path_and_query.strip_prefix("/@") {
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let slug = &rest[..end];
        if valid_slug(slug) {
            let tail = &rest[end..];
            let tail = if tail.is_empty() || tail.starts_with('?') {
                format!("/{tail}")
            } else {
                tail.to_string()
            };
            return (Some(slug.to_string()), tail);
        }
    }
    (None, path_and_query.to_string())
}

/// The header the sandbox relay (or Claude Code itself) adds to say which account a request
/// is from. PromptScope removes it before forwarding.
pub const HEADER: &str = "x-promptscope-account";

/// The user's own home folder.
fn home() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf())
}

/// Files of the usual Claude Code and Codex folders that may be copied into a new account:
/// settings and instructions only, never a sign-in, history or project data.
const CLAUDE_COPY: &[&str] = &["settings.json", "CLAUDE.md", "commands", "agents", "skills"];
const CODEX_COPY: &[&str] = &["config.toml", "AGENTS.md", "prompts"];

/// Make the account's folders on this computer. With `copy_settings`, copy the user's usual
/// Claude Code and Codex settings into them (not the sign-ins).
pub fn create_host(slug: &str, copy_settings: bool) -> Result<Dirs> {
    let dirs = host_dirs(slug);
    let (usual_claude, usual_codex) = match home() {
        Some(h) => (
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| h.join(".claude")),
            std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| h.join(".codex")),
        ),
        None => (PathBuf::new(), PathBuf::new()),
    };
    for (dir, from, names) in [
        (&dirs.claude, &usual_claude, CLAUDE_COPY),
        (&dirs.codex, &usual_codex, CODEX_COPY),
    ] {
        let dir = Path::new(dir);
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        if copy_settings && !from.as_os_str().is_empty() && from != dir {
            copy_names(from, dir, names)?;
        }
    }
    Ok(dirs)
}

/// Copy the listed files and folders from `from` to `to`, leaving any that already exist.
fn copy_names(from: &Path, to: &Path, names: &[&str]) -> Result<()> {
    for name in names {
        let src = from.join(name);
        let dst = to.join(name);
        if dst.exists() {
            continue;
        }
        if src.is_dir() {
            copy_dir(&src, &dst)?;
        } else if src.is_file() {
            std::fs::copy(&src, &dst).with_context(|| format!("copying {}", src.display()))?;
        }
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&src, &dst)?;
        } else if kind.is_file() {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_become_safe_unique_slugs() {
        assert_eq!(slugify("  My Company! "), "my-company");
        assert_eq!(slugify("Персонал"), "");
        let mut list = vec![];
        assert_eq!(add(&mut list, "Work").unwrap().slug, "work");
        assert_eq!(add(&mut list, "work!").unwrap().slug, "work-2");
        assert_eq!(add(&mut list, "Персонал").unwrap().slug, "account");
        assert!(add(&mut list, "WORK").is_err());
        assert!(add(&mut list, "  ").is_err());
        assert!(list.iter().all(|a| valid_slug(&a.slug)));
        assert_eq!(
            find(&list, "work!").map(|a| a.slug.as_str()),
            Some("work-2")
        );
        assert_eq!(label(&list, None), USUAL);
        assert_eq!(label(&list, Some("work")), "Work");
        assert_eq!(label(&list, Some("gone")), "gone");
    }

    #[test]
    fn the_proxy_path_carries_the_account() {
        assert_eq!(
            base_for("http://127.0.0.1:8787", Some("work")),
            "http://127.0.0.1:8787/@work"
        );
        assert_eq!(
            base_for("http://127.0.0.1:8787", None),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            split_path("/@work/v1/messages?beta=true"),
            (Some("work".into()), "/v1/messages?beta=true".into())
        );
        assert_eq!(split_path("/@work"), (Some("work".into()), "/".into()));
        assert_eq!(
            split_path("/@work?x=1"),
            (Some("work".into()), "/?x=1".into())
        );
        // Not an account: left alone.
        assert_eq!(split_path("/v1/messages"), (None, "/v1/messages".into()));
        assert_eq!(split_path("/@Bad_Name/v1"), (None, "/@Bad_Name/v1".into()));
        assert_eq!(split_path("/@/v1"), (None, "/@/v1".into()));
    }

    #[test]
    fn folders_and_variables() {
        let d = sandbox_dirs("work");
        assert_eq!(d.claude, "/home/agent/.accounts/work/claude");
        assert_eq!(d.codex, "/home/agent/.accounts/work/codex");
        let e = env(&d);
        assert_eq!(e[0], ("CLAUDE_CONFIG_DIR".into(), d.claude.clone()));
        assert_eq!(e[1], ("CODEX_HOME".into(), d.codex.clone()));
        assert!(host_dirs("work").claude.ends_with("claude"));
        assert!(supports("claude-code") && supports("codex") && !supports("gemini"));
    }

    #[test]
    fn copying_settings_never_copies_a_sign_in() {
        let from = tempfile::tempdir().unwrap();
        let to = tempfile::tempdir().unwrap();
        let f = from.path();
        for name in [
            ".credentials.json",
            "settings.json",
            "CLAUDE.md",
            "history.jsonl",
            ".claude.json",
        ] {
            std::fs::write(f.join(name), "x").unwrap();
        }
        std::fs::create_dir_all(f.join("commands")).unwrap();
        std::fs::write(f.join("commands/a.md"), "x").unwrap();
        std::fs::create_dir_all(f.join("projects/p")).unwrap();
        std::fs::write(f.join("projects/p/s.jsonl"), "x").unwrap();
        copy_names(f, to.path(), CLAUDE_COPY).unwrap();
        let t = to.path();
        assert!(t.join("settings.json").is_file() && t.join("CLAUDE.md").is_file());
        assert!(t.join("commands/a.md").is_file());
        for gone in [
            ".credentials.json",
            "history.jsonl",
            ".claude.json",
            "projects",
        ] {
            assert!(!t.join(gone).exists(), "{gone} was copied");
        }
        // auth.json is never in the Codex list.
        assert!(!CODEX_COPY.contains(&"auth.json"));
    }
}
