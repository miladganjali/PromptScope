//! The project's Docker Compose stack, as agents in the sandbox may drive it through the
//! MCP server (`mcp.rs`): reading and checking the compose file, the approval of its
//! contents, running `docker compose` and joining the sandbox to the stack's networks.
//!
//! The compose file lives in the project folder, so an agent can edit it. Two things keep
//! that from reaching the host:
//! 1. `check` refuses settings that give a container power over the host (privileged mode,
//!    host namespaces, the Docker socket, files outside the project folder), approved or not.
//! 2. `up` and `build` only run a configuration whose hash the user approved.
//!
//! Both work on `docker compose config` output, so `extends`, `include`, overrides and
//! `.env` interpolation are already resolved and nothing can hide in them.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Compose files looked for in the project folder when none are chosen.
pub const DEFAULT_FILES: &[&str] = &[
    "compose.yaml",
    "compose.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
];

/// The compose file used when none is chosen: the first of `DEFAULT_FILES` in the project
/// folder, else in one of its subfolders (alphabetically), as in `core/docker-compose.yml`.
pub fn find_default(dir: &Path) -> Option<PathBuf> {
    let in_dir = |d: &Path| {
        DEFAULT_FILES
            .iter()
            .map(|f| d.join(f))
            .find(|p| p.is_file())
    };
    if let Some(f) = in_dir(dir) {
        return Some(f);
    }
    let mut subs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            !n.starts_with('.') && !matches!(n.as_str(), "node_modules" | "vendor" | "target")
        })
        .map(|e| e.path())
        .collect();
    subs.sort();
    subs.iter().find_map(|d| in_dir(d))
}

/// What the user chose for one project folder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ProjectContainers {
    /// Offer the containers tools to agents in the sandbox.
    pub enabled: bool,
    /// Compose files, relative to the project folder. Empty: the first of `DEFAULT_FILES`.
    pub files: Vec<String>,
    /// Compose profiles to turn on (`--profile`). Services with a profile are left out
    /// unless one of theirs is chosen. Empty: none, or what `COMPOSE_PROFILES` says.
    pub profiles: Vec<String>,
    /// Services the agent may run commands in (`exec`).
    pub exec_services: Vec<String>,
    /// Connect the sandbox to the stack's networks, so services are reached by name.
    pub join_network: bool,
    /// SHA-256 of the approved configuration.
    pub approved: Option<String>,
    /// Refuse settings that give a container power over this computer (the Docker socket,
    /// privileged mode, files outside the project…), even when approved. Off by default:
    /// many stacks need some of them, and the user approves them like any other setting.
    pub strict: bool,
    /// Programs on this computer the agent may run (`run_on_host`). Empty: none.
    pub host_programs: Vec<HostProgram>,
    /// Ports on this computer that the sandbox may open, at `host.docker.internal:<port>`:
    /// a dev server started with `run_on_host`, for example.
    pub host_ports: Vec<u16>,
    /// Sites on this computer the sandbox may open by their name (`example.com`, which the
    /// hosts file points here), on the ports allowed for each (`local.rs`).
    pub host_sites: Vec<crate::local::Site>,
    /// Give agents a Chrome on this computer that opens only `host_sites` (`browser.rs`).
    pub browser: bool,
}

impl ProjectContainers {
    /// The ports the sandbox may open on this computer as `host.docker.internal`: the user's
    /// "Other ports", and those of `localhost` when it is one of the sites.
    pub fn open_ports(&self) -> Vec<u16> {
        let mut ports = self.host_ports.clone();
        let own = |s: &&crate::local::Site| s.name == crate::local::LOCALHOST;
        ports.extend(self.host_sites.iter().filter(own).flat_map(|s| &s.ports));
        ports.sort_unstable();
        ports.dedup();
        ports
    }

    /// The sites the sandbox opens by their name: all but `localhost`, which is itself there.
    pub fn named_sites(&self) -> Vec<crate::local::Site> {
        let mut sites = self.host_sites.clone();
        sites.retain(|s| s.name != crate::local::LOCALHOST);
        sites
    }

    /// Whether agents in the sandbox get the PromptScope MCP server at all.
    pub fn offers_tools(&self) -> bool {
        self.enabled
            || !self.host_programs.is_empty()
            || !self.host_ports.is_empty()
            || !self.host_sites.is_empty()
    }
}

/// A program on this computer that agents in the sandbox may run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct HostProgram {
    /// What the agent asks for, e.g. `yarn` or `blender`.
    pub name: String,
    /// The program on this computer.
    pub path: PathBuf,
    /// Ask before each run that isn't always-allowed (the default); off: run without asking.
    pub ask: bool,
    /// Runs the user always allows: the command line, and a hash of the script it ran
    /// (so an edited `package.json` script needs a new approval).
    pub allowed: Vec<AllowedRun>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct AllowedRun {
    pub command: String,
    pub script_hash: Option<String>,
}

impl Default for ProjectContainers {
    fn default() -> Self {
        Self {
            enabled: false,
            files: vec![],
            profiles: vec![],
            exec_services: vec![],
            join_network: true,
            approved: None,
            strict: false,
            host_programs: vec![],
            host_ports: vec![],
            host_sites: vec![],
            browser: false,
        }
    }
}

/// A compose project: the folder and the files to pass with `-f`.
#[derive(Debug, Clone)]
pub struct Project {
    pub dir: PathBuf,
    pub files: Vec<PathBuf>,
    /// Profiles passed with `--profile`.
    pub profiles: Vec<String>,
}

impl Project {
    /// The project for these settings; fails when no compose file is found.
    pub fn new(dir: &Path, pc: &ProjectContainers) -> Result<Self> {
        let files: Vec<PathBuf> = if pc.files.iter().any(|f| !f.trim().is_empty()) {
            pc.files
                .iter()
                .map(|f| f.trim())
                .filter(|f| !f.is_empty())
                .map(|f| dir.join(f))
                .collect()
        } else {
            find_default(dir).into_iter().collect()
        };
        if files.is_empty() {
            bail!(
                "no compose file in {} or its subfolders (looked for {}). Choose one under Sandbox → Project containers → Compose files",
                dir.display(),
                DEFAULT_FILES.join(", ")
            );
        }
        for f in &files {
            if !f.is_file() {
                bail!("compose file not found: {}", f.display());
            }
            if !inside(f, dir) {
                bail!(
                    "compose file is outside the project folder: {}",
                    f.display()
                );
            }
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            files,
            profiles: pc.profiles.clone(),
        })
    }

    /// `docker compose -f … <args>`, run in the first file's folder. That folder is Compose's
    /// own project directory: relative paths and `.env` are found from there, as when you run
    /// `docker compose` next to the file yourself.
    fn command(&self, args: &[&str]) -> std::process::Command {
        let mut c = crate::sandbox::docker();
        c.arg("compose");
        for f in &self.files {
            c.arg("-f").arg(f);
        }
        for p in &self.profiles {
            c.arg("--profile").arg(p);
        }
        let workdir = self
            .files
            .first()
            .and_then(|f| f.parent())
            .unwrap_or(&self.dir);
        c.args(args).current_dir(workdir);
        c
    }

    /// Run `docker compose <args>`, giving up after `timeout`. Returns the exit status and
    /// the end of the combined output.
    pub fn run(&self, args: &[&str], timeout: Duration) -> Result<(bool, String)> {
        run_capped(self.command(args), timeout)
    }

    /// Run `docker compose <args>` for its whole output.
    pub fn run_whole(&self, args: &[&str], timeout: Duration) -> Result<Ran> {
        run_whole(self.command(args), timeout)
    }

    /// The resolved configuration, as `docker compose config` prints it. Env files are not
    /// read into it, so where they come from can be checked.
    /// Every profile the compose files name, whichever are chosen.
    pub fn all_profiles(&self) -> Result<Vec<String>> {
        let all = Project {
            profiles: vec!["*".into()],
            ..self.clone()
        };
        Ok(all.config()?.profiles())
    }

    pub fn config(&self) -> Result<Config> {
        // Only stdout holds the configuration; warnings go to stderr. It is read whole: a
        // big stack's configuration is longer than a tool result may be.
        let o = run_full(
            self.command(&["config", "--format", "json", "--no-env-resolution"]),
            Duration::from_secs(60),
        )?;
        match o.ok {
            None => bail!("`docker compose config` did not finish within 60 seconds"),
            Some(false) => bail!(
                "the compose file is not valid: {}",
                if o.stderr.trim().is_empty() {
                    o.stdout.trim()
                } else {
                    o.stderr.trim()
                }
            ),
            Some(true) => {}
        }
        let value: Value = serde_json::from_str(&o.stdout)
            .with_context(|| "reading `docker compose config` output")?;
        let mut cfg = Config::new(value);
        cfg.warnings = compose_warnings(&o.stderr);
        Ok(cfg)
    }
}

/// The resolved configuration of a compose project.
#[derive(Debug, Clone)]
pub struct Config {
    pub value: Value,
    /// What `docker compose config` warned about, e.g. a variable that is not set.
    pub warnings: Vec<String>,
}

impl Config {
    pub fn new(value: Value) -> Self {
        Self {
            value,
            warnings: vec![],
        }
    }

    pub fn name(&self) -> String {
        self.value["name"].as_str().unwrap_or("").to_string()
    }

    /// The profiles the services name, sorted.
    pub fn profiles(&self) -> Vec<String> {
        let mut out: BTreeSet<String> = BTreeSet::new();
        if let Some(services) = self.value["services"].as_object() {
            for s in services.values() {
                if let Some(p) = s["profiles"].as_array() {
                    out.extend(p.iter().filter_map(Value::as_str).map(String::from));
                }
            }
        }
        out.into_iter().collect()
    }

    pub fn services(&self) -> Vec<String> {
        self.value["services"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The Docker names of the networks the stack creates (not external ones).
    pub fn networks(&self) -> Vec<String> {
        let mut used: BTreeSet<String> = BTreeSet::new();
        if let Some(services) = self.value["services"].as_object() {
            for s in services.values() {
                if s.get("network_mode").is_some() {
                    continue;
                }
                match s.get("networks").and_then(Value::as_object) {
                    Some(n) => used.extend(n.keys().cloned()),
                    None => {
                        used.insert("default".into());
                    }
                }
            }
        }
        let nets = self.value["networks"].as_object();
        used.into_iter()
            .filter_map(|key| {
                let n = nets.and_then(|m| m.get(&key))?;
                if n["external"].as_bool() == Some(true) {
                    return None;
                }
                Some(
                    n["name"]
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| format!("{}_{key}", self.name())),
                )
            })
            .collect()
    }

    /// SHA-256 of the configuration: what an approval is for.
    pub fn hash(&self) -> String {
        let text = serde_json::to_string(&self.value).unwrap_or_default();
        let d = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
        d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// One `path = value` line per setting, sorted: what the approval screen compares.
    pub fn flat(&self) -> Vec<String> {
        let mut out = vec![];
        flatten("", &self.value, &mut out);
        out.sort();
        out
    }
}

fn flatten(prefix: &str, v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) if !m.is_empty() => {
            for (k, v) in m {
                let p = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(&p, v, out);
            }
        }
        Value::Array(a) if !a.is_empty() => {
            for (i, v) in a.iter().enumerate() {
                flatten(&format!("{prefix}[{i}]"), v, out);
            }
        }
        Value::Null => {}
        other => out.push(format!("{prefix} = {other}")),
    }
}

/// Lines only in `old` (`-`) and only in `new` (`+`).
pub fn diff(old: &[String], new: &[String]) -> Vec<String> {
    let (a, b): (BTreeSet<&String>, BTreeSet<&String>) =
        (old.iter().collect(), new.iter().collect());
    let mut out: Vec<String> = a.difference(&b).map(|l| format!("- {l}")).collect();
    out.extend(b.difference(&a).map(|l| format!("+ {l}")));
    out.sort_by(|x, y| x[2..].cmp(&y[2..]));
    out
}

/// What changed between two `Config::flat` lists, one line per service, network or
/// volume: `+ New service \`worker\``, `~ service \`api\` changed: image, volumes`.
pub fn summarize(old: &[String], new: &[String]) -> Vec<String> {
    const KINDS: [(&str, &str); 5] = [
        ("services", "service"),
        ("networks", "network"),
        ("volumes", "volume"),
        ("configs", "config"),
        ("secrets", "secret"),
    ];
    // An item of a top-level map, and the field below it: `services.api.volumes[0]…`.
    let split = |line: &str| -> (String, String, String) {
        let path = line.split(" = ").next().unwrap_or(line);
        let mut parts = path.splitn(3, '.');
        let kind = parts.next().unwrap_or("");
        match (parts.next(), parts.next()) {
            (Some(name), field) if KINDS.iter().any(|(k, _)| *k == kind) => (
                kind.into(),
                name.split(['[', ' ']).next().unwrap_or(name).into(),
                field
                    .unwrap_or("")
                    .split(['.', '['])
                    .next()
                    .unwrap_or("")
                    .into(),
            ),
            _ => (
                kind.split('[').next().unwrap_or(kind).into(),
                String::new(),
                String::new(),
            ),
        }
    };
    let has = |list: &[String], kind: &str, name: &str| {
        list.iter().any(|l| {
            let (k, n, _) = split(l);
            k == kind && n == name
        })
    };
    let mut groups: Vec<((String, String), BTreeSet<String>)> = vec![];
    for line in diff(old, new) {
        let (kind, name, field) = split(&line[2..]);
        let i = match groups.iter().position(|(k, _)| k.0 == kind && k.1 == name) {
            Some(i) => i,
            None => {
                groups.push(((kind, name), BTreeSet::new()));
                groups.len() - 1
            }
        };
        if !field.is_empty() {
            groups[i].1.insert(field);
        }
    }
    groups
        .into_iter()
        .map(|((kind, name), fields)| {
            let Some((_, what)) = KINDS.iter().find(|(k, _)| *k == kind) else {
                return format!("~ {kind} changed");
            };
            if !has(old, &kind, &name) {
                format!("+ New {what} `{name}`")
            } else if !has(new, &kind, &name) {
                format!("- {what} `{name}` removed")
            } else if fields.is_empty() {
                format!("~ {what} `{name}` changed")
            } else {
                let fields: Vec<String> = fields.into_iter().collect();
                format!("~ {what} `{name}` changed: {}", fields.join(", "))
            }
        })
        .collect()
}

/// The result of checking a configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Checked {
    /// Settings that give a container power over this computer. They need the user's
    /// approval like any setting, and are refused outright when `strict` is on.
    pub risky: Vec<String>,
    /// Settings that work but that the user should know about.
    pub warnings: Vec<String>,
}

const HOST_MODES: &[&str] = &["pid", "ipc", "uts", "userns_mode", "cgroup"];

/// Check every service for settings that would give a container power over the host.
pub fn check(cfg: &Config, project_dir: &Path) -> Checked {
    let mut refused: Vec<String> = vec![];
    let mut warnings: Vec<String> = vec![];
    let v = &cfg.value;
    let mut refuse = |s: String| refused.push(s);
    let outside = |p: &str| !path_is_inside(p, project_dir);

    if let Some(services) = v["services"].as_object() {
        for (name, s) in services {
            let at = |what: &str| format!("{name}: {what}");
            if s["privileged"].as_bool() == Some(true) {
                refuse(at("privileged mode"));
            }
            for key in ["cap_add", "devices", "device_cgroup_rules"] {
                if s[key].as_array().is_some_and(|a| !a.is_empty()) {
                    refuse(at(&format!("`{key}`")));
                }
            }
            if let Some(opts) = s["security_opt"].as_array() {
                for o in opts.iter().filter_map(Value::as_str) {
                    let l = o.to_ascii_lowercase();
                    if l.contains("unconfined") || l.contains("disable") {
                        refuse(at(&format!("security_opt `{o}`")));
                    }
                }
            }
            if let Some(m) = s["network_mode"].as_str()
                && (m == "host" || m.starts_with("container:"))
            {
                refuse(at(&format!("network_mode `{m}`")));
            }
            for key in HOST_MODES {
                if let Some(m) = s[*key].as_str()
                    && (m == "host" || m.starts_with("container:"))
                {
                    refuse(at(&format!("{key} `{m}`")));
                }
            }
            if s["cgroup_parent"].as_str().is_some_and(|p| !p.is_empty()) {
                refuse(at("`cgroup_parent`"));
            }
            if let Some(from) = s["volumes_from"].as_array() {
                for f in from.iter().filter_map(Value::as_str) {
                    if f.starts_with("container:") {
                        refuse(at(&format!("volumes_from `{f}`")));
                    }
                }
            }
            for vol in s["volumes"].as_array().into_iter().flatten() {
                let ty = vol["type"].as_str().unwrap_or("");
                let src = vol["source"].as_str().unwrap_or("");
                if mentions_docker(src) {
                    refuse(at(&format!("mounts the Docker engine ({src})")));
                } else if ty == "npipe" {
                    refuse(at(&format!("mounts the named pipe {src}")));
                } else if ty == "bind" && outside(src) {
                    refuse(at(&format!("mounts {src}, outside the project folder")));
                }
            }
            for f in s["env_file"].as_array().into_iter().flatten() {
                let p = f["path"].as_str().or(f.as_str()).unwrap_or("");
                if outside(p) {
                    refuse(at(&format!("env_file {p}, outside the project folder")));
                }
            }
            if let Some(b) = s.get("build").filter(|b| b.is_object()) {
                if let Some(ctx) = b["context"].as_str()
                    && !is_remote(ctx)
                    && outside(ctx)
                {
                    refuse(at(&format!(
                        "build context {ctx}, outside the project folder"
                    )));
                }
                if let Some(extra) = b["additional_contexts"].as_object() {
                    for (k, ctx) in extra {
                        let ctx = ctx.as_str().unwrap_or("");
                        if !is_remote(ctx) && outside(ctx) {
                            refuse(at(&format!(
                                "build context `{k}` {ctx}, outside the project folder"
                            )));
                        }
                    }
                }
                if b["network"].as_str() == Some("host") {
                    refuse(at("build network `host`"));
                }
                if b["privileged"].as_bool() == Some(true) {
                    refuse(at("privileged build"));
                }
                if b["entitlements"].as_array().is_some_and(|a| !a.is_empty()) {
                    refuse(at("build entitlements"));
                }
                if b["ssh"].as_array().is_some_and(|a| !a.is_empty()) {
                    refuse(at("build uses this computer's SSH agent"));
                }
            }
            for port in s["ports"].as_array().into_iter().flatten() {
                let ip = port["host_ip"].as_str().unwrap_or("");
                if port["published"].is_null() {
                    continue;
                }
                if ip.is_empty() || ip == "0.0.0.0" || ip == "::" {
                    warnings.push(format!(
                        "{name}: port {} is open to your network, not only this computer",
                        port["published"]
                            .as_str()
                            .map(String::from)
                            .unwrap_or_else(|| port["published"].to_string())
                    ));
                }
            }
        }
    }
    for key in ["secrets", "configs"] {
        for (name, item) in v[key].as_object().into_iter().flatten() {
            if let Some(f) = item["file"].as_str()
                && outside(f)
            {
                refuse(format!("{key} `{name}`: {f}, outside the project folder"));
            }
        }
    }
    for (name, n) in v["networks"].as_object().into_iter().flatten() {
        if n["name"].as_str() == Some("host") || n["driver"].as_str() == Some("host") {
            refuse(format!("network `{name}` is the host's network"));
        }
    }
    for (name, vol) in v["volumes"].as_object().into_iter().flatten() {
        if let Some(dev) = vol["driver_opts"]["device"].as_str()
            && !dev.is_empty()
            && outside(dev)
        {
            refuse(format!(
                "volume `{name}` binds {dev}, outside the project folder"
            ));
        }
    }
    refused.sort();
    refused.dedup();
    Checked {
        risky: refused,
        warnings,
    }
}

fn mentions_docker(p: &str) -> bool {
    let l = p.to_ascii_lowercase().replace('\\', "/");
    l.contains("docker.sock") || l.contains("docker_engine") || l.contains("dockerdesktop")
}

fn is_remote(ctx: &str) -> bool {
    let l = ctx.to_ascii_lowercase();
    l.starts_with("http://")
        || l.starts_with("https://")
        || l.starts_with("git@")
        || l.starts_with("git://")
        || l.starts_with("docker-image://")
        || l.starts_with("service:")
}

/// Whether `p` (a path from the compose config) is inside `dir`, both written out and with
/// links followed, so a link inside the project cannot point out of it.
pub fn path_is_inside(p: &str, dir: &Path) -> bool {
    if p.is_empty() {
        return true;
    }
    let path = PathBuf::from(p);
    if !path.is_absolute() && !p.starts_with('/') {
        return inside(&dir.join(&path), dir);
    }
    inside(&path, dir)
}

fn inside(p: &Path, dir: &Path) -> bool {
    let lexical = starts_with(&normalize(p), &normalize(dir));
    // Follow links when the path exists: a link inside the project may point anywhere.
    let real = match (std::fs::canonicalize(p), std::fs::canonicalize(dir)) {
        (Ok(a), Ok(b)) => starts_with(&normalize(&a), &normalize(&b)),
        (Err(_), _) => true, // nothing there yet: Docker creates an empty folder
        (_, Err(_)) => false,
    };
    lexical && real
}

/// The parts of a path with `.` and `..` resolved, lowercased on Windows.
fn normalize(p: &Path) -> Vec<String> {
    let mut parts: Vec<String> = vec![];
    let text = p.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text).to_string();
    for c in Path::new(&text).components() {
        match c {
            Component::ParentDir => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            Component::CurDir => {}
            other => parts.push(other.as_os_str().to_string_lossy().to_string()),
        }
    }
    // Windows paths may come with either slash, so compare the parts themselves.
    let parts: Vec<String> = parts
        .into_iter()
        .flat_map(|s| {
            s.split(['/', '\\'])
                .filter(|x| !x.is_empty())
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .collect();
    if cfg!(windows) {
        parts.into_iter().map(|s| s.to_lowercase()).collect()
    } else {
        parts
    }
}

fn starts_with(p: &[String], dir: &[String]) -> bool {
    p.len() >= dir.len() && p[..dir.len()] == *dir
}

/// What a command printed, kept apart.
struct Output {
    /// `None` when it was stopped after the timeout.
    ok: Option<bool>,
    stdout: String,
    stderr: String,
}

/// Run a command, killing it after `timeout`.
fn run_full(mut cmd: std::process::Command, timeout: Duration) -> Result<Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running docker (is Docker installed?)")?;
    let mut readers = vec![];
    for r in [
        Box::new(child.stdout.take().context("stdout")?) as Box<dyn Read + Send>,
        Box::new(child.stderr.take().context("stderr")?),
    ] {
        readers.push(std::thread::spawn(move || {
            let mut r = r;
            let mut buf = vec![];
            let _ = r.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        }));
    }
    let start = Instant::now();
    let ok = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s.success());
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut texts = readers.into_iter().map(|r| r.join().unwrap_or_default());
    Ok(Output {
        ok,
        stdout: texts.next().unwrap_or_default(),
        stderr: texts.next().unwrap_or_default(),
    })
}

/// A tool result an agent reads should not be longer than this.
const CAP: usize = 16_000;

/// A command that ended, with everything it printed.
#[derive(Debug)]
pub struct Ran {
    pub ok: bool,
    pub text: String,
    /// Why PromptScope or a limit ended it, if one did.
    pub stopped: Option<String>,
}

impl Ran {
    pub fn is_cut(&self) -> bool {
        self.text.chars().count() > CAP
    }

    /// The last 16,000 characters, and why it was stopped.
    pub fn capped(&self) -> String {
        let mut out = self.text.clone();
        if self.is_cut() {
            let skip = out.chars().count() - CAP;
            out = format!(
                "…(earlier output cut)\n{}",
                out.chars().skip(skip).collect::<String>()
            );
        }
        if let Some(why) = &self.stopped {
            out.push_str(&format!("\n({why})"));
        }
        out
    }
}

/// Run a command, killing it after `timeout`.
fn run_whole(cmd: std::process::Command, timeout: Duration) -> Result<Ran> {
    let o = run_full(cmd, timeout)?;
    Ok(Ran {
        ok: o.ok == Some(true),
        text: both(&o.stdout, &o.stderr),
        stopped: o
            .ok
            .is_none()
            .then(|| format!("stopped after {} seconds", timeout.as_secs())),
    })
}

/// Run a command, killing it after `timeout`. Returns success and the last 16,000
/// characters of stdout and stderr (tool results go to a model, so they stay short).
pub fn run_capped(cmd: std::process::Command, timeout: Duration) -> Result<(bool, String)> {
    let r = run_whole(cmd, timeout)?;
    Ok((r.ok, r.capped()))
}

/// Standard output, then error.
pub fn both(stdout: &str, stderr: &str) -> String {
    let mut out = String::new();
    for text in [stdout, stderr] {
        if !text.trim().is_empty() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(text);
        }
    }
    out
}

/// Docker Compose's warnings (`level=warning msg="…"`), as plain sentences.
fn compose_warnings(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| match l.split_once("msg=") {
            Some((_, m)) => m
                .trim()
                .trim_matches('"')
                .replace("\\\"", "\"")
                .replace("\\\\", "\\"),
            None => l.to_string(),
        })
        .collect()
}

/// Where the approved configuration is kept, for the comparison when it changes.
fn approved_file(project_dir: &Path) -> PathBuf {
    let key = crate::sandbox::fnv(&project_dir.to_string_lossy().to_lowercase());
    crate::settings::data_dir()
        .join("approved-compose")
        .join(format!("{key:016x}.txt"))
}

/// Remember `cfg` as the approved configuration of `project_dir`.
pub fn save_approved(project_dir: &Path, cfg: &Config) -> Result<()> {
    let f = approved_file(project_dir);
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(f, cfg.flat().join("\n") + "\n")?;
    Ok(())
}

/// The lines of the last approved configuration, if there is one.
pub fn load_approved(project_dir: &Path) -> Vec<String> {
    std::fs::read_to_string(approved_file(project_dir))
        .map(|s| s.lines().map(String::from).collect())
        .unwrap_or_default()
}

/// Everything the approval screen shows.
#[derive(Debug, Clone)]
pub struct Report {
    pub name: String,
    pub services: Vec<String>,
    pub checked: Checked,
    pub hash: String,
    pub approved: bool,
    /// Changes since the last approval (empty when approved or never approved).
    pub changes: Vec<String>,
    /// The same changes, one line per service: `summarize`.
    pub summary: Vec<String>,
    pub config: Config,
    /// Every profile the compose files name, chosen or not.
    pub profiles: Vec<String>,
}

/// Read, check and compare the project's configuration.
pub fn report(project_dir: &Path, pc: &ProjectContainers) -> Result<Report> {
    let project = Project::new(project_dir, pc)?;
    let config = project.config()?;
    // A Compose too old for `--profile "*"` only shows the chosen ones.
    let mut profiles = project.all_profiles().unwrap_or_else(|_| config.profiles());
    for p in &pc.profiles {
        if !profiles.contains(p) {
            profiles.push(p.clone());
        }
    }
    let hash = config.hash();
    let approved = pc.approved.as_deref() == Some(hash.as_str());
    let (changes, summary) = match approved {
        true => (vec![], vec![]),
        false => {
            let old = load_approved(project_dir);
            if old.is_empty() {
                (vec![], vec![])
            } else {
                let new = config.flat();
                (diff(&old, &new), summarize(&old, &new))
            }
        }
    };
    let mut checked = check(&config, project_dir);
    checked.warnings.extend(
        config
            .warnings
            .iter()
            .map(|w| format!("docker compose: {w}")),
    );
    Ok(Report {
        name: config.name(),
        services: config.services(),
        checked,
        hash,
        approved,
        changes,
        summary,
        config,
        profiles,
    })
}

// ------------------------------------------------------------------ the sandbox's network

/// Connect the sandbox to the stack's networks that exist and let it reach them through
/// its firewall (except their gateway, which is this computer on Docker Engine). Returns
/// the networks joined.
pub fn join_networks(cfg: &Config) -> Result<Vec<String>> {
    let mut joined = vec![];
    for net in cfg.networks() {
        let Ok(info) = docker_out(&[
            "network",
            "inspect",
            &net,
            "--format",
            "{{range .IPAM.Config}}{{.Subnet}}|{{.Gateway}} {{end}}",
        ]) else {
            continue; // not created yet
        };
        if let Err(e) = docker_out(&["network", "connect", &net, crate::sandbox::CONTAINER])
            && !e.to_string().contains("already exists")
        {
            return Err(e).with_context(|| format!("connecting the sandbox to {net}"));
        }
        let mut script = String::new();
        for pair in info.split_whitespace() {
            let (subnet, gw) = pair.split_once('|').unwrap_or((pair, ""));
            if !valid_net(subnet) {
                continue;
            }
            let tool = if subnet.contains(':') {
                "ip6tables"
            } else {
                "iptables"
            };
            if valid_net(gw) && !gw.is_empty() {
                script.push_str(&format!(
                    "{tool} -C OUTPUT -d {gw} -j DROP 2>/dev/null || {tool} -A OUTPUT -d {gw} -j DROP\n"
                ));
            }
            script.push_str(&format!(
                "{tool} -C OUTPUT -d {subnet} -j ACCEPT 2>/dev/null || {tool} -A OUTPUT -d {subnet} -j ACCEPT\n"
            ));
        }
        if !script.is_empty() {
            docker_out(&[
                "exec",
                "-u",
                "root",
                crate::sandbox::CONTAINER,
                "sh",
                "-c",
                &script,
            ])
            .with_context(|| format!("opening the sandbox firewall to {net}"))?;
        }
        joined.push(net);
    }
    Ok(joined)
}

/// Disconnect the sandbox from the stack's networks (before `down`, which cannot remove a
/// network that still has the sandbox on it) and close the firewall to them again.
pub fn leave_networks(cfg: &Config) {
    for net in cfg.networks() {
        if let Ok(info) = docker_out(&[
            "network",
            "inspect",
            &net,
            "--format",
            "{{range .IPAM.Config}}{{.Subnet}}|{{.Gateway}} {{end}}",
        ]) {
            let mut script = String::new();
            for pair in info.split_whitespace() {
                let (subnet, gw) = pair.split_once('|').unwrap_or((pair, ""));
                let tool = if subnet.contains(':') {
                    "ip6tables"
                } else {
                    "iptables"
                };
                if valid_net(subnet) {
                    script.push_str(&format!(
                        "{tool} -D OUTPUT -d {subnet} -j ACCEPT 2>/dev/null\n"
                    ));
                }
                if valid_net(gw) && !gw.is_empty() {
                    script.push_str(&format!("{tool} -D OUTPUT -d {gw} -j DROP 2>/dev/null\n"));
                }
            }
            script.push_str("true\n");
            let _ = docker_out(&[
                "exec",
                "-u",
                "root",
                crate::sandbox::CONTAINER,
                "sh",
                "-c",
                &script,
            ]);
        }
        let _ = docker_out(&["network", "disconnect", &net, crate::sandbox::CONTAINER]);
    }
}

/// Only digits, hex, dots, colons and one slash: safe to put in a shell line.
fn valid_net(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_hexdigit() || ".:/".contains(c))
}

fn docker_out(args: &[&str]) -> Result<String> {
    let mut c = crate::sandbox::docker();
    c.args(args);
    let (ok, out) = run_capped(c, Duration::from_secs(60))?;
    if !ok {
        bail!("{}", out.trim());
    }
    Ok(out.trim().to_string())
}

/// Services by name, for a quick check of a tool's argument.
pub fn has_service(cfg: &Config, name: &str) -> bool {
    cfg.value["services"].get(name).is_some()
}

/// `BTreeMap` of settings per project folder, keyed the same way on every OS.
pub type PerProject = BTreeMap<String, ProjectContainers>;

pub fn key(project_dir: &Path) -> String {
    let s = project_dir.to_string_lossy().replace('\\', "/");
    let s = s.trim_end_matches('/').to_string();
    if cfg!(windows) { s.to_lowercase() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dir() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\work\shop")
        } else {
            PathBuf::from("/work/shop")
        }
    }

    fn p(rel: &str) -> String {
        dir().join(rel).to_string_lossy().to_string()
    }

    fn cfg(service: Value) -> Config {
        Config::new(json!({"name": "shop", "services": {"api": service}}))
    }

    #[test]
    fn changes_are_summed_up_per_service() {
        let old = Config::new(json!({"name": "shop", "services": {
            "api": {"image": "api:1", "ports": [{"target": 80}]},
            "old": {"image": "old:1", "command": ["a"], "environment": {"A": "1"}, "volumes": [{"source": "x"}]},
        }})).flat();
        let new = Config::new(json!({"name": "shop", "services": {
            "api": {"image": "api:2", "ports": [{"target": 80}], "volumes": [{"source": "d", "target": "/d"}]},
            "worker": {"image": "w:1", "profiles": ["dev"]},
        }, "volumes": {"data": {"name": "shop_data"}}})).flat();
        assert_eq!(
            summarize(&old, &new),
            [
                "~ service `api` changed: image, volumes",
                "- service `old` removed",
                "+ New service `worker`",
                "+ New volume `data`",
            ]
        );
    }

    #[test]
    fn chosen_profiles_reach_every_compose_command() {
        let c = Config::new(json!({"services": {
            "db": {},
            "api": {"profiles": ["dev"]},
            "e2e": {"profiles": ["test", "dev"]},
        }}));
        assert_eq!(c.profiles(), ["dev", "test"]);
        let project = Project {
            dir: dir(),
            files: vec![dir().join("compose.yaml")],
            profiles: vec!["dev".into(), "test".into()],
        };
        let args: Vec<String> = project
            .command(&["up", "-d"])
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let at = args.iter().position(|a| a == "up").unwrap();
        assert_eq!(
            &args[at - 4..at],
            ["--profile", "dev", "--profile", "test"],
            "{args:?}"
        );
    }

    #[test]
    fn a_plain_stack_passes() {
        let c = cfg(json!({
            "image": "nginx",
            "volumes": [{"type": "bind", "source": p("web"), "target": "/usr/share/nginx/html"},
                        {"type": "volume", "source": "data", "target": "/data"}],
            "ports": [{"host_ip": "127.0.0.1", "target": 80, "published": "8080"}],
            "env_file": [{"path": p(".env")}],
            "build": {"context": p("api"), "dockerfile": "Dockerfile"},
        }));
        assert_eq!(check(&c, &dir()), Checked::default());
    }

    #[test]
    fn host_powers_are_refused() {
        let c = cfg(json!({
            "privileged": true,
            "cap_add": ["SYS_ADMIN"],
            "devices": [{"source": "/dev/sda"}],
            "security_opt": ["seccomp:unconfined"],
            "network_mode": "host",
            "pid": "host",
            "ipc": "host",
            "userns_mode": "host",
            "cgroup_parent": "x",
            "volumes_from": ["container:other"],
        }));
        let r = check(&c, &dir()).risky;
        for want in [
            "privileged",
            "cap_add",
            "devices",
            "unconfined",
            "network_mode",
            "pid `host`",
            "ipc `host`",
            "userns_mode",
            "cgroup_parent",
            "volumes_from",
        ] {
            assert!(
                r.iter().any(|x| x.contains(want)),
                "{want} missing in {r:?}"
            );
        }
    }

    #[test]
    fn files_outside_the_project_are_refused() {
        let home = if cfg!(windows) {
            r"C:\Users\me"
        } else {
            "/home/me"
        };
        let c = Config::new(json!({
            "name": "shop",
            "services": {"api": {
                "volumes": [{"type": "bind", "source": home, "target": "/host"},
                            {"type": "bind", "source": "/var/run/docker.sock", "target": "/var/run/docker.sock"},
                            {"type": "npipe", "source": r"\\.\pipe\x", "target": "/p"},
                            {"type": "bind", "source": p("../other"), "target": "/o"}],
                "env_file": [{"path": format!("{home}/.aws/credentials")}],
                "build": {"context": home, "network": "host", "ssh": ["default"]},
            }},
            "secrets": {"s": {"file": format!("{home}/.ssh/id_rsa")}},
            "volumes": {"v": {"driver_opts": {"type": "none", "o": "bind", "device": home}}},
            "networks": {"h": {"name": "host", "external": true}},
        }));
        let r = check(&c, &dir()).risky;
        assert!(r.iter().any(|x| x.contains("Docker engine")), "{r:?}");
        assert!(r.iter().any(|x| x.contains("named pipe")), "{r:?}");
        assert!(r.iter().any(|x| x.contains("other")), "{r:?}");
        assert!(r.iter().any(|x| x.contains("env_file")), "{r:?}");
        assert!(r.iter().any(|x| x.contains("build context")), "{r:?}");
        assert!(r.iter().any(|x| x.contains("build network")), "{r:?}");
        assert!(r.iter().any(|x| x.contains("SSH")), "{r:?}");
        assert!(r.iter().any(|x| x.contains("secrets")), "{r:?}");
        assert!(r.iter().any(|x| x.contains("volume `v`")), "{r:?}");
        assert!(r.iter().any(|x| x.contains("host's network")), "{r:?}");
        assert!(
            r.iter().any(|x| x.contains(&format!("mounts {home}"))),
            "{r:?}"
        );
    }

    #[test]
    fn open_ports_are_a_warning() {
        let c = cfg(json!({"ports": [{"target": 6379, "published": "6379"}]}));
        let ch = check(&c, &dir());
        assert!(ch.risky.is_empty());
        assert_eq!(ch.warnings.len(), 1);
    }

    #[test]
    fn paths_are_compared_by_their_parts() {
        let d = dir();
        assert!(path_is_inside(&p("a/b"), &d));
        assert!(path_is_inside(&p("."), &d));
        assert!(!path_is_inside(&p("../shop-other"), &d));
        assert!(!path_is_inside(&format!("{}-other", d.display()), &d));
        assert!(path_is_inside("relative/dir", &d));
        if cfg!(windows) {
            assert!(path_is_inside(r"c:/WORK/Shop/x", &d));
        }
    }

    #[test]
    fn links_out_of_the_project_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let secret = root.path().join("secret");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&secret).unwrap();
        let link = project.join("link");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&secret, &link).is_ok();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(&secret, &link).is_ok();
        if !made {
            return; // creating links needs developer mode on Windows
        }
        assert!(!path_is_inside(&link.to_string_lossy(), &project));
        assert!(path_is_inside(
            &project.join("real").to_string_lossy(),
            &project
        ));
    }

    #[test]
    fn hash_and_diff_follow_the_settings() {
        let a = cfg(json!({"image": "nginx"}));
        let b = cfg(json!({"image": "nginx", "privileged": true}));
        assert_ne!(a.hash(), b.hash());
        assert_eq!(a.hash(), cfg(json!({"image": "nginx"})).hash());
        assert_eq!(
            diff(&a.flat(), &b.flat()),
            vec!["+ services.api.privileged = true"]
        );
    }

    #[test]
    fn networks_are_the_ones_the_stack_creates() {
        let c = Config::new(json!({
            "name": "shop",
            "services": {"a": {"networks": {"default": null, "back": null}},
                         "b": {"network_mode": "service:a"},
                         "c": {"networks": {"ext": null}}},
            "networks": {"default": {"name": "shop_default"}, "back": {"name": "shop_back"},
                         "ext": {"name": "shared", "external": true}},
        }));
        assert_eq!(c.networks(), vec!["shop_back", "shop_default"]);
    }

    #[test]
    fn the_compose_file_may_be_in_a_subfolder() {
        let root = tempfile::tempdir().unwrap();
        let core = root.path().join("core");
        std::fs::create_dir_all(&core).unwrap();
        std::fs::create_dir_all(root.path().join("node_modules/x")).unwrap();
        std::fs::write(root.path().join("node_modules/x/compose.yaml"), "").unwrap();
        std::fs::write(core.join("docker-compose.yml"), "services: {}").unwrap();
        assert_eq!(
            find_default(root.path()),
            Some(core.join("docker-compose.yml"))
        );
        std::fs::write(root.path().join("compose.yaml"), "services: {}").unwrap();
        assert_eq!(
            find_default(root.path()),
            Some(root.path().join("compose.yaml"))
        );
        // Commands run next to the first file, so its .env and relative paths are found.
        let p = Project::new(
            root.path(),
            &ProjectContainers {
                files: vec!["core/docker-compose.yml".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let c = p.command(&["ps"]);
        assert_eq!(c.get_current_dir(), Some(core.as_path()));
        assert!(!c.get_args().any(|a| a == "--project-directory"));
    }

    /// Uses the real `docker compose`; skipped where Docker is not installed.
    #[test]
    fn a_big_config_with_warnings_is_read() {
        let mut version = crate::sandbox::docker();
        version.args(["compose", "version"]);
        if !run_capped(version, Duration::from_secs(20)).is_ok_and(|(ok, _)| ok) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut yaml = String::from("version: \"3.7\"\nservices:\n");
        for i in 0..120 {
            yaml.push_str(&format!(
                "  svc{i}:\n    image: nginx:alpine\n    environment:\n      A: ${{NOT_SET_{i}}}\n      LONG: \"{}\"\n",
                "x".repeat(100)
            ));
        }
        std::fs::write(dir.path().join("compose.yaml"), yaml).unwrap();
        let p = Project::new(dir.path(), &ProjectContainers::default()).unwrap();
        let cfg = p.config().unwrap();
        assert_eq!(cfg.services().len(), 120);
        assert!(serde_json::to_string(&cfg.value).unwrap().len() > 16_000);
        assert!(
            cfg.warnings.iter().any(|w| w.contains("obsolete")),
            "{:?}",
            cfg.warnings
        );
        assert!(
            cfg.warnings.iter().any(|w| w.contains("NOT_SET_")),
            "{:?}",
            cfg.warnings
        );
    }

    #[test]
    fn compose_warnings_read_as_sentences() {
        let w = compose_warnings(
            "time=\"2026-12-09T18:00:00Z\" level=warning msg=\"The \\\"DC_X\\\" variable is not set. Defaulting to a blank string.\"\n\n",
        );
        assert_eq!(
            w,
            vec!["The \"DC_X\" variable is not set. Defaulting to a blank string."]
        );
        let w = compose_warnings(
            r#"level=warning msg="D:\\RSO\\core\\docker-compose.yml: `version` is obsolete""#,
        );
        assert_eq!(
            w,
            vec![r"D:\RSO\core\docker-compose.yml: `version` is obsolete"]
        );
    }

    #[test]
    fn network_values_are_safe_for_the_shell() {
        assert!(valid_net("172.18.0.0/16"));
        assert!(valid_net("fd00::/64"));
        assert!(!valid_net("1.2.3.4; rm -rf /"));
    }
}
