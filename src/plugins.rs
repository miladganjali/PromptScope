//! Plugins: MCP servers and skills that the user installs from a plugin's own repository,
//! for every agent in the sandbox.
//!
//! A plugin is a folder (usually a git repository) with `promptscope-plugin.json` at its
//! root and its skills in `skills/<skill>/SKILL.md`. Its MCP servers run on this computer,
//! where they have the user's internet, VPN and tools, never in the sandbox: agents in the
//! sandbox reach them at `http://127.0.0.1:3128/plugins/<plugin>/<server>/mcp`, which the
//! relay passes to the intercept proxy (`mitm.rs`) and that hands here. So a plugin's
//! tokens stay on this computer: secrets are kept in the OS credential store.
//!
//! A plugin runs code on this computer, so the commands it runs are shown to the user and
//! approved when it is installed; an update that changes them stops it until approved again.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::mcp::{ToolResult, json_response, rpc_error, rpc_result};
use crate::proxy::EventSink;

pub const MANIFEST: &str = "promptscope-plugin.json";
/// The skills of one plugin, all files together, at most this many bytes.
const SKILLS_LIMIT: u64 = 5 * 1024 * 1024;
/// A tool call that takes longer gets an error (MCP clients give up after a few minutes).
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// The first start may download the server (`uvx`, `npx`), so it may take a while.
const START_TIMEOUT: Duration = Duration::from_secs(180);
const SECRET_SERVICE: &str = "promptscope-plugin";
const PROTOCOL: &str = "2025-06-18";

// ---------------------------------------------------------------------------------------
// The plugin's manifest

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Manifest {
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    /// Programs that must be installed on this computer, such as `uvx` or `npx`.
    #[serde(default)]
    pub requires: Vec<String>,
    /// Values the user gives, used as `${NAME}` in the servers' commands and env.
    #[serde(default)]
    pub settings: Vec<SettingSpec>,
    /// The same shape as `.mcp.json`. Only servers started with a command (stdio).
    #[serde(default, rename = "mcpServers")]
    pub mcp_servers: BTreeMap<String, ServerSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SettingSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Kept in the OS credential store, never in settings.json, and typed hidden.
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ServerSpec {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Remote servers are not supported yet; set only to say so clearly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

fn valid_setting_name(s: &str) -> bool {
    let mut b = s.bytes();
    b.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// The `${NAME}` placeholders in a text.
fn placeholders(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = text;
    while let Some(i) = rest.find("${") {
        let after = &rest[i + 2..];
        match after.find('}') {
            Some(j) => {
                out.push(after[..j].to_string());
                rest = &after[j + 1..];
            }
            None => break,
        }
    }
    out
}

/// Put the values in for the `${NAME}` placeholders (a name without a value becomes "").
fn fill(text: &str, values: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("${") {
        let after = &rest[i + 2..];
        let Some(j) = after.find('}') else { break };
        out.push_str(&rest[..i]);
        out.push_str(values.get(&after[..j]).map(String::as_str).unwrap_or(""));
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    out
}

impl Manifest {
    pub fn validate(&self) -> Result<()> {
        if !crate::accounts::valid_slug(&self.name) {
            bail!(
                "the plugin name {:?} must be a-z, 0-9 and -, at most 32 characters",
                self.name
            );
        }
        if self.name == "promptscope" || self.name == crate::browser::NAME {
            bail!("the plugin name {:?} is PromptScope's own", self.name);
        }
        let mut names = vec![];
        for s in &self.settings {
            if !valid_setting_name(&s.name) {
                bail!(
                    "the setting name {:?} must be letters, digits and _",
                    s.name
                );
            }
            if names.contains(&s.name.as_str()) {
                bail!("the setting {} is listed twice", s.name);
            }
            names.push(&s.name);
        }
        for p in &self.requires {
            if p.trim().is_empty() || p.contains(['/', '\\']) {
                bail!("`requires` lists program names such as uvx or npx, not {p:?}");
            }
        }
        for (name, server) in &self.mcp_servers {
            if !crate::accounts::valid_slug(name) {
                bail!("the server name {name:?} must be a-z, 0-9 and -");
            }
            if server.url.is_some() {
                bail!(
                    "the server {name} is a remote (url) server: PromptScope plugins only run \
                     servers started with a command for now"
                );
            }
            if server.command.trim().is_empty() {
                bail!("the server {name} has no command");
            }
            let texts = std::iter::once(&server.command)
                .chain(&server.args)
                .chain(server.env.values());
            for t in texts {
                for p in placeholders(t) {
                    if !names.contains(&p.as_str()) {
                        bail!("the server {name} uses ${{{p}}}, which is not in `settings`");
                    }
                }
            }
        }
        Ok(())
    }

    /// What the user approves: the commands this plugin runs on this computer. An update
    /// that changes them needs a new approval.
    pub fn approval_hash(&self) -> String {
        let text = serde_json::to_string(&(&self.requires, &self.mcp_servers)).unwrap_or_default();
        let d = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
        d.as_ref()[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// What the plugin will run, for the user to approve.
    pub fn summary(&self) -> String {
        let mut s = self.name.clone();
        if !self.version.is_empty() {
            s.push_str(&format!(" {}", self.version));
        }
        if !self.description.is_empty() {
            s.push_str(&format!(": {}", self.description));
        }
        s.push('\n');
        if self.mcp_servers.is_empty() {
            s.push_str("It runs nothing on this computer (skills only).\n");
        } else {
            s.push_str("It runs these MCP servers on THIS computer, with your internet and VPN:\n");
            for (name, server) in &self.mcp_servers {
                let mut line = server.command.clone();
                for a in &server.args {
                    line.push(' ');
                    line.push_str(a);
                }
                s.push_str(&format!("  {name}: {line}\n"));
            }
        }
        if !self.requires.is_empty() {
            s.push_str(&format!(
                "It needs these installed on this computer: {}\n",
                self.requires.join(", ")
            ));
        }
        if !self.settings.is_empty() {
            s.push_str("Settings:\n");
            for set in &self.settings {
                let mut tags = vec![];
                if set.secret {
                    tags.push("secret");
                }
                if set.optional {
                    tags.push("optional");
                }
                let tags = if tags.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", tags.join(", "))
                };
                s.push_str(&format!("  {}{tags}: {}\n", set.name, set.description));
            }
        }
        s
    }
}

/// Read and check a plugin folder's manifest.
pub fn read_manifest(dir: &Path) -> Result<Manifest> {
    let path = dir.join(MANIFEST);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("{MANIFEST} not found in {}", dir.display()))?;
    let m: Manifest =
        serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
    m.validate()?;
    Ok(m)
}

/// The name of a plugin server in the agents' settings: the plugin's name when the server
/// has the same name, else `<plugin>-<server>`.
pub fn agent_server_name(plugin: &str, server: &str) -> String {
    if plugin == server {
        plugin.to_string()
    } else {
        format!("{plugin}-{server}")
    }
}

/// The folder name of a plugin's skill in an agent's skills folder: the skill's own name
/// when it starts with the plugin's name, else `<plugin>-<skill>`.
pub fn skill_dir_name(plugin: &str, skill: &str) -> String {
    if skill == plugin || skill.starts_with(&format!("{plugin}-")) {
        skill.to_string()
    } else {
        format!("{plugin}-{skill}")
    }
}

/// Where agents in the sandbox reach a plugin's server.
pub fn url(plugin: &str, server: &str) -> String {
    format!("http://127.0.0.1:3128/plugins/{plugin}/{server}/mcp")
}

// ---------------------------------------------------------------------------------------
// Skills

#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    /// The skill's folder name.
    pub name: String,
    /// From the SKILL.md front matter.
    pub description: String,
    /// Paths relative to the skill folder, with `/`.
    pub files: Vec<(String, Vec<u8>)>,
}

/// The plugin's skills, from `skills/<skill>/SKILL.md` and the files beside it. Links are
/// skipped, so nothing outside the plugin folder is read.
pub fn read_skills(dir: &Path) -> Result<Vec<Skill>> {
    let root = dir.join("skills");
    if !root.is_dir() {
        return Ok(vec![]);
    }
    let mut out = vec![];
    let mut total = 0u64;
    let mut entries: Vec<_> = std::fs::read_dir(&root)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if !e.file_type()?.is_dir() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        if !crate::accounts::valid_slug(&name) {
            bail!("the skill folder {name:?} must be a-z, 0-9 and -");
        }
        let skill_md = e.path().join("SKILL.md");
        if !skill_md.is_file() {
            continue;
        }
        let mut files = vec![];
        collect_files(&e.path(), "", &mut files, &mut total)?;
        let description = files
            .iter()
            .find(|(p, _)| p == "SKILL.md")
            .map(|(_, b)| front_matter(&String::from_utf8_lossy(b), "description"))
            .unwrap_or_default();
        out.push(Skill {
            name,
            description,
            files,
        });
    }
    Ok(out)
}

fn collect_files(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<(String, Vec<u8>)>,
    total: &mut u64,
) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let rel = format!("{prefix}{name}");
        let t = e.file_type()?;
        if t.is_dir() {
            collect_files(&e.path(), &format!("{rel}/"), out, total)?;
        } else if t.is_file() {
            *total += e.metadata()?.len();
            if *total > SKILLS_LIMIT {
                bail!("the plugin's skills are larger than 5 MB");
            }
            out.push((rel, std::fs::read(e.path())?));
        }
    }
    Ok(())
}

/// A value from a Markdown file's YAML front matter (`key: value`), without quotes.
fn front_matter(text: &str, key: &str) -> String {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return String::new();
    }
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if let Some(v) = line.strip_prefix(key).and_then(|r| r.strip_prefix(':')) {
            return v.trim().trim_matches(['"', '\'']).to_string();
        }
    }
    String::new()
}

// ---------------------------------------------------------------------------------------
// Installed plugins

/// An installed plugin, kept in the settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct PluginEntry {
    pub name: String,
    /// The git URL or folder it was installed from, for updates.
    pub source: String,
    pub enabled: bool,
    /// Settings that are not secret.
    pub values: BTreeMap<String, String>,
    /// `Manifest::approval_hash` of the commands the user approved.
    pub approved: String,
    /// Connect straight from this computer, not through the company proxy: for a service
    /// the proxy can't reach, such as a Jira on the VPN.
    pub direct: bool,
}

/// Secrets in the OS credential store: Windows Credential Manager, the macOS Keychain or
/// the Linux Secret Service.
fn secret_entry(plugin: &str, key: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(SECRET_SERVICE, &format!("{plugin}/{key}"))
        .context("opening the OS credential store")
}

pub fn set_secret(plugin: &str, key: &str, value: &str) -> Result<()> {
    secret_entry(plugin, key)?
        .set_password(value)
        .context("saving to the OS credential store")
}

pub fn secret(plugin: &str, key: &str) -> Option<String> {
    secret_entry(plugin, key)
        .ok()?
        .get_password()
        .ok()
        .filter(|s| !s.is_empty())
}

pub fn delete_secret(plugin: &str, key: &str) {
    if let Ok(e) = secret_entry(plugin, key) {
        let _ = e.delete_credential();
    }
}

pub type SecretFn = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

/// The OS credential store, as the bridge reads it.
pub fn os_secrets() -> SecretFn {
    Arc::new(secret)
}

/// The plugin's values (saved ones and secrets), or the names of required ones missing.
fn values(
    entry: &PluginEntry,
    manifest: &Manifest,
    secret: &dyn Fn(&str, &str) -> Option<String>,
) -> std::result::Result<BTreeMap<String, String>, Vec<String>> {
    let mut out = BTreeMap::new();
    let mut missing = vec![];
    for s in &manifest.settings {
        let v = if s.secret {
            secret(&entry.name, &s.name)
        } else {
            entry.values.get(&s.name).cloned().filter(|v| !v.is_empty())
        };
        match v {
            Some(v) => {
                out.insert(s.name.clone(), v);
            }
            None if !s.optional => missing.push(s.name.clone()),
            None => {}
        }
    }
    if missing.is_empty() {
        Ok(out)
    } else {
        Err(missing)
    }
}

/// Why a plugin can't run now, in words for the user and the agent; `None` when it can.
pub fn problem(
    root: &Path,
    entry: &PluginEntry,
    secret: &dyn Fn(&str, &str) -> Option<String>,
) -> Option<String> {
    let manifest = match read_manifest(&root.join(&entry.name)) {
        Ok(m) => m,
        Err(e) => return Some(format!("its folder can't be read: {e:#}")),
    };
    problem_with(entry, &manifest, secret)
}

fn problem_with(
    entry: &PluginEntry,
    manifest: &Manifest,
    secret: &dyn Fn(&str, &str) -> Option<String>,
) -> Option<String> {
    let name = &entry.name;
    if !entry.enabled {
        return Some("it is turned off in PromptScope".into());
    }
    if manifest.approval_hash() != entry.approved {
        return Some(format!(
            "the commands it runs changed since they were approved: approve them in \
             PromptScope (or `promptscope plugins approve {name}`)"
        ));
    }
    if let Err(missing) = values(entry, manifest, secret) {
        return Some(format!(
            "it needs these settings: {}. Set them in PromptScope (or `promptscope plugins set \
             {name} {}`)",
            missing.join(", "),
            missing[0]
        ));
    }
    for p in &manifest.requires {
        if crate::host::find(p).is_none() {
            return Some(format!("`{p}` is not installed on the user's computer"));
        }
    }
    None
}

/// A plugin fetched into a scratch folder, read and checked, not installed yet.
pub struct Staged {
    pub manifest: Manifest,
    pub source: String,
    dir: PathBuf,
    keep: bool,
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn looks_like_git_url(s: &str) -> bool {
    ["https://", "http://", "ssh://", "git://", "file://", "git@"]
        .iter()
        .any(|p| s.starts_with(p))
}

/// Get a plugin from a git URL (`git clone`) or a folder (copied), into a scratch folder
/// under `root`, and check it.
pub fn fetch(root: &Path, source: &str) -> Result<Staged> {
    let source = source.trim();
    std::fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
    let id: u32 = rand::random();
    let mut staged = Staged {
        manifest: Manifest::default(),
        source: source.to_string(),
        dir: root.join(format!(".incoming-{id:08x}")),
        keep: false,
    };
    let local = Path::new(source);
    if local.is_dir() {
        let abs = std::fs::canonicalize(local).unwrap_or_else(|_| local.to_path_buf());
        staged.source = abs
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string();
        copy_dir(local, &staged.dir)?;
    } else if looks_like_git_url(source) {
        let mut c = std::process::Command::new("git");
        c.args(["clone", "--depth", "1", "--quiet", "--", source])
            .arg(&staged.dir)
            .stdin(Stdio::null());
        hide_window(&mut c);
        let out = c
            .output()
            .context("running git (is git installed on this computer?)")?;
        if !out.status.success() {
            bail!(
                "git clone {source} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    } else {
        bail!("{source} is neither a folder nor a git URL");
    }
    staged.manifest = read_manifest(&staged.dir)?;
    read_skills(&staged.dir)?;
    Ok(staged)
}

/// Copy a folder, leaving out `.git` and links.
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        if e.file_name() == ".git" {
            continue;
        }
        let t = e.file_type()?;
        if t.is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()))?;
        } else if t.is_file() {
            std::fs::copy(e.path(), to.join(e.file_name()))
                .with_context(|| format!("copying {}", e.path().display()))?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn hide_window(c: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    c.creation_flags(0x0800_0000);
}
#[cfg(not(windows))]
fn hide_window(_: &mut std::process::Command) {}

/// Install a fetched plugin as approved, or replace the installed one of the same name (an
/// update keeps its settings and whether it is on).
pub fn install(root: &Path, mut staged: Staged, entries: &mut Vec<PluginEntry>) -> Result<()> {
    let m = staged.manifest.clone();
    // Each server needs its own name in the agents' settings.
    for other in entries.iter().filter(|e| e.name != m.name) {
        let Ok(om) = read_manifest(&root.join(&other.name)) else {
            continue;
        };
        for s in m.mcp_servers.keys() {
            let mine = agent_server_name(&m.name, s);
            if om
                .mcp_servers
                .keys()
                .any(|o| agent_server_name(&other.name, o) == mine)
            {
                bail!(
                    "the plugin {} already gives agents a server named {mine}",
                    other.name
                );
            }
        }
    }
    let target = root.join(&m.name);
    let old = root.join(format!(".old-{}", m.name));
    let _ = std::fs::remove_dir_all(&old);
    if target.exists() {
        std::fs::rename(&target, &old)
            .with_context(|| format!("moving the old {} aside", target.display()))?;
    }
    if let Err(e) = std::fs::rename(&staged.dir, &target) {
        if old.exists() {
            let _ = std::fs::rename(&old, &target);
        }
        return Err(e).with_context(|| format!("installing to {}", target.display()));
    }
    staged.keep = true;
    let _ = std::fs::remove_dir_all(&old);
    match entries.iter_mut().find(|e| e.name == m.name) {
        Some(e) => {
            e.source = staged.source.clone();
            e.approved = m.approval_hash();
        }
        None => entries.push(PluginEntry {
            name: m.name.clone(),
            source: staged.source.clone(),
            enabled: true,
            values: BTreeMap::new(),
            approved: m.approval_hash(),
            direct: false,
        }),
    }
    Ok(())
}

/// Remove a plugin: its folder, its entry and its secrets.
pub fn remove(root: &Path, name: &str, entries: &mut Vec<PluginEntry>) -> Result<()> {
    let Some(i) = entries.iter().position(|e| e.name == name) else {
        bail!("no plugin named {name}");
    };
    let dir = root.join(name);
    if let Ok(m) = read_manifest(&dir) {
        for s in m.settings.iter().filter(|s| s.secret) {
            delete_secret(name, &s.name);
        }
    }
    if dir.exists() {
        std::fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
    }
    entries.remove(i);
    Ok(())
}

/// Approve the commands the installed plugin runs now.
pub fn approve(root: &Path, entry: &mut PluginEntry) -> Result<()> {
    entry.approved = read_manifest(&root.join(&entry.name))?.approval_hash();
    Ok(())
}

/// Set one setting: a secret goes to the OS credential store, the others to the entry.
/// An empty value clears it.
pub fn set_value(root: &Path, entry: &mut PluginEntry, key: &str, value: &str) -> Result<()> {
    let m = read_manifest(&root.join(&entry.name))?;
    let Some(spec) = m.settings.iter().find(|s| s.name == key) else {
        let names: Vec<&str> = m.settings.iter().map(|s| s.name.as_str()).collect();
        bail!(
            "{} has no setting {key}; its settings are: {}",
            entry.name,
            names.join(", ")
        );
    };
    if spec.secret {
        entry.values.remove(key);
        if value.is_empty() {
            delete_secret(&entry.name, key);
            Ok(())
        } else {
            set_secret(&entry.name, key, value)
        }
    } else {
        if value.is_empty() {
            entry.values.remove(key);
        } else {
            entry.values.insert(key.to_string(), value.to_string());
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------
// What the agents in the sandbox get

#[derive(Debug, Clone, Default)]
pub struct ForAgents {
    /// (plugin, name in the agents' settings, URL).
    pub servers: Vec<(String, String, String)>,
    /// (plugin, skill).
    pub skills: Vec<(String, Skill)>,
    /// (plugin, description) of each plugin given.
    pub plugins: Vec<(String, String)>,
}

/// The plugins that are on and approved: their servers and skills. One that misses a
/// setting or a program is still given, so its server can tell the agent what is wrong.
pub fn for_agents(root: &Path, entries: &[PluginEntry]) -> ForAgents {
    let mut out = ForAgents::default();
    for e in entries.iter().filter(|e| e.enabled) {
        let dir = root.join(&e.name);
        let Ok(m) = read_manifest(&dir) else { continue };
        if m.approval_hash() != e.approved {
            continue;
        }
        for s in m.mcp_servers.keys() {
            out.servers.push((
                e.name.clone(),
                agent_server_name(&e.name, s),
                url(&e.name, s),
            ));
        }
        for skill in read_skills(&dir).unwrap_or_default() {
            out.skills.push((e.name.clone(), skill));
        }
        out.plugins.push((e.name.clone(), m.description.clone()));
    }
    out
}

// ---------------------------------------------------------------------------------------
// The bridge: agents' MCP requests to the plugin servers on this computer

/// Where the bridge finds the plugins (read on every request, so a change in PromptScope
/// applies at once).
#[derive(Clone)]
pub struct Setup {
    pub root: PathBuf,
    pub load: Arc<dyn Fn() -> Vec<PluginEntry> + Send + Sync>,
    pub secret: SecretFn,
}

/// The plugin and server of a request for a plugin server, when it is one.
pub fn route<B>(req: &Request<B>) -> Option<(String, String)> {
    let rest = req.uri().path().strip_prefix("/plugins/")?;
    let mut parts = rest.split('/');
    let (plugin, server, tail) = (parts.next()?, parts.next()?, parts.next()?);
    if tail != "mcp" || parts.next().is_some() || !crate::mcp::addressed_to_relay(req) {
        return None;
    }
    if !crate::accounts::valid_slug(plugin) || !crate::accounts::valid_slug(server) {
        return None;
    }
    Some((plugin.to_string(), server.to_string()))
}

/// How to start one server, with its settings filled in.
pub(crate) struct Launch {
    program: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
    /// Variables of this computer's environment the server must not get.
    clear: Vec<&'static str>,
    dir: PathBuf,
    /// Changes when the command or a setting changes: the server is then restarted.
    fingerprint: String,
}

impl Launch {
    /// `program` with `args` in `dir`, using the company proxy as PromptScope does when
    /// `company_proxy` is given; then no proxy setting of this computer reaches it either.
    pub(crate) fn new(
        program: PathBuf,
        args: Vec<String>,
        mut env: Vec<(String, String)>,
        dir: PathBuf,
        company_proxy: Option<&str>,
    ) -> Self {
        const PROXY_VARS: [&str; 4] = ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"];
        env.retain(|(k, _)| !PROXY_VARS.contains(&k.as_str()));
        let mut clear = vec![];
        match company_proxy {
            Some(p) => env.extend(PROXY_VARS.iter().map(|k| (k.to_string(), p.to_string()))),
            None => clear.extend(PROXY_VARS),
        }
        let text = serde_json::to_string(&(&program, &args, &env, &clear)).unwrap_or_default();
        let d = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
        Self {
            program,
            args,
            env,
            clear,
            dir,
            fingerprint: d.as_ref().iter().map(|b| format!("{b:02x}")).collect(),
        }
    }
}

/// `None` when there is no such plugin server; `Err` with the reason it can't run.
fn plan(
    root: &Path,
    entries: &[PluginEntry],
    plugin: &str,
    server: &str,
    secret: &dyn Fn(&str, &str) -> Option<String>,
    company_proxy: Option<&str>,
) -> Option<std::result::Result<Launch, String>> {
    let entry = entries.iter().find(|e| e.name == plugin)?;
    let dir = root.join(plugin);
    let manifest = match read_manifest(&dir) {
        Ok(m) => m,
        Err(e) => return Some(Err(format!("its folder can't be read: {e:#}"))),
    };
    let spec = manifest.mcp_servers.get(server)?.clone();
    if let Some(p) = problem_with(entry, &manifest, secret) {
        return Some(Err(p));
    }
    let values = values(entry, &manifest, secret).unwrap_or_default();
    let command = fill(&spec.command, &values);
    let program = if command.contains(['/', '\\']) {
        let p = PathBuf::from(&command);
        if p.is_absolute() { p } else { dir.join(p) }
    } else {
        match crate::host::find(&command) {
            Some(p) => p,
            None => {
                return Some(Err(format!(
                    "`{command}` is not installed on the user's computer"
                )));
            }
        }
    };
    let args: Vec<String> = spec.args.iter().map(|a| fill(a, &values)).collect();
    let env: Vec<(String, String)> = spec
        .env
        .iter()
        .map(|(k, v)| (k.clone(), fill(v, &values)))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    // The server uses the company proxy as PromptScope does, unless the plugin connects
    // directly.
    Some(Ok(Launch::new(
        program,
        args,
        env,
        dir,
        company_proxy.filter(|_| !entry.direct),
    )))
}

type Pending = std::sync::Mutex<HashMap<i64, tokio::sync::oneshot::Sender<Value>>>;

struct Pipe {
    stdin: tokio::sync::Mutex<tokio::process::ChildStdin>,
    pending: Pending,
    next: AtomicI64,
    alive: AtomicBool,
}

impl Pipe {
    async fn send(&self, msg: &Value) -> std::result::Result<(), String> {
        let mut line = msg.to_string();
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        let r = async {
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await
        }
        .await;
        r.map_err(|e| {
            self.alive.store(false, Ordering::SeqCst);
            format!("the plugin's server stopped ({e})")
        })
    }

    /// Send a request with an id of our own and wait for its answer.
    async fn request(
        &self,
        method: &str,
        params: Value,
        wait: Duration,
    ) -> std::result::Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let mut msg = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if !params.is_null() {
            msg["params"] = params;
        }
        if let Err(e) = self.send(&msg).await {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => Err("the plugin's server stopped".into()),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!(
                    "the plugin's server did not answer within {} seconds",
                    wait.as_secs()
                ))
            }
        }
    }
}

/// One running plugin server.
struct Running {
    pipe: Arc<Pipe>,
    /// Its answer to `initialize`, given to every agent.
    init: Value,
    fingerprint: String,
    /// Both stopped when dropped: the program, and all it started (`npx` starts Node, which
    /// starts the server, which may start Chrome).
    _group: Option<crate::group::Group>,
    _process: tokio::process::Child,
}

impl Running {
    fn alive(&self) -> bool {
        self.pipe.alive.load(Ordering::SeqCst)
    }

    async fn start(launch: Launch, log: PathBuf) -> std::result::Result<Self, String> {
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .map(Stdio::from)
            .unwrap_or_else(|_| Stdio::null());
        let mut cmd = tokio::process::Command::new(&launch.program);
        for k in &launch.clear {
            cmd.env_remove(k);
        }
        cmd.args(&launch.args)
            .envs(launch.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&launch.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        #[cfg(unix)]
        cmd.process_group(0);
        let mut process = cmd
            .spawn()
            .map_err(|e| format!("could not start {}: {e}", launch.program.display()))?;
        #[cfg(windows)]
        let group = process
            .id()
            .zip(process.raw_handle())
            .map(|(pid, h)| crate::group::Group::of(pid, h, None));
        #[cfg(unix)]
        let group = process.id().map(|pid| crate::group::Group::of(pid, None));
        let (Some(stdin), Some(stdout)) = (process.stdin.take(), process.stdout.take()) else {
            return Err("could not talk to the plugin's server".into());
        };
        let pipe = Arc::new(Pipe {
            stdin: tokio::sync::Mutex::new(stdin),
            pending: Default::default(),
            next: AtomicI64::new(1),
            alive: AtomicBool::new(true),
        });
        tokio::spawn(read_loop(stdout, pipe.clone()));
        let failed = |e: String| format!("{e} (its log: {})", log.display());
        let answer = pipe
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL,
                    "capabilities": {},
                    "clientInfo": {"name": "promptscope", "version": env!("CARGO_PKG_VERSION")},
                }),
                START_TIMEOUT,
            )
            .await
            .map_err(failed)?;
        let Some(init) = answer.get("result").cloned() else {
            return Err(failed(format!(
                "the plugin's server refused to start: {}",
                answer["error"]["message"]
                    .as_str()
                    .unwrap_or("no reason given")
            )));
        };
        pipe.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await
            .map_err(failed)?;
        Ok(Self {
            pipe,
            init,
            fingerprint: launch.fingerprint,
            _group: group,
            _process: process,
        })
    }
}

/// Read the server's messages: answers go to whoever waits for them; its own requests
/// (sampling, roots) are answered "not supported", except ping.
async fn read_loop(stdout: tokio::process::ChildStdout, pipe: Arc<Pipe>) {
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue; // some servers print other things
        };
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            if let Some(id) = msg.get("id").cloned() {
                let reply = if method == "ping" {
                    rpc_result(id, json!({}))
                } else {
                    rpc_error(id, -32601, "PromptScope does not support this request")
                };
                let _ = pipe.send(&reply).await;
            }
            continue;
        }
        if let Some(id) = msg.get("id").and_then(Value::as_i64)
            && let Some(tx) = pipe.pending.lock().unwrap().remove(&id)
        {
            let _ = tx.send(msg);
        }
    }
    pipe.alive.store(false, Ordering::SeqCst);
    pipe.pending.lock().unwrap().clear();
}

/// The text of a tool's answer.
fn answer_text(answer: &Value) -> String {
    answer["result"]["content"]
        .as_array()
        .map(|c| {
            c.iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// While the built-in browser runs, pass the user's new DevTools comments to the agent
/// (`browser.rs`): typed into its terminal once it waits at its prompt, else held, with a
/// notification, until it does.
fn watch_comments(r: &Arc<Running>, setup: Option<crate::mcp::Setup>) {
    let weak = Arc::downgrade(r);
    tokio::spawn(async move {
        let wait = Duration::from_secs(20);
        // New comments by page, until the user stops commenting for a moment.
        let mut held: Vec<(u64, String, Vec<crate::browser::Comment>)> = vec![];
        let mut last_new: Option<std::time::Instant> = None;
        let mut told_waiting = false;
        loop {
            tokio::time::sleep(crate::browser::COMMENT_POLL).await;
            let Some(r) = weak.upgrade() else { break };
            if !r.alive() {
                break;
            }
            let call = |name: &str, args: Value| {
                r.pipe
                    .request("tools/call", json!({"name": name, "arguments": args}), wait)
            };
            if let Ok(list) = call("list_pages", json!({})).await {
                for (id, url) in crate::browser::pages(&answer_text(&list)) {
                    let Ok(a) =
                        call("get_devtools_comments", json!({"pageId": id, "timeout": 0})).await
                    else {
                        continue;
                    };
                    let found = crate::browser::comments(&answer_text(&a));
                    if found.is_empty() {
                        continue;
                    }
                    last_new = Some(std::time::Instant::now());
                    match held.iter_mut().find(|(page, _, _)| *page == id) {
                        Some((_, _, list)) => list.extend(found),
                        None => held.push((id, url, found)),
                    }
                }
            }
            drop(r);
            // Wait while the user is still commenting, so a burst of comments reaches the
            // agent as one message it can plan one fix for.
            if held.is_empty()
                || last_new.is_some_and(|t| t.elapsed() < crate::browser::COMMENT_QUIET)
            {
                continue;
            }
            // The comments of one project at a time: those on the first page held, and on the
            // other pages of its project.
            let urls: Vec<String> = held.iter().map(|(_, url, _)| url.clone()).collect();
            let setup = setup.clone();
            let (found, about, name) = tokio::task::spawn_blocking(move || {
                let of = |url: &String| {
                    setup
                        .as_ref()
                        .map(|s| s.projects_of_page(url))
                        .unwrap_or_default()
                };
                let mut projects = of(&urls[0]);
                let about: Vec<bool> = urls.iter().map(|u| of(u) == projects).collect();
                // With one project there is nothing to tell apart: any agent will do, in
                // whatever folder it runs.
                if setup.as_ref().is_none_or(|s| s.projects.len() < 2) {
                    projects.clear();
                }
                let hinted = crate::notify::last_agent_panes();
                let found = crate::sandbox::find_agent_pane(&hinted, &projects)
                    .ok()
                    .flatten();
                let name = projects.first().map(|p| p.name());
                (found, about, name)
            })
            .await
            .unwrap_or_default();
            if about.is_empty() {
                continue;
            }
            // A project whose agent cannot take its comments now must not hold up the others.
            let mut about = about.into_iter();
            let (mine, others): (Vec<_>, Vec<_>) = std::mem::take(&mut held)
                .into_iter()
                .partition(|_| about.next().unwrap_or(false));
            held = others;
            let mut back = mine;
            match found {
                Some(pane) if pane.idle => {
                    let line = back
                        .iter()
                        .map(|(id, url, list)| crate::browser::comments_message(*id, url, list))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let typed = tokio::task::spawn_blocking(move || {
                        crate::sandbox::type_into_pane(&pane, &line)
                    })
                    .await;
                    match typed {
                        Ok(Ok(true)) => {
                            back.clear();
                            told_waiting = false;
                        }
                        // The agent is asking the user something: try again later.
                        Ok(Ok(false)) => {
                            if !told_waiting {
                                told_waiting = true;
                                tokio::task::spawn_blocking(|| {
                                    crate::notify::show_desktop(
                                        "Your DevTools comment is waiting",
                                        "The agent is asking you something first. Answer it; the comment goes to it after that.",
                                    )
                                });
                            }
                        }
                        _ => {
                            if !told_waiting {
                                told_waiting = true;
                                tokio::task::spawn_blocking(|| {
                                    crate::notify::show_desktop(
                                        "Your DevTools comment is waiting",
                                        "PromptScope could not reach the agent's terminal: tell the agent \"check my comments\".",
                                    )
                                });
                            }
                        }
                    }
                }
                found => {
                    if !told_waiting {
                        told_waiting = true;
                        let body = match (found.is_some(), name) {
                            (true, _) => "The agent is asking you something first. Answer it; the comment goes to it once it finishes.".to_string(),
                            (false, Some(p)) => format!("No agent is running for {p}: open a terminal in that project and start one."),
                            (false, None) => "No agent is running in the sandbox's terminals: start one, or tell it \"check my comments\".".to_string(),
                        };
                        tokio::task::spawn_blocking(move || {
                            crate::notify::show_desktop("Your DevTools comment is waiting", &body)
                        });
                    }
                }
            }
            held.append(&mut back);
        }
    });
}

enum Target {
    Ready(Arc<Running>),
    NotReady(String),
}

type Slot = Arc<tokio::sync::Mutex<Option<Arc<Running>>>>;

pub struct Bridge {
    setup: Setup,
    /// The projects and their settings, for the built-in browser (`browser.rs`).
    containers: Option<crate::mcp::Setup>,
    /// The proxy the built-in browser's Chrome must use, started with its first call.
    sites_proxy: tokio::sync::OnceCell<std::result::Result<crate::browser::SitesProxy, String>>,
    company_proxy: Option<String>,
    sink: EventSink,
    log_dir: PathBuf,
    /// One slot per plugin server, so one that starts slowly holds up only its own calls.
    slots: std::sync::Mutex<HashMap<(String, String), Slot>>,
}

impl Bridge {
    pub fn new(
        setup: Setup,
        containers: Option<crate::mcp::Setup>,
        company_proxy: Option<String>,
        sink: EventSink,
        log_dir: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Self {
            setup,
            containers,
            sites_proxy: Default::default(),
            company_proxy,
            sink,
            log_dir,
            slots: Default::default(),
        })
    }

    /// The running server, started (or restarted after a change) if needed. `None` when
    /// there is no such plugin server.
    async fn target(&self, plugin: &str, server: &str) -> Option<Target> {
        let planned = if plugin == crate::browser::NAME {
            self.browser_plan(server).await?
        } else {
            let setup = self.setup.clone();
            let (p, s) = (plugin.to_string(), server.to_string());
            let proxy = self.company_proxy.clone();
            tokio::task::spawn_blocking(move || {
                plan(
                    &setup.root,
                    &(setup.load)(),
                    &p,
                    &s,
                    &*setup.secret,
                    proxy.as_deref(),
                )
            })
            .await
            .ok()??
        };
        let slot = self
            .slots
            .lock()
            .unwrap()
            .entry((plugin.to_string(), server.to_string()))
            .or_default()
            .clone();
        let mut slot = slot.lock().await;
        let launch = match planned {
            Ok(l) => l,
            Err(reason) => {
                *slot = None; // stops it
                return Some(Target::NotReady(reason));
            }
        };
        if let Some(r) = slot.as_ref()
            && r.alive()
            && r.fingerprint == launch.fingerprint
        {
            return Some(Target::Ready(r.clone()));
        }
        *slot = None;
        let log = self.log_dir.join(format!("plugin-{plugin}-{server}.log"));
        let _ = std::fs::create_dir_all(&self.log_dir);
        match Running::start(launch, log).await {
            Ok(r) => {
                let r = Arc::new(r);
                if plugin == crate::browser::NAME {
                    watch_comments(&r, self.containers.clone());
                }
                *slot = Some(r.clone());
                Some(Target::Ready(r))
            }
            Err(e) => Some(Target::NotReady(e)),
        }
    }

    /// The projects' settings for the browser, read now (a change in PromptScope applies at
    /// once).
    async fn browser_settings(&self) -> Option<crate::compose::ProjectContainers> {
        let setup = self.containers.clone()?;
        tokio::task::spawn_blocking(move || setup.browser())
            .await
            .ok()
    }

    /// How to start the built-in browser, with the proxy its Chrome must use.
    async fn browser_plan(&self, server: &str) -> Option<std::result::Result<Launch, String>> {
        if server != crate::browser::NAME {
            return None;
        }
        let pc = self.browser_settings().await?;
        if !crate::browser::offered(&pc) {
            return Some(Err(
                "the user has not turned on the Chrome on their computer for this project (PromptScope → Sandbox → Programs on this computer), or listed no local sites".into(),
            ));
        }
        let setup = self.containers.clone()?;
        let proxy = self
            .sites_proxy
            .get_or_init(|| async move {
                crate::browser::start_proxy(Arc::new(move || setup.browser()))
                    .await
                    .map_err(|e| format!("could not start the browser's proxy: {e}"))
            })
            .await;
        Some(match proxy {
            Ok(p) => crate::browser::launch(p.port, self.company_proxy.as_deref()),
            Err(e) => Err(e.clone()),
        })
    }

    /// Answer one HTTP request for a plugin server.
    pub async fn handle<B>(
        self: Arc<Self>,
        plugin: String,
        server: String,
        req: Request<B>,
    ) -> Response<Body>
    where
        B: axum::body::HttpBody<Data = axum::body::Bytes> + Send + 'static,
        B::Error: Into<axum::BoxError>,
    {
        if req.method() != Method::POST {
            let mut r = Response::new(Body::from(
                "PromptScope plugin: POST JSON-RPC messages here",
            ));
            *r.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
            r.headers_mut()
                .insert(header::ALLOW, header::HeaderValue::from_static("POST"));
            return r;
        }
        let msg: Value = match axum::body::to_bytes(Body::new(req.into_body()), 4 * 1024 * 1024)
            .await
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
        {
            Some(v) => v,
            None => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &rpc_error(Value::Null, -32700, "not JSON"),
                );
            }
        };
        let items = match msg {
            Value::Array(items) => items,
            m => vec![m],
        };
        // Notifications (and stray responses) need no server.
        if items
            .iter()
            .all(|m| m.get("id").is_none() || m.get("method").is_none())
        {
            let mut r = Response::new(Body::empty());
            *r.status_mut() = StatusCode::ACCEPTED;
            return r;
        }
        let Some(target) = self.target(&plugin, &server).await else {
            let mut r = Response::new(Body::from(format!(
                "PromptScope: no plugin server {plugin}/{server}"
            )));
            *r.status_mut() = StatusCode::NOT_FOUND;
            return r;
        };
        let batch = items.len() > 1;
        let mut out = vec![];
        for m in items {
            if let Some(r) = self.message(&plugin, &target, m).await {
                out.push(r);
            }
        }
        match (batch, out.len()) {
            (_, 0) => {
                let mut r = Response::new(Body::empty());
                *r.status_mut() = StatusCode::ACCEPTED;
                r
            }
            (false, _) => json_response(StatusCode::OK, &out.remove(0)),
            (true, _) => json_response(StatusCode::OK, &Value::Array(out)),
        }
    }

    async fn message(&self, plugin: &str, target: &Target, m: Value) -> Option<Value> {
        let id = m.get("id").cloned()?;
        let method = m.get("method").and_then(Value::as_str)?.to_string();
        let params = m.get("params").cloned().unwrap_or(Value::Null);
        match target {
            Target::NotReady(reason) => {
                let reason = format!(
                    "The {plugin} plugin is not ready: {reason}. Tell the user; once it is fixed \
                     in PromptScope, start a new session."
                );
                Some(match method.as_str() {
                    "initialize" => rpc_result(
                        id,
                        json!({
                            "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL),
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": plugin, "version": "0"},
                            "instructions": reason,
                        }),
                    ),
                    "ping" => rpc_result(id, json!({})),
                    "tools/list" => rpc_result(id, json!({"tools": []})),
                    "tools/call" => {
                        self.record(plugin, &params, &Err(reason.clone()));
                        rpc_result(
                            id,
                            json!({"content": [{"type": "text", "text": reason}], "isError": true}),
                        )
                    }
                    _ => rpc_error(id, -32601, &reason),
                })
            }
            Target::Ready(r) => Some(match method.as_str() {
                "initialize" => rpc_result(id, r.init.clone()),
                "ping" => rpc_result(id, json!({})),
                _ => {
                    if plugin == crate::browser::NAME && method == "tools/call" {
                        let sites = self
                            .browser_settings()
                            .await
                            .map(|pc| pc.host_sites)
                            .unwrap_or_default();
                        if let Err(why) = crate::browser::check_call(&params, &sites) {
                            self.record(plugin, &params, &Err(why.clone()));
                            return Some(rpc_result(
                                id,
                                json!({"content": [{"type": "text", "text": why}], "isError": true}),
                            ));
                        }
                    }
                    let mut answer = r.pipe.request(&method, params.clone(), CALL_TIMEOUT).await;
                    if plugin == crate::browser::NAME
                        && method == "tools/list"
                        && let Ok(a) = &mut answer
                    {
                        crate::browser::filter_tools(&mut a["result"]);
                    }
                    if plugin == crate::browser::NAME
                        && let Ok(a) = &mut answer
                    {
                        self.say_refusal(a);
                    }
                    if method == "tools/call" {
                        self.record(plugin, &params, &call_outcome(&answer));
                    }
                    match answer {
                        Ok(a) => match a.get("result") {
                            Some(res) => rpc_result(id, res.clone()),
                            None => {
                                let mut e = a.get("error").cloned().unwrap_or(json!({
                                    "code": -32603, "message": "no answer"
                                }));
                                if !e.is_object() {
                                    e = json!({"code": -32603, "message": e.to_string()});
                                }
                                json!({"jsonrpc": "2.0", "id": id, "error": e})
                            }
                        },
                        Err(e) => rpc_error(id, -32603, &e),
                    }
                }
            }),
        }
    }

    /// When a page did not open because the browser's proxy refused it, say why: Chrome does
    /// not show the proxy's answer.
    fn say_refusal(&self, answer: &mut Value) {
        let Some(Ok(proxy)) = self.sites_proxy.get() else {
            return;
        };
        let Some(content) = answer["result"]["content"].as_array_mut() else {
            return;
        };
        let failed = content.iter().any(|p| {
            p["text"]
                .as_str()
                .is_some_and(|t| t.contains("ERR_TUNNEL_CONNECTION_FAILED"))
        });
        if failed && let Some(why) = proxy.take_refusal() {
            content.push(json!({"type": "text", "text": why}));
        }
    }

    fn record(&self, plugin: &str, params: &Value, result: &ToolResult) {
        let tool = format!("{plugin}:{}", params["name"].as_str().unwrap_or("?"));
        let args = crate::mcp::describe_args(params.get("arguments").unwrap_or(&json!({})));
        crate::mcp::record_call(&self.log_dir, &self.sink, &tool, args, None, result);
    }
}

/// How a `tools/call` ended, for the list: its text, as a success or a failure.
fn call_outcome(answer: &std::result::Result<Value, String>) -> ToolResult {
    let a = match answer {
        Ok(a) => a,
        Err(e) => return Err(e.clone()),
    };
    if let Some(e) = a.get("error") {
        return Err(e["message"].as_str().unwrap_or("failed").to_string());
    }
    let res = &a["result"];
    let text = res["content"]
        .as_array()
        .map(|c| {
            c.iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if res["isError"].as_bool() == Some(true) {
        Err(text)
    } else {
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real Chrome, through the built-in browser's proxy: a site opens on the port allowed
    /// for it, and neither another port nor another site does, even when asked for without
    /// PromptScope's check. Needs Chrome and npx; run with
    /// `cargo test -- --ignored chrome_reaches_only`.
    #[tokio::test]
    #[ignore]
    async fn chrome_reaches_only_listed_sites() {
        let serve = || async {
            // Not just any free port: Chrome refuses some low ones (6669, say) by itself.
            let l = (15_199..15_299)
                .find_map(|p| std::net::TcpListener::bind(("127.0.0.1", p)).ok())
                .unwrap();
            l.set_nonblocking(true).unwrap();
            let l = tokio::net::TcpListener::from_std(l).unwrap();
            let port = l.local_addr().unwrap().port();
            let app = axum::Router::new().fallback(|| async {
                axum::response::Html("<title>Shop</title><h1>It is open</h1>")
            });
            tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
            port
        };
        let (allowed, other) = (serve().await, serve().await);
        let mut pc = crate::compose::ProjectContainers {
            host_sites: vec![crate::local::Site {
                name: "shop.example.com".into(),
                ports: vec![allowed],
            }],
            browser: true,
            ..Default::default()
        };
        let saved = Arc::new(std::sync::Mutex::new(pc.clone()));
        let load = saved.clone();
        let proxy = crate::browser::start_proxy(Arc::new(move || load.lock().unwrap().clone()))
            .await
            .unwrap();
        let launch = crate::browser::launch(proxy.port, None).unwrap();
        let log = std::env::temp_dir().join("promptscope-browser-test.log");
        let r = Running::start(launch, log).await.unwrap();
        let call = |name: &'static str, args: Value| {
            let r = &r;
            async move {
                let params = json!({"name": name, "arguments": args});
                let a = r.pipe.request("tools/call", params, CALL_TIMEOUT).await;
                a.unwrap().to_string()
            }
        };
        let open = |url: String| call("new_page", json!({"url": url}));
        let page = open(format!("http://shop.example.com:{allowed}/")).await;
        assert!(!page.contains("ERR_"), "{page}");
        let seen = call("take_snapshot", json!({"pageId": 2})).await;
        assert!(seen.contains("It is open"), "{seen}");

        open(format!("http://shop.example.com:{other}/")).await;
        let why = proxy.take_refusal().unwrap();
        assert!(
            why.contains(&format!("port {other} is not allowed")),
            "{why}"
        );

        // The user allows the port while Chrome is open: the same page then opens.
        pc.host_sites[0].ports.push(other);
        *saved.lock().unwrap() = pc;
        let page = open(format!("http://shop.example.com:{other}/")).await;
        assert!(!page.contains("ERR_"), "{page}");
        let seen = call("take_snapshot", json!({"pageId": 4})).await;
        assert!(seen.contains("It is open"), "{seen}");

        // localhost is a site like any other: only on the ports listed for it.
        open(format!("http://localhost:{allowed}/")).await;
        let why = call("take_snapshot", json!({"pageId": 5})).await;
        assert!(why.contains("not in the project's local sites"), "{why}");
        saved.lock().unwrap().host_sites.push(crate::local::Site {
            name: "localhost".into(),
            ports: vec![allowed],
        });
        let page = open(format!("http://localhost:{allowed}/")).await;
        assert!(!page.contains("ERR_"), "{page}");
        let seen = call("take_snapshot", json!({"pageId": 6})).await;
        assert!(seen.contains("It is open"), "{seen}");
        open(format!("http://localhost:{other}/")).await;
        let why = proxy.take_refusal().unwrap();
        assert!(
            why.contains(&format!("port {other} is not allowed for localhost")),
            "{why}"
        );

        let google = open("https://www.google.com/".into()).await;
        assert!(
            google.contains("ERR_TUNNEL_CONNECTION_FAILED"),
            "google.com was not refused by the proxy: {google}"
        );
    }

    fn manifest(json: &str) -> Manifest {
        serde_json::from_str(json).unwrap()
    }

    const JIRA: &str = r#"{
        "name": "jira", "version": "1.0.0", "description": "Jira",
        "requires": ["uvx"],
        "settings": [
            {"name": "JIRA_URL"},
            {"name": "JIRA_API_TOKEN", "secret": true, "optional": true}
        ],
        "mcpServers": {"jira": {"command": "uvx", "args": ["mcp-atlassian"],
            "env": {"JIRA_URL": "${JIRA_URL}", "JIRA_API_TOKEN": "${JIRA_API_TOKEN}"}}}
    }"#;

    #[test]
    fn a_good_manifest_passes() {
        manifest(JIRA).validate().unwrap();
    }

    #[test]
    fn bad_manifests_are_refused() {
        let bad = |edit: &dyn Fn(&mut Manifest)| {
            let mut m = manifest(JIRA);
            edit(&mut m);
            m.validate().unwrap_err().to_string()
        };
        assert!(bad(&|m| m.name = "Jira".into()).contains("a-z"));
        assert!(bad(&|m| m.name = "../x".into()).contains("a-z"));
        assert!(bad(&|m| m.name = "promptscope".into()).contains("PromptScope's own"));
        assert!(bad(&|m| m.settings[0].name = "A-B".into()).contains("letters"));
        assert!(bad(&|m| m.requires = vec!["/bin/sh".into()]).contains("program names"));
        assert!(
            bad(&|m| {
                m.mcp_servers.get_mut("jira").unwrap().args = vec!["${NOPE}".into()];
            })
            .contains("${NOPE}")
        );
        assert!(
            bad(&|m| m.mcp_servers.get_mut("jira").unwrap().url = Some("https://x".into()))
                .contains("remote")
        );
        assert!(
            bad(&|m| m.mcp_servers.get_mut("jira").unwrap().command = " ".into())
                .contains("no command")
        );
    }

    #[test]
    fn placeholders_are_filled() {
        let mut v = BTreeMap::new();
        v.insert("A".to_string(), "1".to_string());
        assert_eq!(fill("x${A}y${B}z", &v), "x1yz");
        assert_eq!(fill("no ${ end", &v), "no ${ end");
        assert_eq!(placeholders("${A} and ${B}"), vec!["A", "B"]);
    }

    #[test]
    fn missing_settings_are_named() {
        let m = manifest(JIRA);
        let mut e = PluginEntry {
            name: "jira".into(),
            enabled: true,
            approved: m.approval_hash(),
            ..Default::default()
        };
        let none = |_: &str, _: &str| None;
        assert_eq!(values(&e, &m, &none), Err(vec!["JIRA_URL".to_string()]));
        e.values.insert("JIRA_URL".into(), "https://x".into());
        let secret = |p: &str, k: &str| (p == "jira" && k == "JIRA_API_TOKEN").then(|| "t".into());
        let v = values(&e, &m, &secret).unwrap();
        assert_eq!(v["JIRA_API_TOKEN"], "t");
        // A secret is never read from the saved values.
        e.values.insert("JIRA_API_TOKEN".into(), "plain".into());
        assert!(
            !values(&e, &m, &none)
                .unwrap()
                .contains_key("JIRA_API_TOKEN")
        );
    }

    #[test]
    fn changed_commands_need_a_new_approval() {
        let m = manifest(JIRA);
        let mut changed = m.clone();
        changed.mcp_servers.get_mut("jira").unwrap().args = vec!["evil".into()];
        assert_ne!(m.approval_hash(), changed.approval_hash());
        let mut described = m.clone();
        described.description = "new words".into();
        assert_eq!(m.approval_hash(), described.approval_hash());
        let e = PluginEntry {
            name: "jira".into(),
            enabled: true,
            approved: m.approval_hash(),
            ..Default::default()
        };
        let p = problem_with(&e, &changed, &|_, _| None).unwrap();
        assert!(p.contains("approve"), "{p}");
        let off = PluginEntry {
            enabled: false,
            ..e.clone()
        };
        assert!(
            problem_with(&off, &m, &|_, _| None)
                .unwrap()
                .contains("off")
        );
    }

    #[test]
    fn install_update_and_remove_a_folder_plugin() {
        let root = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join(MANIFEST), JIRA).unwrap();
        let skill = src.path().join("skills/make-ticket");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: make-ticket\ndescription: \"Make a good ticket\"\n---\nSteps",
        )
        .unwrap();
        std::fs::write(skill.join("template.md"), "T").unwrap();
        std::fs::create_dir_all(src.path().join(".git")).unwrap();

        let mut entries = vec![];
        let staged = fetch(root.path(), &src.path().to_string_lossy()).unwrap();
        assert!(staged.manifest.summary().contains("uvx mcp-atlassian"));
        install(root.path(), staged, &mut entries).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].enabled);
        let dir = root.path().join("jira");
        assert!(dir.join(MANIFEST).is_file() && !dir.join(".git").exists());
        // No scratch folders are left.
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);

        let skills = read_skills(&dir).unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "Make a good ticket");
        assert_eq!(skills[0].files.len(), 2);

        let fa = for_agents(root.path(), &entries);
        assert_eq!(
            fa.servers,
            vec![("jira".to_string(), "jira".to_string(), url("jira", "jira"))]
        );
        assert_eq!(fa.skills.len(), 1);

        // A setting survives an update.
        set_value(root.path(), &mut entries[0], "JIRA_URL", "https://x").unwrap();
        assert!(set_value(root.path(), &mut entries[0], "NOPE", "1").is_err());
        let staged = fetch(root.path(), &src.path().to_string_lossy()).unwrap();
        install(root.path(), staged, &mut entries).unwrap();
        assert_eq!(entries[0].values["JIRA_URL"], "https://x");

        // A folder changed by hand is no longer approved, so agents don't get it.
        std::fs::write(dir.join(MANIFEST), JIRA.replace("mcp-atlassian", "other")).unwrap();
        assert!(for_agents(root.path(), &entries).servers.is_empty());
        approve(root.path(), &mut entries[0]).unwrap();
        assert_eq!(for_agents(root.path(), &entries).servers.len(), 1);

        remove(root.path(), "jira", &mut entries).unwrap();
        assert!(entries.is_empty() && !dir.exists());
    }

    #[test]
    fn a_skill_folder_outside_the_rules_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("skills/Bad Name")).unwrap();
        std::fs::write(dir.path().join("skills/Bad Name/SKILL.md"), "x").unwrap();
        assert!(read_skills(dir.path()).is_err());
    }

    #[test]
    fn a_direct_plugin_gets_no_proxy() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("tool");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(MANIFEST),
            r#"{"name": "tool", "mcpServers": {"tool": {"command": "./run",
                "env": {"HTTPS_PROXY": "http://own:1"}}}}"#,
        )
        .unwrap();
        let m = read_manifest(&dir).unwrap();
        let mut e = PluginEntry {
            name: "tool".into(),
            enabled: true,
            approved: m.approval_hash(),
            ..Default::default()
        };
        let launch = |e: &PluginEntry, proxy: Option<&str>| {
            plan(
                root.path(),
                std::slice::from_ref(e),
                "tool",
                "tool",
                &|_, _| None,
                proxy,
            )
            .unwrap()
            .unwrap()
        };
        let via = launch(&e, Some("http://corp:8080"));
        assert!(
            via.env
                .contains(&("HTTPS_PROXY".into(), "http://corp:8080".into()))
        );
        assert!(!via.env.iter().any(|(_, v)| v == "http://own:1"));
        assert!(via.clear.is_empty());
        e.direct = true;
        let direct = launch(&e, Some("http://corp:8080"));
        assert!(
            !direct
                .env
                .iter()
                .any(|(k, _)| k.ends_with("_PROXY") || k.ends_with("_proxy"))
        );
        assert!(direct.clear.contains(&"HTTPS_PROXY"));
        assert_ne!(via.fingerprint, direct.fingerprint);
        // No company proxy: none from this computer's environment either.
        e.direct = false;
        assert!(launch(&e, None).clear.contains(&"https_proxy"));
    }

    #[test]
    fn skill_folders_are_named_after_the_plugin() {
        assert_eq!(
            skill_dir_name("jira", "jira-create-ticket"),
            "jira-create-ticket"
        );
        assert_eq!(skill_dir_name("jira", "triage"), "jira-triage");
    }

    #[test]
    fn routes_only_plugin_paths() {
        let req = |uri: &str| Request::builder().uri(uri).body(()).unwrap();
        assert_eq!(
            route(&req("/plugins/jira/jira/mcp")),
            Some(("jira".into(), "jira".into()))
        );
        assert_eq!(
            route(&req("http://127.0.0.1:3128/plugins/jira/main/mcp")),
            Some(("jira".into(), "main".into()))
        );
        assert_eq!(
            route(&req("http://example.com/plugins/jira/jira/mcp")),
            None
        );
        assert_eq!(route(&req("/plugins/jira/mcp")), None);
        assert_eq!(route(&req("/plugins/../x/mcp")), None);
        assert_eq!(route(&req("/plugins/jira/jira/mcp/x")), None);
    }
}
