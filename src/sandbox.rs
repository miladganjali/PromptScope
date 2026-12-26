//! The Docker sandbox: a Linux desktop (noVNC) with AI agents preinstalled, whose only way
//! out is PromptScope's intercept proxy (`mitm.rs`). Driven through the `docker` command,
//! so nothing beyond Docker itself is needed.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::projects::{SandboxProject, WORKSPACE};

pub const IMAGE: &str = "promptscope-sandbox";
pub const CONTAINER: &str = "promptscope-sandbox";
pub const HOME_VOLUME: &str = "promptscope-home";
pub const DEFAULT_PROXY_PORT: u16 = 8899;
/// On the container: the projects in it, as JSON.
const PROJECTS_LABEL: &str = "promptscope.projects";

/// A project in the sandbox and what the user allows its agents.
pub type ProjectSettings = (SandboxProject, crate::compose::ProjectContainers);

pub const DEFAULT_DESKTOP_PORT: u16 = 6080;
/// The published base image (desktop, firewall, relay, open-source agents).
const BASE_DOCKERFILE: &str = include_str!("../sandbox/base.Dockerfile");
/// The proprietary tools, built on the user's machine on top of the base.
const AGENTS_DOCKERFILE: &str = include_str!("../sandbox/agents.Dockerfile");
/// VS Code, appended to the agents layer for the desktop image.
const VSCODE_DOCKERFILE: &str = include_str!("../sandbox/vscode.Dockerfile");
/// Ends the user's build script in the generated Dockerfile.
const SCRIPT_END: &str = "PROMPTSCOPE_SCRIPT";

/// Which sandbox: a terminal with the CLI agents, or a whole Linux desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxKind {
    /// bash and the CLI agents; no desktop. Smaller and quicker to set up.
    #[default]
    Terminal,
    /// A Linux desktop in the browser with Firefox and VS Code.
    Desktop,
}

impl SandboxKind {
    pub fn label(self) -> &'static str {
        match self {
            SandboxKind::Terminal => "Terminal only",
            SandboxKind::Desktop => "Full desktop",
        }
    }

    /// The target in base.Dockerfile.
    fn target(self) -> &'static str {
        match self {
            SandboxKind::Terminal => "terminal",
            SandboxKind::Desktop => "desktop",
        }
    }
}

/// What the sandbox image is made of, from the settings.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImageSpec {
    pub kind: SandboxKind,
    /// apt package names, or `npm:<package>` (the settings file's `extra_packages`).
    pub extra_packages: Vec<String>,
    /// The user's own bash script, run as root at the end of the build. Not checked.
    pub build_script: String,
}

/// Whether the build script can go in the generated Dockerfile.
pub fn check_script(script: &str) -> Result<()> {
    if script.lines().any(|l| l.trim() == SCRIPT_END) {
        bail!("the build script may not contain a line `{SCRIPT_END}`");
    }
    Ok(())
}
/// Where `.github/workflows/sandbox-image.yml` publishes the base image.
pub const BASE_REPO: &str = "ghcr.io/miladganjali/promptscope-sandbox-base";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// The `docker` command is not installed.
    NoDocker,
    /// Docker is installed but its engine is not running (the message says why).
    EngineDown(String),
    /// The image for this version has not been built yet.
    NoImage,
    Stopped,
    Running,
}

impl Status {
    pub fn label(&self) -> &'static str {
        match self {
            Status::NoDocker => "Docker not installed",
            Status::EngineDown(_) => "Docker not running",
            Status::NoImage => "Image not built",
            Status::Stopped => "Stopped",
            Status::Running => "Running",
        }
    }
}

pub(crate) fn docker() -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))] // only Windows changes it
    let mut c = Command::new("docker");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

fn run(args: &[&str]) -> Result<String> {
    let out = docker()
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("running docker (is Docker installed?)")?;
    if !out.status.success() {
        bail!(
            "docker {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The base image for this version and kind: tagged with the first 12 hex digits of the
/// SHA-256 of `base.Dockerfile`, as the publishing workflow computes it with `sha256sum`,
/// and `-terminal` for the terminal image.
pub fn base_image(kind: SandboxKind) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, BASE_DOCKERFILE.as_bytes());
    let hex: String = digest.as_ref()[..6]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    match kind {
        SandboxKind::Desktop => format!("{BASE_REPO}:{hex}"),
        SandboxKind::Terminal => format!("{BASE_REPO}:{hex}-terminal"),
    }
}

/// The agents layer (with VS Code for the desktop), then a layer for the extra packages
/// from the settings (apt package names, or `npm:<package>` for global npm packages), then
/// the user's build script.
pub fn recipe(spec: &ImageSpec) -> String {
    let (npm, apt): (Vec<&str>, Vec<&str>) = spec
        .extra_packages
        .iter()
        .map(|s| s.trim())
        .filter(|s| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "@/:._+-".contains(c))
        })
        .partition(|s| s.starts_with("npm:"));
    let mut r = AGENTS_DOCKERFILE.to_string();
    if spec.kind == SandboxKind::Desktop {
        r.push_str(VSCODE_DOCKERFILE);
    }
    if !apt.is_empty() {
        r.push_str(&format!(
            "\nRUN apt-get update && apt-get install -y --no-install-recommends {} && rm -rf /var/lib/apt/lists/*\n",
            apt.join(" ")
        ));
    }
    if !npm.is_empty() {
        let names: Vec<&str> = npm.iter().map(|s| &s[4..]).collect();
        r.push_str(&format!(
            "\nRUN npm install -g --no-fund --no-audit {}\n",
            names.join(" ")
        ));
    }
    let script = spec.build_script.trim();
    if !script.is_empty() {
        r.push_str(&format!(
            "\n# Your build script, from PromptScope's settings. PromptScope does not check it.\nRUN <<'{SCRIPT_END}'\nset -e\n{script}\n{SCRIPT_END}\n"
        ));
    }
    r
}

/// FNV-1a: a stable hash, so the tag only changes when the recipe does.
pub(crate) fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// `promptscope-sandbox:<version>-<kind>-<hash of the base image and the recipe>`. Each
/// kind and script has its own tag, so switching never removes the other image.
pub fn image_tag(spec: &ImageSpec) -> String {
    format!(
        "{IMAGE}:{}-{}-{:08x}",
        env!("CARGO_PKG_VERSION"),
        spec.kind.target(),
        fnv(&format!("{}\n{}", base_image(spec.kind), recipe(spec))) as u32
    )
}

/// Whether a sandbox image from before the choice of kind (a desktop) is here; `None` when
/// Docker cannot be asked.
pub fn has_desktop_image() -> Option<bool> {
    let out = run(&["image", "ls", "--format", "{{.Tag}}", IMAGE]).ok()?;
    Some(
        out.lines()
            .any(|t| !t.trim().is_empty() && !t.contains("-terminal-")),
    )
}

fn image_exists(image: &str) -> bool {
    run(&["image", "inspect", "--format", "{{.Id}}", image]).is_ok()
}

pub fn status(spec: &ImageSpec) -> Status {
    match docker()
        .args(["version", "--format", "{{.Server.Version}}"])
        .stdin(Stdio::null())
        .output()
    {
        Err(_) => return Status::NoDocker,
        Ok(o) if !o.status.success() => {
            let err = String::from_utf8_lossy(&o.stderr);
            return Status::EngineDown(err.lines().last().unwrap_or("").trim().to_string());
        }
        Ok(_) => {}
    }
    if let Ok(state) = run(&["inspect", "-f", "{{.State.Running}}", CONTAINER])
        && state == "true"
    {
        return Status::Running;
    }
    if !image_exists(&image_tag(spec)) {
        return Status::NoImage;
    }
    Status::Stopped
}

/// Whether this is Docker Desktop, which routes `host.docker.internal` to this machine's
/// loopback. Docker Engine (Linux) does not: there the name has to be added, and it points
/// at the bridge's gateway.
fn docker_desktop() -> bool {
    run(&["info", "--format", "{{.OperatingSystem}}"]).is_ok_and(|os| os.contains("Docker Desktop"))
}

/// The CPUs and the memory (in bytes) Docker has for all containers together.
pub fn docker_capacity() -> Option<(u32, u64)> {
    parse_capacity(&run(&["info", "--format", "{{.NCPU}} {{.MemTotal}}"]).ok()?)
}

/// `None` also for zeros: Docker's client prints those when the engine does not answer.
fn parse_capacity(text: &str) -> Option<(u32, u64)> {
    let (cpus, memory) = text.trim().split_once(' ')?;
    let (cpus, memory) = (cpus.parse().ok()?, memory.parse().ok()?);
    (cpus > 0 && memory > 0).then_some((cpus, memory))
}

/// The `docker run` arguments that keep the sandbox from taking all that Docker has: the
/// project's containers, and Docker itself, need some too.
fn container_limits((cpus, memory): (u32, u64)) -> [String; 3] {
    [
        format!("--memory={}", memory / 4 * 3),
        format!("--cpus={}", (cpus - 1).max(1)),
        // Threads count too, and a desktop with a browser has many.
        "--pids-limit=4096".into(),
    ]
}

/// On Docker Engine, the bridge gateway address where containers reach this machine; the
/// intercept proxy listens there too. `None` on Docker Desktop.
pub fn engine_gateway() -> Option<std::net::IpAddr> {
    if docker_desktop() {
        return None;
    }
    run(&[
        "network",
        "inspect",
        "bridge",
        "--format",
        "{{range .IPAM.Config}}{{.Gateway}} {{end}}",
    ])
    .ok()?
    .split_whitespace()
    .filter_map(|s| s.parse::<std::net::IpAddr>().ok())
    .find(|ip| ip.is_ipv4())
}

/// The company proxy as the build container sees it: an address on this machine is reached
/// through `host.docker.internal`.
fn proxy_for_container(url: &str) -> String {
    let Ok(mut u) = reqwest::Url::parse(url) else {
        return url.to_string();
    };
    if matches!(
        u.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
    ) {
        let _ = u.set_host(Some("host.docker.internal"));
    }
    u.to_string().trim_end_matches('/').to_string()
}

/// Set up the image, calling `on_line` for each line of output:
/// 1. the base image: already here, else downloaded from GitHub, else built here
///    (`local` skips the download);
/// 2. the agents layer, the extra packages and the build script, always built here.
///
/// Builds download through `company_proxy` when there is one (Docker keeps these build
/// arguments out of the image). Downloads of the base image use Docker's own proxy setting.
pub fn build(
    spec: &ImageSpec,
    company_proxy: Option<&str>,
    local: bool,
    mut on_line: impl FnMut(String),
) -> Result<()> {
    check_script(&spec.build_script)?;
    let base = base_image(spec.kind);
    if image_exists(&base) {
        on_line(format!("Using the base image {base}."));
    } else {
        let mut built = false;
        if !local {
            on_line(format!("Downloading the base image {base} from GitHub…"));
            let mut pull = docker();
            pull.args(["pull", &base]);
            match stream(pull, None, &mut on_line) {
                Ok(()) => built = true,
                Err(e) => on_line(format!(
                    "Could not download it ({}); building it here instead.",
                    e.to_string()
                        .lines()
                        .rfind(|l| !l.trim().is_empty())
                        .unwrap_or_default()
                        .trim()
                )),
            }
        }
        if !built {
            on_line(format!("Building the base image {base} here…"));
            docker_build(
                BASE_DOCKERFILE,
                &base,
                company_proxy,
                &["--target".into(), spec.kind.target().into()],
                &mut on_line,
            )?;
        }
    }
    on_line(match spec.kind {
        SandboxKind::Terminal => "Installing Claude Code and Copilot from their vendors…".into(),
        SandboxKind::Desktop => {
            "Installing VS Code, Claude Code and Copilot from their vendors…".into()
        }
    });
    if !spec.build_script.trim().is_empty() {
        on_line("Then your build script (PromptScope does not check it).".into());
    }
    docker_build(
        &recipe(spec),
        &image_tag(spec),
        company_proxy,
        &["--build-arg".into(), format!("BASE={base}")],
        &mut on_line,
    )
}

/// `docker build` of `dockerfile` (on stdin, no context folder) into `tag`.
fn docker_build(
    dockerfile: &str,
    tag: &str,
    company_proxy: Option<&str>,
    args: &[String],
    on_line: &mut impl FnMut(String),
) -> Result<()> {
    let mut cmd = docker();
    cmd.args(["build", "--progress=plain", "-t", tag]);
    if !docker_desktop() {
        cmd.args(["--add-host", "host.docker.internal:host-gateway"]);
    }
    if let Some(p) = company_proxy {
        let p = proxy_for_container(p);
        for name in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            cmd.arg("--build-arg").arg(format!("{name}={p}"));
        }
        cmd.args(["--build-arg", "NO_PROXY=localhost,127.0.0.1"]);
    }
    cmd.args(args).arg("-");
    stream(cmd, Some(dockerfile.to_string()), on_line)
}

/// Run a docker command, feeding it `input`, and pass each output line to `on_line`.
fn stream(mut cmd: Command, input: Option<String>, on_line: &mut impl FnMut(String)) -> Result<()> {
    let mut child = cmd
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running docker (is Docker installed?)")?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().context("docker stdin")?;
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let readers: Vec<Box<dyn Read + Send>> = vec![
        Box::new(child.stdout.take().context("docker stdout")?),
        Box::new(child.stderr.take().context("docker stderr")?),
    ];
    for r in readers {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(r).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
    }
    drop(tx);
    let mut last = vec![];
    for line in rx {
        last.push(line.clone());
        if last.len() > 20 {
            last.remove(0);
        }
        on_line(line);
    }
    if !child.wait()?.success() {
        bail!("docker failed:\n{}", last.join("\n"));
    }
    Ok(())
}

pub struct StartOptions<'a> {
    pub spec: &'a ImageSpec,
    /// The projects' folders to share, each at its own path. At least one.
    pub projects: &'a [SandboxProject],
    pub ca_cert: &'a Path,
    pub proxy_port: u16,
    pub desktop_port: u16,
    pub token: &'a str,
}

/// (Re)create the container. The old one is removed first: it holds the previous run's
/// token. Sign-ins live in the home volume and are kept.
pub fn start(o: &StartOptions) -> Result<()> {
    let Some(first) = o.projects.first() else {
        bail!("choose a project folder first");
    };
    for p in o.projects {
        if !p.dir.is_dir() {
            bail!("project folder does not exist: {}", p.dir.display());
        }
    }
    let tag = image_tag(o.spec);
    if !image_exists(&tag) {
        bail!("set up the sandbox image first");
    }
    let _ = run(&["rm", "-f", CONTAINER]);
    let folders: Vec<String> = o
        .projects
        .iter()
        .map(|p| format!("type=bind,source={},target={}", p.dir.display(), p.path))
        .collect();
    let label = format!("{PROJECTS_LABEL}={}", serde_json::to_string(o.projects)?);
    // Where /workspace leads when no project is there itself.
    let start = if o.projects.iter().any(|p| p.path == WORKSPACE) {
        WORKSPACE
    } else {
        first.path.as_str()
    };
    let start = format!("PS_FIRST_PROJECT={start}");
    // The public certificate goes in as a variable, not a file mount: Docker Desktop can
    // serve a stale copy of a single bind-mounted Windows file.
    let ca = format!(
        "PS_CA_PEM={}",
        std::fs::read_to_string(o.ca_cert)
            .with_context(|| format!("reading {}", o.ca_cert.display()))?
    );
    let home = format!("type=volume,source={HOME_VOLUME},target=/home/agent");
    let publish = format!("127.0.0.1:{}:6080", o.desktop_port);
    let port = format!("PS_PROXY_PORT={}", o.proxy_port);
    let limits = docker_capacity().map(container_limits);
    let mut args = vec!["run", "-d"];
    args.extend(limits.iter().flatten().map(String::as_str));
    if !docker_desktop() {
        // Docker Engine has no host.docker.internal of its own.
        args.extend(["--add-host", "host.docker.internal:host-gateway"]);
    }
    args.extend([
        // A small init as PID 1 reaps finished processes (tmux servers of closed
        // terminals, xclip), which would otherwise stay as zombies.
        "--init",
        "--name",
        CONTAINER,
        "--hostname",
        "sandbox",
        "--cap-add",
        "NET_ADMIN",
        "--shm-size",
        "1g",
        "--label",
        &label,
        "--mount",
        &home,
        "-e",
        &start,
        "-e",
        &port,
        "-e",
        &ca,
    ]);
    for f in &folders {
        args.extend(["--mount", f]);
    }
    // Only the desktop has a page to publish.
    if o.spec.kind == SandboxKind::Desktop {
        args.extend(["-p", &publish]);
    }
    args.push(&tag);
    run(&args)?;
    // The token is handed over in a root-only file, not as a container variable: every
    // `docker exec` shell would inherit a variable.
    let mut child = docker()
        .args([
            "exec", "-i", "-u", "root", CONTAINER, "sh", "-c",
            "umask 077; cat > /run/promptscope-token.tmp && mv /run/promptscope-token.tmp /run/promptscope-token",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("handing the token to the sandbox")?;
    child
        .stdin
        .take()
        .context("docker exec stdin")?
        .write_all(o.token.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let _ = stop();
        bail!(
            "could not hand the token to the sandbox: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// The projects in the sandbox that runs now, whoever started it. Empty when none runs, or
/// when an older PromptScope started it.
pub fn running_projects() -> Vec<SandboxProject> {
    let format = format!("{{{{index .Config.Labels \"{PROJECTS_LABEL}\"}}}}");
    run(&["inspect", "-f", &format, CONTAINER])
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Run a script in the sandbox as the desktop's user, with `input` on its stdin.
/// Programs whose tmux pane is an agent's terminal.
const AGENT_COMMANDS: &[&str] = &["claude", "codex"];

/// One tmux pane in the sandbox: its tmux server (`None`: the default one, else an
/// account's), id, program and last activity.
#[derive(Debug, Clone, PartialEq)]
struct Pane {
    account: Option<String>,
    id: String,
    command: String,
    activity: u64,
    /// The folder it is in.
    folder: String,
}

/// The panes of every tmux server in the sandbox, from lines "<socket> <pane> <command>
/// <activity> <folder>".
fn parse_panes(text: &str) -> Vec<Pane> {
    text.lines()
        .filter_map(|l| {
            // The folder is last: it may have spaces in it.
            let mut f = l.splitn(5, ' ');
            let (socket, id, command, activity) = (f.next()?, f.next()?, f.next()?, f.next()?);
            let folder = f.next().unwrap_or("").to_string();
            let account = match socket {
                "default" => None,
                s => Some(s.strip_prefix("acct-")?.to_string()),
            };
            if account
                .as_deref()
                .is_some_and(|a| !crate::accounts::valid_slug(a))
                || !id.starts_with('%')
            {
                return None;
            }
            Some(Pane {
                account,
                id: id.to_string(),
                command: command.to_string(),
                activity: activity.parse().unwrap_or(0),
                folder,
            })
        })
        .collect()
}

/// Of the panes running an agent in one of the projects `within` (empty: anywhere), the one
/// an agent's hook named last (when it still runs one), else the one used most recently.
fn choose_agent_pane(
    panes: &[Pane],
    hinted: &[crate::notify::AgentPane],
    within: &[SandboxProject],
) -> Option<crate::notify::AgentPane> {
    let agents: Vec<&Pane> = panes
        .iter()
        .filter(|p| AGENT_COMMANDS.contains(&p.command.as_str()))
        .filter(|p| within.is_empty() || crate::projects::at_path(within, &p.folder).is_some())
        .collect();
    if let Some(h) = hinted.iter().find(|h| {
        agents
            .iter()
            .any(|p| p.id == h.pane && p.account == h.account)
    }) {
        return Some(h.clone());
    }
    agents
        .iter()
        .max_by_key(|p| p.activity)
        .map(|p| crate::notify::AgentPane {
            pane: p.id.clone(),
            account: p.account.clone(),
            idle: true,
        })
}

/// The terminal of the agent in the sandbox that a message about the projects `within` goes
/// to (empty: about any).
pub fn find_agent_pane(
    hinted: &[crate::notify::AgentPane],
    within: &[SandboxProject],
) -> Result<Option<crate::notify::AgentPane>> {
    let script = r#"for s in /tmp/tmux-$(id -u)/*; do [ -S "$s" ] && tmux -S "$s" list-panes -a -F "${s##*/} #{pane_id} #{pane_current_command} #{window_activity} #{pane_current_path}" 2>/dev/null; done; true"#;
    let out = docker()
        .args(["exec", "-u", "agent", CONTAINER, "sh", "-c", script])
        .stdin(Stdio::null())
        .output()
        .context("running docker (is the sandbox running?)")?;
    Ok(choose_agent_pane(
        &parse_panes(&String::from_utf8_lossy(&out.stdout)),
        hinted,
        within,
    ))
}

/// Text agents show while they ask the user something (a permission, a choice): Enter
/// there would answer for the user.
const ASKING: &[&str] = &[
    "Do you want to",
    "Yes, proceed",
    "Allow command",
    "Press enter to confirm",
    "Esc to cancel",
];

/// Whether the end of an agent's screen shows it asking the user something.
fn screen_is_asking(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = &lines[lines.len().saturating_sub(15)..];
    tail.iter().any(|l| ASKING.iter().any(|a| l.contains(a)))
}

/// Type one line into an agent's terminal in the sandbox and press Enter, as the user
/// would: the agent takes it as the user's next message. No shell: tmux gets the text as
/// one literal argument. `Ok(false)`, with nothing typed, while the agent's screen shows
/// it asking the user something.
pub fn type_into_pane(p: &crate::notify::AgentPane, line: &str) -> Result<bool> {
    let line: String = line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let socket = p.account.as_ref().map(|a| format!("acct-{a}"));
    let tmux = |command: &[&str]| -> Result<String> {
        let mut args = vec!["exec", "-u", "agent", CONTAINER, "tmux"];
        if let Some(s) = &socket {
            args.extend(["-L", s.as_str()]);
        }
        args.extend(command);
        let out = docker()
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .context("running docker (is the sandbox running?)")?;
        if !out.status.success() {
            bail!(
                "tmux could not reach the agent's terminal: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let pane = p.pane.as_str();
    if screen_is_asking(&tmux(&["capture-pane", "-p", "-t", pane])?) {
        return Ok(false);
    }
    tmux(&["send-keys", "-t", pane, "-l", "--", &line])?;
    // A separate Enter, after the text has arrived: some agents read a fast Enter as part
    // of a paste. Look again first: the agent may have started asking meanwhile.
    std::thread::sleep(std::time::Duration::from_millis(400));
    if screen_is_asking(&tmux(&["capture-pane", "-p", "-t", pane])?) {
        return Ok(false);
    }
    tmux(&["send-keys", "-t", pane, "Enter"])?;
    Ok(true)
}

fn exec_agent(script: &str, input: &[u8]) -> Result<Vec<u8>> {
    let mut child = docker()
        .args([
            "exec",
            "-i",
            "-u",
            "agent",
            "-e",
            "DISPLAY=:1",
            "-e",
            "HOME=/home/agent",
            CONTAINER,
            "sh",
            "-c",
            script,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running docker (is the sandbox running?)")?;
    let mut stdin = child.stdin.take().context("docker exec stdin")?;
    let input = input.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("is not running") || err.contains("No such container") {
            bail!("the sandbox is not running");
        }
        if err.contains("Can't open display") {
            bail!("the sandbox desktop is still starting: try again in a few seconds");
        }
        bail!("sandbox: {}", err.trim());
    }
    Ok(out.stdout)
}

/// Keep a command's whole output in the sandbox, where agents can search it (the newest 20).
/// Returns its path there.
pub fn keep_output(text: &str) -> Result<String> {
    const KEEP: &str = r#"set -e
d=/tmp/promptscope-output
mkdir -p "$d"
f=$(mktemp "$d/$(date +%Y%m%d-%H%M%S)-XXXXXX.txt")
cat > "$f"
cd "$d"
ls -1t | tail -n +21 | xargs -r rm -f --
echo "$f""#;
    let out = exec_agent(KEEP, text.as_bytes())?;
    let path = String::from_utf8_lossy(&out).trim().to_string();
    if path.is_empty() {
        bail!("the sandbox did not keep the output");
    }
    Ok(path)
}

/// Gives the agents in the sandbox their MCP servers (PromptScope's own and the plugins'),
/// the plugins' skills, a note in their instructions files, the hooks that tell PromptScope
/// when they finish (`notify.rs`) and rtk's hooks (shorter command output), in each agent's own settings,
/// keeping everything else in those files. It removes the servers and skills it gave before
/// that are gone now (it keeps their names in ~/.promptscope). A file it cannot read (JSON
/// with comments, say) is left alone. `PAYLOAD` (base64 JSON) is put in front of it.
const REGISTER_MCP: &str = r#"
import base64, json, os, shutil, sys
P = json.loads(base64.b64decode(PAYLOAD).decode())
servers, note, skills = P["servers"], P["note"], P["skills"]
NL = chr(10)
home = os.path.expanduser("~")
changed = []
STATE = home + "/.promptscope"
# Named accounts keep Claude Code and Codex in their own folders: make the ones PromptScope
# knows, then treat every account folder like the usual ones.
ACCOUNTS = home + "/.accounts"
for slug in P["accounts"]:
    for sub in ("claude", "codex"):
        os.makedirs(ACCOUNTS + "/" + slug + "/" + sub, exist_ok=True)
account_dirs = sorted(ACCOUNTS + "/" + d for d in (os.listdir(ACCOUNTS) if os.path.isdir(ACCOUNTS) else [])
                      if os.path.isdir(ACCOUNTS + "/" + d))

def load_state(name, default):
    try:
        with open(STATE + "/" + name) as f:
            v = json.load(f)
        return v if isinstance(v, list) else default
    except Exception:
        return default

def save_state(name, value):
    os.makedirs(STATE, exist_ok=True)
    with open(STATE + "/" + name, "w") as f:
        json.dump(value, f)

# Before PromptScope kept this list, it only ever added "promptscope".
names = sorted(set(load_state("servers.json", ["promptscope"])) | set(servers))

def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".promptscope-tmp"
    with open(tmp, "w", newline="") as f:
        f.write(text)
    os.replace(tmp, path)
    changed.append(path.replace(home, "~"))

def edit_json(path, key, make):
    try:
        with open(path) as f:
            data = json.load(f)
    except FileNotFoundError:
        if not servers:
            return
        data = {}
    except Exception:
        return
    if not isinstance(data, dict):
        return
    entries = data.get(key)
    if not isinstance(entries, dict):
        if not servers:
            return
        entries = {}
    before = json.dumps(entries, sort_keys=True)
    for n in names:
        if n in servers:
            entries[n] = make(servers[n])
        else:
            entries.pop(n, None)
    if json.dumps(entries, sort_keys=True) == before and key in data:
        return
    data[key] = entries
    write(path, json.dumps(data, indent=2) + NL)

claude = lambda url: {"type": "http", "url": url}
edit_json(home + "/.claude.json", "mcpServers", claude)
for d in account_dirs:
    edit_json(d + "/claude/.claude.json", "mcpServers", claude)
edit_json(home + "/.gemini/settings.json", "mcpServers", lambda url: {"httpUrl": url})
edit_json(home + "/.copilot/mcp-config.json", "mcpServers", lambda url: {"type": "http", "url": url, "tools": ["*"]})
edit_json(home + "/.config/Code/User/mcp.json", "servers", lambda url: {"type": "http", "url": url})
edit_json(home + "/.config/opencode/opencode.json", "mcp", lambda url: {"type": "remote", "url": url, "enabled": True})

def edit_codex(path):
    try:
        with open(path) as f:
            old = f.read()
    except FileNotFoundError:
        old = ""
    headers = set("[mcp_servers." + n + "]" for n in names)
    keep, skip = [], False
    for line in old.splitlines():
        if line.strip().startswith("["):
            skip = line.strip() in headers
        if not skip:
            keep.append(line)
    new = NL.join(keep).rstrip(NL)
    for n in sorted(servers):
        new = (new + NL + NL if new else "") + "[mcp_servers." + n + "]" + NL + 'url = "' + servers[n] + '"'
    if new:
        new += NL
    if new != old and (old or servers):
        write(path, new)

edit_codex(home + "/.codex/config.toml")
for d in account_dirs:
    edit_codex(d + "/codex/config.toml")
save_state("servers.json", sorted(servers))

# Skills: one copy PromptScope's note points to, and one in each agent's own skills folder.
def files_of(skill):
    return dict((rel, base64.b64decode(b)) for rel, b in skill["files"].items())

def same(dest, files):
    if not os.path.isdir(dest):
        return False
    have = {}
    for root, _, fs in os.walk(dest):
        for f in fs:
            full = os.path.join(root, f)
            with open(full, "rb") as fh:
                have[os.path.relpath(full, dest).replace(os.sep, "/")] = fh.read()
    return have == files

def put(dest, files):
    if same(dest, files):
        return
    if os.path.isdir(dest):
        shutil.rmtree(dest)
    for rel, data in files.items():
        path = dest + "/" + rel
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as f:
            f.write(data)
    changed.append(dest.replace(home, "~"))

def drop(dest):
    if os.path.isdir(dest):
        shutil.rmtree(dest)
        changed.append(dest.replace(home, "~"))

homes = [home + "/.claude/skills", home + "/.codex/skills", home + "/.gemini/skills",
         home + "/.copilot/skills", home + "/.config/opencode/skills"]
homes += [d + "/claude/skills" for d in account_dirs] + [d + "/codex/skills" for d in account_dirs]
now = [s["dir"] for s in skills]
for base in homes:
    for d in load_state("skills.json", []):
        if d not in now:
            drop(base + "/" + d)
    for s in skills:
        put(base + "/" + s["dir"], files_of(s))
OWN = STATE + "/skills"
wanted = set((s["plugin"], s["skill"]) for s in skills)
for plugin in (os.listdir(OWN) if os.path.isdir(OWN) else []):
    for skill in os.listdir(OWN + "/" + plugin):
        if (plugin, skill) not in wanted:
            drop(OWN + "/" + plugin + "/" + skill)
    if not os.listdir(OWN + "/" + plugin):
        os.rmdir(OWN + "/" + plugin)
for s in skills:
    put(OWN + "/" + s["plugin"] + "/" + s["skill"], files_of(s))
save_state("skills.json", now)

# A note in each agent's own instructions file, between markers, so the user's text stays.
START, END = "<!-- promptscope:start -->", "<!-- promptscope:end -->"

def edit_note(path):
    try:
        with open(path) as f:
            old = f.read()
    except FileNotFoundError:
        old = ""
    except Exception:
        return
    i, j = old.find(START), old.find(END)
    rest = (old[:i] + old[j + len(END):]) if 0 <= i < j else old
    rest = rest.strip(NL)
    if note:
        new = START + NL + note.strip(NL) + NL + END + NL + ((NL + rest + NL) if rest else "")
    else:
        new = (rest + NL) if rest else ""
    if new == old:
        return
    if not new:
        os.remove(path)
        changed.append(path.replace(home, "~"))
        return
    write(path, new)

for p in ["/.claude/CLAUDE.md", "/.codex/AGENTS.md", "/.gemini/GEMINI.md",
          "/.config/opencode/AGENTS.md", "/.copilot/copilot-instructions.md"]:
    edit_note(home + p)
for d in account_dirs:
    edit_note(d + "/claude/CLAUDE.md")
    edit_note(d + "/codex/AGENTS.md")

# Notifications: the agents' own hooks run promptscope-notify, which tells PromptScope on the
# user's computer that an agent finished or waits for them. Ours are known by NOTIFY's path.
notify_on = P["notify"]
NOTIFY = home + "/.local/bin/promptscope-notify"
NOTIFY_SCRIPT = '''#!/usr/bin/env python3
# PromptScope: tell PromptScope on the user's computer that an agent finished or waits for them.
# Claude Code's hooks give their JSON on stdin, Codex's notify as the last argument. Never fails,
# so the agent never waits on it.
import json, os, sys, urllib.request

def main():
    agent = sys.argv[1] if len(sys.argv) > 1 else ""
    if agent == "claude":
        kind = sys.argv[2] if len(sys.argv) > 2 else "done"
        try:
            ev = json.load(sys.stdin)
        except Exception:
            ev = {}
        msg = ev.get("message") if kind == "waiting" else None
        session = ev.get("session_id")
    elif agent == "codex":
        try:
            ev = json.loads(sys.argv[-1])
        except Exception:
            return
        if ev.get("type") != "agent-turn-complete":
            return
        kind, msg, session = "done", ev.get("last-assistant-message"), ev.get("thread-id")
    else:
        return
    body = {"agent": agent, "kind": kind, "message": msg, "session": session,
            "cwd": ev.get("cwd") or os.getcwd(), "pane": os.environ.get("TMUX_PANE"),
            "account": os.environ.get("PROMPTSCOPE_ACCOUNT")}
    body = dict((k, v) for k, v in body.items() if isinstance(v, str) and v)
    req = urllib.request.Request("http://127.0.0.1:3128/notify", data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"}, method="POST")
    urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=2).read()

try:
    main()
except Exception:
    pass
'''

def put_notify():
    try:
        with open(NOTIFY) as f:
            old = f.read()
    except FileNotFoundError:
        old = None
    if not notify_on:
        if old is not None:
            os.remove(NOTIFY)
            changed.append(NOTIFY.replace(home, "~"))
        return
    if old != NOTIFY_SCRIPT:
        write(NOTIFY, NOTIFY_SCRIPT)
    os.chmod(NOTIFY, 0o755)

def runs(group, command):
    hs = group.get("hooks") if isinstance(group, dict) else None
    return isinstance(hs, list) and any(isinstance(h, dict) and command in str(h.get("command", "")) for h in hs)

# rtk's hooks rewrite a command ("git status" to "rtk git status"), whose output is then short.
# Ours are known by RTK's path. The user's own ("rtk hook ...", from rtk init) are left alone,
# and then ours are not added. rtk may be missing in an image from before it was in there.
RTK = "/usr/local/bin/rtk"
rtk_on = P["rtk"] and os.path.exists(RTK)

def notify_hook(event, kind):
    return (event, NOTIFY, {"hooks": [{"type": "command", "command": NOTIFY + " claude " + kind, "timeout": 5}]}, notify_on)

def rtk_hook(event, matcher, agent, after=""):
    hook = {"type": "command", "command": RTK + " hook " + agent + after}
    return (event, RTK, {"matcher": matcher, "hooks": [hook]}, rtk_on)

# wanted: (event, the text our command contains, the group with our hook, whether it is on).
def edit_hooks(path, wanted):
    any_on = any(on for _, _, _, on in wanted)
    try:
        with open(path) as f:
            data = json.load(f)
    except FileNotFoundError:
        if not any_on:
            return
        data = {}
    except Exception:
        return
    if not isinstance(data, dict):
        return
    before = json.dumps(data, sort_keys=True)
    hooks = data.get("hooks")
    if not isinstance(hooks, dict):
        if not any_on:
            return
        hooks = {}
    for event, mark, ours, on in wanted:
        groups = hooks.get(event)
        if not isinstance(groups, list):
            if not on:
                continue
            groups = []
        at = [i for i, g in enumerate(groups) if runs(g, mark)]
        groups = [g for i, g in enumerate(groups) if i not in at[1:]]
        if at and on:
            groups[at[0]] = ours
        elif at:
            del groups[at[0]]
        elif on and not (mark == RTK and any(runs(g, "rtk hook ") for g in groups)):
            groups.append(ours)
        if groups:
            hooks[event] = groups
        else:
            hooks.pop(event, None)
    if hooks:
        data["hooks"] = hooks
    else:
        data.pop("hooks", None)
    if json.dumps(data, sort_keys=True) != before:
        write(path, json.dumps(data, indent=2) + NL)

def edit_codex_notify(path):
    # `notify` is a top-level key: it must come before the first [table]. Someone else's
    # notify is left alone, since Codex takes only one.
    try:
        with open(path) as f:
            old = f.read()
    except FileNotFoundError:
        old = ""
    lines = old.splitlines()
    top = next((i for i, l in enumerate(lines) if l.strip().startswith("[")), len(lines))
    at = [i for i in range(top) if lines[i].split("=")[0].strip() == "notify"]
    # Matched as written: json.dumps escapes the path (backslashes, on a Windows test run).
    if at and json.dumps(NOTIFY) not in lines[at[0]]:
        return
    ours = "notify = " + json.dumps([NOTIFY, "codex"])
    if at and notify_on:
        lines[at[0]] = ours
    elif at:
        del lines[at[0]]
    elif notify_on:
        lines.insert(0, ours)
    new = NL.join(lines) + NL if lines else ""
    if new != old and (old or notify_on):
        write(path, new)

put_notify()
CLAUDE_HOOKS = [notify_hook("Stop", "done"), notify_hook("Notification", "waiting"),
                rtk_hook("PreToolUse", "Bash", "claude")]
CODEX_HOOKS = [rtk_hook("PreToolUse", "Bash", "codex")]
edit_hooks(home + "/.claude/settings.json", CLAUDE_HOOKS)
edit_hooks(home + "/.codex/hooks.json", CODEX_HOOKS)
edit_codex_notify(home + "/.codex/config.toml")
for d in account_dirs:
    edit_hooks(d + "/claude/settings.json", CLAUDE_HOOKS)
    edit_hooks(d + "/codex/hooks.json", CODEX_HOOKS)
    edit_codex_notify(d + "/codex/config.toml")
# rtk tells Gemini to ask the user about every command, rewritten or not, whatever they allowed.
# Without that, Gemini goes by its own rules, as for any command.
edit_hooks(home + "/.gemini/settings.json", [rtk_hook(
    "BeforeTool", "run_shell_command", "gemini", " | sed -E 's/\"decision\":\"ask_user\",?//'")])

# Copilot reads every file in its hooks folder: ours is a file of its own.
def edit_copilot():
    path = home + "/.copilot/hooks/promptscope-rtk.json"
    theirs = home + "/.copilot/hooks/rtk-rewrite.json"
    if rtk_on and not os.path.exists(theirs):
        hook = {"type": "command", "command": RTK + " hook copilot", "cwd": ".", "timeout": 5}
        text = json.dumps({"version": 1, "hooks": {"PreToolUse": [hook]}}, indent=2) + NL
        try:
            with open(path) as f:
                old = f.read()
        except FileNotFoundError:
            old = ""
        if old != text:
            write(path, text)
    elif os.path.exists(path):
        os.remove(path)
        changed.append(path.replace(home, "~"))

edit_copilot()
print(", ".join(changed))
"#;

/// PromptScope's own MCP servers the agents get. An agent reads its servers when it starts, so
/// only one that is added needs a new session; what the servers allow is read on every call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OwnServers {
    pub promptscope: bool,
    pub chrome: bool,
}

impl OwnServers {
    /// Whether agents that started with `before` must start again to have all of these.
    pub fn need_new_session(self, before: OwnServers) -> bool {
        (self.promptscope && !before.promptscope) || (self.chrome && !before.chrome)
    }
}

pub fn own_servers(projects: &[ProjectSettings]) -> OwnServers {
    OwnServers {
        promptscope: projects.iter().any(|(_, pc)| pc.offers_tools()),
        chrome: projects.iter().any(|(_, pc)| crate::browser::offered(pc)),
    }
}

/// The script with what to give the agents in front of it.
fn agents_script(
    projects: &[ProjectSettings],
    plugins: &crate::plugins::ForAgents,
    accounts: &[crate::accounts::Account],
    notify: bool,
    shorten: bool,
) -> String {
    let mut servers = serde_json::Map::new();
    let own = own_servers(projects);
    if own.promptscope {
        servers.insert("promptscope".into(), crate::mcp::URL.into());
    }
    if own.chrome {
        servers.insert(
            crate::browser::NAME.into(),
            crate::plugins::url(crate::browser::NAME, crate::browser::NAME).into(),
        );
    }
    for (_, name, url) in &plugins.servers {
        servers.insert(name.clone(), url.clone().into());
    }
    let skills: Vec<serde_json::Value> = plugins
        .skills
        .iter()
        .map(|(plugin, skill)| {
            let files: serde_json::Map<String, serde_json::Value> = skill
                .files
                .iter()
                .map(|(rel, bytes)| (rel.clone(), crate::mitm::base64_encode(bytes).into()))
                .collect();
            serde_json::json!({
                "dir": crate::plugins::skill_dir_name(plugin, &skill.name),
                "plugin": plugin,
                "skill": skill.name,
                "files": files,
            })
        })
        .collect();
    let accounts: Vec<&str> = accounts
        .iter()
        .map(|a| a.slug.as_str())
        .filter(|s| crate::accounts::valid_slug(s))
        .collect();
    let payload = serde_json::json!({
        "servers": servers,
        "note": agent_note(projects, plugins),
        "skills": skills,
        "accounts": accounts,
        "notify": notify,
        "rtk": shorten,
    });
    format!(
        "PAYLOAD = \"{}\"\n{REGISTER_MCP}",
        crate::mitm::base64_encode(payload.to_string().as_bytes())
    )
}

/// Give the agents in the sandbox what they may use now: the promptscope MCP tools when a
/// project has something to offer (containers, programs or ports on this computer), and the
/// MCP servers and skills of the plugins that are on; take away what is gone. Tells the
/// agents in their instructions files. Returns the files changed.
pub fn configure_agents(
    projects: &[ProjectSettings],
    plugins: &[crate::plugins::PluginEntry],
    accounts: &[crate::accounts::Account],
) -> Result<String> {
    let given = crate::plugins::for_agents(&crate::settings::plugins_dir(), plugins);
    let settings = crate::settings::Settings::load();
    let (notify, shorten) = (settings.notify_agents, settings.shorten_output);
    let out = exec_agent(
        "python3 -",
        agents_script(projects, &given, accounts, notify, shorten).as_bytes(),
    )?;
    install_docker_hint(projects)?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

/// What agents in the sandbox read at the start of each session (CLAUDE.md, AGENTS.md…):
/// where things run, how to go easy on the computer and which tools reach it.
pub fn agent_note(projects: &[ProjectSettings], plugins: &crate::plugins::ForAgents) -> String {
    let tools = projects.iter().any(|(_, pc)| pc.offers_tools());
    let several = projects.len() > 1;
    let mut n = String::from(
        "## PromptScope sandbox\n\nYou run in the PromptScope sandbox, a Linux container.",
    );
    if several {
        n.push_str(
            " Several of the user's projects are open in it, each a folder on their own computer:\n\n",
        );
        for (p, _) in projects {
            n.push_str(&format!("- `{}`: {}\n", p.slug, p.path));
        }
        n.push_str(
            "\nYour project is the one your current folder is in. Work only there: other agents \
             may be working in the others. Change another project only when the user asks.",
        );
        if tools {
            n.push_str(
                " Give the `promptscope` tools your project's name above as `project`; what the \
                 user allows differs per project.",
            );
        }
    } else {
        let path = projects.first().map_or(WORKSPACE, |(p, _)| p.path.as_str());
        n.push_str(&format!(
            " The project in {path} is the user's folder on their own computer, shared with this \
             sandbox."
        ));
    }
    if tools {
        n.push_str(
            " The `promptscope` MCP server links you to that computer; if you don't have its \
             tools, ask the user to start a new session.",
        );
    }
    n.push_str(
        "\n\n- **Heavy work** (test suites, builds, browser tests) can overload the user's \
         computer, which this sandbox and its containers share. Run one heavy thing at a time, \
         wherever it runs. Test runners start a worker for each CPU core: give a small fixed \
         number, such as `jest --maxWorkers=2`. While you work run only the tests that matter, \
         and the full suite once at the end.",
    );
    if tools {
        n.push_str(
            " Before heavy work call `host_programs`: it says how much CPU and memory there is \
             now, and what already runs.",
        );
    }
    n.push('\n');
    for (p, pc) in projects {
        let part = project_note(pc, &p.path);
        if several && !part.is_empty() {
            n.push_str(&format!(
                "\n### Only for project `{}` ({})\n",
                p.slug, p.path
            ));
        }
        n.push_str(&part);
    }
    n.push_str(&plugins_note(plugins));
    n
}

/// What one project offers its agents, for `agent_note`.
fn project_note(pc: &crate::compose::ProjectContainers, path: &str) -> String {
    let mut n = String::new();
    if !pc.host_programs.is_empty() {
        let names = crate::host::names(&pc.host_programs);
        n.push_str(&format!(
            "\n- **Programs on the user's computer: {names}.** Run them there with the \
             `run_on_host` tool, not in this sandbox: the user's computer has the project's real \
             installs, links, browsers and test tools, and is faster. There is no shell: give the \
             program and its arguments separately. For a dev server or watcher pass \
             `background: true`, then read its output with `host_output` (it can wait for a line \
             such as `Local:`) and stop it with `host_stop`.\n"
        ));
        let ask: Vec<&str> = pc
            .host_programs
            .iter()
            .filter(|p| p.ask)
            .map(|p| p.name.as_str())
            .collect();
        if !ask.is_empty() {
            n.push_str(&format!(
                "- {} ask the user before each new command: if a call says it is waiting, tell \
                 the user to answer in PromptScope, then call `job_status`.\n",
                ask.join(", ")
            ));
        }
    }
    let open_ports = pc.open_ports();
    if !pc.host_programs.is_empty() || !open_ports.is_empty() {
        let mut line = String::from(
            "- **Servers on the user's computer:** open them from here at \
             `http://host.docker.internal:<port>`. The ports a server you started with \
             `run_on_host` (background) listens on are open while it runs; `host_output` shows \
             them.",
        );
        if !open_ports.is_empty() {
            let ports = crate::local::ports_text(&open_ports);
            line.push_str(&format!(" The user also opened: {ports}."));
        }
        line.push_str(" `localhost` here is this sandbox, not the user's computer.\n");
        n.push_str(&line);
    }
    let named = pc.named_sites();
    if !named.is_empty() {
        n.push_str(&format!(
            "- **Sites on the user's computer: {}.** Open them by their name as usual \
             (`http://` or `https://`): the user's own web server answers for them. https \
             works without `-k`. Only the ports named here are open; 80 and 443 when none are. The user may \
             change this list while you work, which applies at once: `host_programs` shows it as \
             it is now. If they say they added a site or port, just open it.\n",
            crate::local::sites_text(&named)
        ));
    }
    if crate::browser::offered(pc) {
        let sites = crate::local::sites_text(&pc.host_sites);
        let localhost = if named.len() < pc.host_sites.len() {
            " In that Chrome `localhost` is the user's computer: open `http://localhost:<port>` \
             there, and the same server from this sandbox at \
             `http://host.docker.internal:<port>`."
        } else {
            ""
        };
        n.push_str(&format!(
            "- **A Chrome on the user's computer** (the `{}` MCP tools) opens only these \
             sites: {sites}.{localhost} When the user points at a part of the site, open the page there \
             (`navigate_page`, `take_screenshot`, `take_snapshot`), find that part, then change \
             the files in {path} and look again. Other sites, local files and Chrome's own \
             pages are refused, until the user adds the site (no new session needed).\n\
             - **The user's comments on the page:** the user points at parts of the site by \
             leaving comments in that Chrome's DevTools, on an element or a network request. \
             Whenever you open a page of the site, also call `open_devtools`, so they can. \
             PromptScope passes new comments to you as a message starting with `[PromptScope]`; \
             then call `get_devtools_comments` with the pageId it names and \
             `includeTransmitted: true`. When they mention comments, or ask you to look at \
             \"this part\", call `get_devtools_comments` the same way (it waits up to \
             30 seconds; call it again while they write). Each comment comes with the element's \
             uid (use it with `take_snapshot`, `evaluate_script` or `reveal_in_devtools`) or a \
             network request's reqid (`get_network_request`). Fix each one in {path}, check \
             it in the page, then `resolve_devtools_comment` with a one-line reply saying what \
             you changed. When they ask you to watch for comments, keep calling \
             `get_devtools_comments` and handle each as it comes until they say stop.\n",
            crate::browser::NAME
        ));
    }
    if pc.enabled {
        n.push_str(
            "- **Project containers:** this project's Docker Compose stack runs on the user's \
             computer. Manage it with the `promptscope` tools (`containers_status` first), not \
             with `docker`, which is not available here.\n",
        );
    }
    n
}

/// The plugins part of the note: their MCP servers and where their skills are.
fn plugins_note(plugins: &crate::plugins::ForAgents) -> String {
    if plugins.plugins.is_empty() {
        return String::new();
    }
    let mut n = String::from(
        "\n### Plugins\n\n\
         The user installed these PromptScope plugins. Their MCP servers run on the user's \
         computer, which holds their sign-ins: use their tools for these systems (there are no \
         tokens in this sandbox). If a plugin's tools are missing, ask the user to start a new \
         session.\n\n",
    );
    for (plugin, description) in &plugins.plugins {
        let servers: Vec<String> = plugins
            .servers
            .iter()
            .filter(|(p, _, _)| p == plugin)
            .map(|(_, name, _)| format!("`{name}`"))
            .collect();
        n.push_str(&format!("- **{plugin}**"));
        if !description.is_empty() {
            n.push_str(&format!(": {description}"));
        }
        if !servers.is_empty() {
            n.push_str(&format!(" MCP server: {}.", servers.join(", ")));
        }
        n.push('\n');
    }
    if !plugins.skills.is_empty() {
        n.push_str(
            "\nPlugin skills: when a skill's description fits the task, read its SKILL.md and \
             follow it (agents that load skills by themselves already have them):\n\n",
        );
        for (plugin, skill) in &plugins.skills {
            n.push_str(&format!(
                "- `{}`: {} File: /home/agent/.promptscope/skills/{plugin}/{}/SKILL.md\n",
                skill.name, skill.description, skill.name
            ));
        }
    }
    n
}

/// What `docker` prints inside the sandbox, which has no Docker on purpose. Agents try
/// `docker` first; this tells them what to use instead.
pub fn docker_hint(projects: &[ProjectSettings]) -> String {
    let mut body = if projects.iter().any(|(_, pc)| pc.enabled) {
        "This project's containers run on the user's computer, outside the sandbox.\n\
         Use the \"promptscope\" MCP tools instead of docker / docker compose:\n\
         \x20 containers_status, container_logs, compose_config, restart, start, stop,\n\
         \x20 up, build, down, exec\n\
         Services are reachable from here by their service name (e.g. http://web, db:5432).\n"
            .to_string()
    } else {
        "To let you manage this project's Docker Compose containers, the user can turn on\n\
         \"Project containers\" in PromptScope (Sandbox card), then start a new agent session.\n\
         You then get MCP tools to see, start, rebuild and read the logs of the containers.\n"
            .to_string()
    };
    let mut programs: Vec<&str> = projects
        .iter()
        .flat_map(|(_, pc)| &pc.host_programs)
        .map(|p| p.name.as_str())
        .collect();
    programs.sort_unstable();
    programs.dedup();
    if !programs.is_empty() {
        body.push_str(&format!(
            "Programs the user allows on their computer ({}) run there with the run_on_host tool.\n",
            programs.join(", ")
        ));
    }
    if projects.iter().any(|(_, pc)| pc.offers_tools()) {
        body.push_str(
            "If you don't have these tools, ask the user to start a new agent session.\n",
        );
    }
    format!(
        "#!/bin/sh\n# Written by PromptScope.\ncat >&2 <<'EOF'\ndocker is not available inside the PromptScope sandbox, by design.\n{body}EOF\nexit 127\n"
    )
}

/// Put `docker` and `docker-compose` in the sandbox, printing `docker_hint`.
fn install_docker_hint(projects: &[ProjectSettings]) -> Result<()> {
    let mut child = docker()
        .args([
            "exec",
            "-i",
            "-u",
            "root",
            CONTAINER,
            "sh",
            "-c",
            "cat > /usr/local/bin/docker && chmod 755 /usr/local/bin/docker && ln -sf docker /usr/local/bin/docker-compose",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("running docker (is the sandbox running?)")?;
    child
        .stdin
        .take()
        .context("docker exec stdin")?
        .write_all(docker_hint(projects).as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "writing the docker hint: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Service names that containers of more than one project use. In the sandbox, which is on
/// all their networks, such a name may lead to either.
fn shared_services(stacks: &[(String, Vec<String>)]) -> Vec<String> {
    let mut by_name: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
    for (project, services) in stacks {
        for s in services {
            by_name.entry(s).or_default().push(project);
        }
    }
    by_name
        .into_iter()
        .filter(|(_, p)| p.len() > 1)
        .map(|(s, p)| format!("`{s}` ({})", p.join(" and ")))
        .collect()
}

/// After the sandbox starts: offer the project-containers tools to its agents (or take them
/// away when that is off), let the agents update themselves, and join the stack's networks
/// if it already runs. Returns notes for the log; nothing here stops the sandbox from starting.
pub fn prepare_containers(
    projects: &[ProjectSettings],
    plugins: &[crate::plugins::PluginEntry],
    accounts: &[crate::accounts::Account],
) -> Vec<String> {
    let mut notes = vec![];
    match configure_agents(projects, plugins, accounts) {
        Ok(files) if !files.is_empty() => notes.push(format!("PromptScope tools: updated {files}")),
        Ok(_) => {}
        Err(e) => notes.push(format!(
            "PromptScope tools: could not update the agents' settings: {e:#}"
        )),
    }
    if let Err(e) = allow_self_update() {
        notes.push(format!("Agents cannot update themselves: {e:#}"));
    }
    let mut stacks = vec![];
    for (project, pc) in projects {
        if !(pc.enabled && pc.join_network) {
            continue;
        }
        let joined = crate::compose::Project::new(&project.dir, pc)
            .and_then(|p| p.config())
            .and_then(|cfg| {
                stacks.push((project.slug.clone(), cfg.services()));
                crate::compose::join_networks(&cfg)
            });
        match joined {
            Ok(nets) if !nets.is_empty() => notes.push(format!(
                "Project containers: the sandbox joined {}",
                nets.join(", ")
            )),
            Ok(_) => {}
            Err(e) => notes.push(format!("Project containers: {e:#}")),
        }
    }
    let shared = shared_services(&stacks);
    if !shared.is_empty() {
        notes.push(format!(
            "Project containers: these service names are in more than one project: {}. In the sandbox such a name may lead to either; the container's full name (see `containers_status`) leads to one.",
            shared.join(", ")
        ));
    }
    notes
}

/// The CLI agents the image installs with npm (base.Dockerfile and agents.Dockerfile).
const NPM_AGENTS: &[&str] = &[
    "@anthropic-ai/claude-code",
    "@github/copilot",
    "@openai/codex",
    "@google/gemini-cli",
    "opencode-ai",
];

/// Starts the line `update_script` prints when some agents could not be updated.
const UPDATE_FAILED: &str = "Could not update:";

/// Installs the newest version of every CLI agent in the agent user's own `~/.local`. The
/// image's copies belong to root and come back with every start; the home volume is kept,
/// and `~/.local/bin` comes first in the PATH. It works from the home folder, so an .npmrc
/// in the project has no say in where the agents come from.
fn update_script() -> String {
    format!(
        r#"cd ~ && mkdir -p ~/.local/bin || exit 1
echo "This downloads a few hundred MB and can take several minutes."
failed=
for p in {}; do
  echo "Updating $p…"
  npm install -g --prefix ~/.local --no-fund --no-audit "$p@latest" || failed="$failed $p"
done
if command -v vibe >/dev/null; then
  echo "Updating mistral-vibe…"
  # pipx cannot repair an install that was cut short.
  v=~/.local/pipx/venvs/mistral-vibe; [ -x $v/bin/vibe ] || rm -rf $v
  pipx install --force mistral-vibe || failed="$failed mistral-vibe"
else
  echo "Mistral Vibe is not installed in this sandbox: skipping it."
fi
npm ls -g --depth=0 --prefix ~/.local || true
[ -z "$failed" ] || {{ echo "{UPDATE_FAILED}$failed"; exit 1; }}"#,
        NPM_AGENTS.join(" ")
    )
}

/// Update the CLI agents in the running sandbox, calling `on_line` for each line of output.
/// It runs as the agent user, so the downloads go through PromptScope like everything else.
pub fn update_agents(mut on_line: impl FnMut(String)) -> Result<()> {
    if !run(&["inspect", "-f", "{{.State.Running}}", CONTAINER]).is_ok_and(|s| s == "true") {
        bail!("the sandbox is not running: start it first");
    }
    let mut cmd = docker();
    // A login shell, for the proxy settings.
    cmd.args(["exec", "-u", "agent", "-e", "HOME=/home/agent", CONTAINER]);
    cmd.args(["bash", "-lc", &update_script()]);
    let mut failed = None;
    stream(cmd, None, &mut |line: String| {
        if line.starts_with(UPDATE_FAILED) {
            failed = Some(line.clone());
        }
        on_line(line);
    })
    .map_err(|e| match failed {
        Some(f) => anyhow::anyhow!("{f}. The log says why."),
        None => e,
    })
}

/// Let the agents' own updaters work: `npm install -g` as the agent user goes to `~/.local`
/// (see `update_script`), unless the user chose another place.
fn allow_self_update() -> Result<()> {
    exec_agent(
        "cd ~ && mkdir -p .local/bin && { grep -qsE '^ *prefix *=' .npmrc || npm config set prefix ~/.local; }",
        &[],
    )
    .map(|_| ())
}

/// Where pictures sent to the sandbox are saved, so an agent can also be given the path.
pub const CLIPBOARD_DIR: &str = "/home/agent/Pictures/Clipboard";

// xclip reads its input, then stays in the background to serve the clipboard; its standard
// streams are closed so `docker exec` returns at once.
const PUSH_TEXT: &str = r#"set -e
f=$(mktemp); cat >"$f"
xclip -selection clipboard -i "$f" </dev/null >/dev/null 2>&1
rm -f "$f""#;
const PUSH_IMAGE: &str = r#"set -e
d=/home/agent/Pictures/Clipboard; mkdir -p "$d"
f="$d/clipboard-$(date +%Y%m%d-%H%M%S)-$$.png"; cat >"$f"
xclip -selection clipboard -t image/png -i "$f" </dev/null >/dev/null 2>&1
echo "$f""#;
const PULL: &str = r#"t=$(xclip -selection clipboard -o -t TARGETS 2>/dev/null) || exit 0
if printf '%s\n' "$t" | grep -qx image/png; then
  printf 'I'; exec xclip -selection clipboard -o -t image/png
elif printf '%s\n' "$t" | grep -qx UTF8_STRING; then
  printf 'T'; exec xclip -selection clipboard -o -t UTF8_STRING
elif printf '%s\n' "$t" | grep -qx STRING; then
  printf 'T'; exec xclip -selection clipboard -o
fi"#;

/// Put text or a picture on the sandbox desktop's clipboard, so Ctrl+V pastes it there
/// (Claude Code pastes pictures with Ctrl+V too). For a picture, returns the file it was
/// also saved to inside the sandbox.
pub fn push_clip(clip: &crate::clipboard::Clip) -> Result<Option<String>> {
    use crate::clipboard::Clip;
    match clip {
        Clip::Text(t) => exec_agent(PUSH_TEXT, linux_lines(t).as_bytes()).map(|_| None),
        Clip::Image(png) => {
            let out = exec_agent(PUSH_IMAGE, png)?;
            Ok(Some(String::from_utf8_lossy(&out).trim().to_string()))
        }
    }
}

/// Windows line endings become Linux ones: a `\r` pasted into a shell or an agent ends up
/// in the command or the prompt.
fn linux_lines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// What the sandbox desktop's clipboard holds: a picture, text, or `None`.
pub fn pull_clip() -> Result<Option<crate::clipboard::Clip>> {
    use crate::clipboard::Clip;
    let out = exec_agent(PULL, &[])?;
    Ok(match out.split_first() {
        Some((b'I', png)) if !png.is_empty() => Some(Clip::Image(png.to_vec())),
        Some((b'T', text)) if !text.is_empty() => {
            Some(Clip::Text(String::from_utf8_lossy(text).into_owned()))
        }
        _ => None,
    })
}

/// What to tell the user after `push_clip`.
pub fn sent_message(clip: &crate::clipboard::Clip, saved: Option<&str>) -> String {
    match saved {
        Some(path) => format!(
            "Sent a {} to the sandbox: press Ctrl+V there (also saved as {path}).",
            clip.describe()
        ),
        None => format!(
            "Sent {} to the sandbox: press Ctrl+V there.",
            clip.describe()
        ),
    }
}

/// Send each new copy on this computer to the sandbox until `stop` is set. What is on the
/// clipboard when this starts is not sent. `last` holds the fingerprint of the last clip
/// moved either way, so a clip fetched from the sandbox is not sent back to it.
pub fn sync_clipboard(
    stop: &std::sync::atomic::AtomicBool,
    last: &std::sync::Mutex<u64>,
    mut report: impl FnMut(Result<String>),
) {
    use std::sync::atomic::Ordering;
    let mut marker = crate::clipboard::change_marker();
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(700));
        let m = crate::clipboard::change_marker();
        if m == marker {
            continue;
        }
        marker = m;
        let Ok(Some(clip)) = crate::clipboard::read_host() else {
            continue;
        };
        {
            let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
            if *last == clip.hash() {
                continue;
            }
            *last = clip.hash();
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        report(push_clip(&clip).map(|saved| sent_message(&clip, saved.as_deref())));
    }
}

pub fn stop() -> Result<()> {
    // Dev servers and watchers agents started on this computer go with the sandbox.
    crate::host::stop_all();
    run(&["rm", "-f", CONTAINER]).map(|_| ())
}

/// Remove the container and the home volume (sign-ins, VS Code state).
pub fn reset() -> Result<()> {
    stop()?;
    match run(&["volume", "rm", HOME_VOLUME]) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().contains("no such volume") => Ok(()),
        Err(e) => Err(e),
    }
}

/// What the sandbox left in Docker, for `promptscope cleanup`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerLeftovers {
    NotInstalled,
    /// Docker is installed but its engine is not running, so nothing can be checked.
    NotRunning,
    Found {
        container: bool,
        volume: bool,
        /// Sandbox images first, then the base images they are built on.
        images: Vec<String>,
    },
}

impl DockerLeftovers {
    pub fn is_empty(&self) -> bool {
        match self {
            DockerLeftovers::Found {
                container,
                volume,
                images,
            } => !container && !volume && images.is_empty(),
            _ => true,
        }
    }
}

/// The commands that remove the sandbox by hand, for when Docker is not running.
pub const MANUAL_CLEANUP: &str = "docker rm -f promptscope-sandbox\n\
docker volume rm promptscope-home\n\
docker image rm $(docker images -q promptscope-sandbox) $(docker images -q ghcr.io/miladganjali/promptscope-sandbox-base)";

pub fn docker_leftovers() -> DockerLeftovers {
    match docker()
        .args(["info", "--format", "{{.ServerVersion}}"])
        .stdin(Stdio::null())
        .output()
    {
        Err(_) => return DockerLeftovers::NotInstalled,
        Ok(o) if !o.status.success() => return DockerLeftovers::NotRunning,
        Ok(_) => {}
    }
    let lines = |args: &[&str]| -> Vec<String> {
        run(args)
            .map(|s| s.lines().map(|l| l.trim().to_string()).collect())
            .unwrap_or_default()
    };
    let container = lines(&["ps", "-a", "--format", "{{.Names}}"])
        .iter()
        .any(|n| n == CONTAINER);
    let volume = lines(&["volume", "ls", "--format", "{{.Name}}"])
        .iter()
        .any(|n| n == HOME_VOLUME);
    let mut ours = vec![];
    let mut bases = vec![];
    for l in lines(&["images", "--format", "{{.Repository}}\t{{.Tag}}\t{{.ID}}"]) {
        let mut f = l.split('\t');
        let (Some(repo), Some(tag), Some(id)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        let name = if tag == "<none>" {
            id.to_string()
        } else {
            format!("{repo}:{tag}")
        };
        if repo == IMAGE {
            ours.push(name);
        } else if repo == BASE_REPO {
            bases.push(name);
        }
    }
    ours.extend(bases);
    DockerLeftovers::Found {
        container,
        volume,
        images: ours,
    }
}

/// Remove what `docker_leftovers` found. Returns what could not be removed.
pub fn remove_docker_leftovers(l: &DockerLeftovers) -> Vec<String> {
    let DockerLeftovers::Found {
        container,
        volume,
        images,
    } = l
    else {
        return vec![];
    };
    let mut problems = vec![];
    let mut try_run = |args: &[&str]| {
        if let Err(e) = run(args) {
            problems.push(e.to_string());
        }
    };
    if *container {
        try_run(&["rm", "-f", CONTAINER]);
    }
    if *volume {
        try_run(&["volume", "rm", HOME_VOLUME]);
    }
    for image in images {
        try_run(&["image", "rm", image]);
    }
    problems
}

/// The desktop's address, without its password: to show, not to open.
pub fn desktop_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/vnc.html?autoconnect=1&resize=remote&reconnect=1")
}

/// The desktop's address with this start's VNC password, to open in the browser. The
/// password is in the part after `#`, which the browser never sends to the server.
/// Waits a little for a desktop that is still starting.
pub fn desktop_link(port: u16) -> Result<String> {
    let mut last = String::new();
    for _ in 0..20 {
        match run(&[
            "exec",
            "-u",
            "root",
            CONTAINER,
            "cat",
            "/run/promptscope-vnc-password",
        ]) {
            Ok(p) if !p.is_empty() => {
                return Ok(format!("{}#password={p}", desktop_url(port)));
            }
            Ok(_) => {}
            Err(e) => last = e.to_string(),
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    bail!(
        "the sandbox desktop has no password yet ({last}). If the sandbox image is older than this version of PromptScope, set it up again."
    )
}

/// A shell in the sandbox for a terminal window on the host, in the project's folder and
/// tagged with it: in tmux so Ctrl+V pastes text from the sandbox's clipboard (see
/// `promptscope-shell` in base.Dockerfile). It works pasted into any shell: the folder has
/// two slashes because Git Bash turns `/workspace` into a Windows path, and Linux reads
/// `//workspace` as `/workspace`.
pub fn shell_command(project: &SandboxProject, account: Option<&str>) -> String {
    // A slug is a-z, 0-9 and -, so it needs no quoting.
    let account = account
        .filter(|a| crate::accounts::valid_slug(a))
        .map(|a| format!("-e PROMPTSCOPE_ACCOUNT={a} "))
        .unwrap_or_default();
    format!(
        "docker exec -it -u agent -e DISPLAY=:1 {account}-e PROMPTSCOPE_PROJECT={} -w /{} {CONTAINER} promptscope-shell",
        project.slug, project.path
    )
}

/// Where the CA files are kept.
pub fn ca_dir() -> PathBuf {
    crate::settings::data_dir()
}

/// The company proxy to use for these settings, chosen as for any public provider.
pub fn company_proxy(
    settings: &crate::settings::Settings,
    env: &crate::net::EnvMap,
) -> Option<String> {
    crate::net::resolve_company_proxy(
        &settings.company_proxy,
        &crate::agents::Upstream::https("api.anthropic.com"),
        env,
    )
}

/// The intercept proxy's config for these settings, the projects in the sandbox and this
/// run's token.
pub fn intercept_config(
    settings: &crate::settings::Settings,
    projects: &[SandboxProject],
    env: &crate::net::EnvMap,
    token: &str,
) -> crate::mitm::InterceptConfig {
    crate::mitm::InterceptConfig {
        log_dir: settings.log_dir(),
        ca_dir: ca_dir(),
        company_proxy: company_proxy(settings, env),
        port: settings.sandbox_proxy_port,
        token: token.to_string(),
        passthrough: settings.passthrough_hosts.clone(),
        allow_own_addresses: false,
        mic: Some(crate::mic::Mic::new(settings.sandbox_mic)),
        also_listen: engine_gateway().into_iter().collect(),
        projects: projects.to_vec(),
        plugins: Some(crate::plugins::Setup {
            root: crate::settings::plugins_dir(),
            load: std::sync::Arc::new(|| crate::settings::Settings::load().plugins),
            secret: crate::plugins::os_secrets(),
        }),
        containers: (!projects.is_empty()).then(|| crate::mcp::Setup {
            projects: projects.to_vec(),
            // Read again on every call, so a change in PromptScope applies at once.
            load: std::sync::Arc::new(|dir| crate::settings::Settings::load().containers_of(dir)),
        }),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn localhost_is_the_users_computer_only_in_their_chrome() {
        let localhost = crate::local::parse_site("http://localhost:5173/").unwrap();
        assert_eq!(localhost, ("localhost".to_string(), Some(5173)));
        let pc = crate::compose::ProjectContainers {
            browser: true,
            host_ports: vec![8081],
            host_sites: vec![
                "shop.test".into(),
                crate::local::Site {
                    name: localhost.0,
                    ports: vec![5173, 8081],
                },
            ],
            ..Default::default()
        };
        // The sandbox reaches the same ports under this computer's name there.
        assert_eq!(pc.open_ports(), [5173, 8081]);
        assert_eq!(pc.named_sites(), ["shop.test".into()]);
        let n = agent_note(&at(&pc), &Default::default());
        assert!(n.contains("opened: 5173, 8081"), "{n}");
        assert!(
            n.contains("Sites on the user's computer: shop.test."),
            "{n}"
        );
        assert!(
            n.contains("only these sites: shop.test, localhost (ports 5173, 8081). In that Chrome"),
            "{n}"
        );
    }

    #[test]
    fn only_a_new_server_needs_a_new_session() {
        let with = |browser: bool, sites: &[&str]| {
            own_servers(&at(&crate::compose::ProjectContainers {
                browser,
                host_sites: sites.iter().map(|s| (*s).into()).collect(),
                ..Default::default()
            }))
        };
        let (none, sites, chrome) = (
            with(false, &[]),
            with(false, &["a.test"]),
            with(true, &["a.test"]),
        );
        assert!(sites.need_new_session(none));
        assert!(chrome.need_new_session(sites));
        // Another site, or one less, is read on the next call.
        assert!(!with(true, &["a.test", "b.test"]).need_new_session(chrome));
        assert!(!sites.need_new_session(chrome));
    }

    #[test]
    fn the_agent_note_says_what_reaches_the_users_computer() {
        let mut pc = crate::compose::ProjectContainers::default();
        pc.host_programs.push(crate::compose::HostProgram {
            name: "yarn".into(),
            ask: true,
            ..Default::default()
        });
        pc.host_ports = vec![8081];
        let n = agent_note(&at(&pc), &Default::default());
        assert!(n.contains("Programs on the user's computer: yarn"), "{n}");
        assert!(n.contains("yarn ask the user"), "{n}");
        assert!(n.contains("call `host_programs`"), "{n}");
        assert!(
            n.contains("http://host.docker.internal:<port>") && n.contains("opened: 8081"),
            "{n}"
        );
        assert!(!n.contains("Project containers"), "containers are off: {n}");
        let hint = docker_hint(&at(&pc));
        assert!(
            hint.contains("turn on") && hint.contains("run_on_host"),
            "{hint}"
        );
        pc.enabled = true;
        assert!(agent_note(&at(&pc), &Default::default()).contains("Project containers"));
        assert!(docker_hint(&at(&pc)).contains("containers_status"));
    }

    /// One project with these settings.
    fn at(pc: &crate::compose::ProjectContainers) -> Vec<ProjectSettings> {
        vec![(
            SandboxProject::only(PathBuf::from("/code/shop")),
            pc.clone(),
        )]
    }

    fn client() -> SandboxProject {
        SandboxProject {
            dir: PathBuf::from("/code/client"),
            slug: "client".into(),
            path: "/workspaces/client".into(),
        }
    }

    #[test]
    fn the_note_for_several_projects_says_what_each_offers() {
        let pc = crate::compose::ProjectContainers {
            host_sites: vec!["client.test".into()],
            browser: true,
            ..Default::default()
        };
        let mut projects = at(&Default::default());
        let alone = agent_note(&projects, &Default::default());
        assert!(alone.contains("--maxWorkers=2"), "{alone}");
        assert!(!alone.contains("host_programs"), "no tools: {alone}");
        projects.push((client(), pc));
        let n = agent_note(&projects, &Default::default());
        for part in [
            "- `shop`: /workspace\n",
            "- `client`: /workspaces/client\n",
            "Work only there",
            "as `project`",
            "### Only for project `client` (/workspaces/client)",
            "the files in /workspaces/client and look again",
        ] {
            assert!(n.contains(part), "{part} is missing: {n}");
        }
        assert!(!n.contains("Only for project `shop`"), "{n}");
    }

    #[test]
    fn the_sandbox_leaves_some_of_docker_for_others() {
        assert_eq!(parse_capacity("8 8000\n"), Some((8, 8000)));
        assert_eq!(parse_capacity("0 0"), None);
        assert_eq!(parse_capacity(""), None);
        assert_eq!(
            container_limits((8, 8000)),
            ["--memory=6000", "--cpus=7", "--pids-limit=4096"]
        );
        assert_eq!(container_limits((1, 8000))[1], "--cpus=1");
    }

    #[test]
    fn a_message_about_a_project_goes_to_an_agent_in_its_folder() {
        let panes = super::parse_panes(
            "default %0 claude 100 /workspaces/client/my web\ndefault %1 claude 300 /workspace\n",
        );
        assert_eq!(panes[0].folder, "/workspaces/client/my web");
        let shop_hint = crate::notify::AgentPane {
            pane: "%1".into(),
            account: None,
            idle: true,
        };
        let hints = [shop_hint];
        let p = super::choose_agent_pane(&panes, &hints, &[client()]).unwrap();
        assert_eq!(p.pane, "%0", "not the agent that spoke last elsewhere");
        let other = SandboxProject {
            path: "/workspaces/other".into(),
            ..client()
        };
        assert!(super::choose_agent_pane(&panes, &hints, &[other]).is_none());
    }

    #[test]
    fn service_names_two_projects_share_are_named() {
        let stack =
            |p: &str, s: &[&str]| (p.to_string(), s.iter().map(|s| s.to_string()).collect());
        assert_eq!(
            shared_services(&[
                stack("shop", &["db", "web"]),
                stack("client", &["api", "db"])
            ]),
            ["`db` (shop and client)"]
        );
    }

    #[test]
    fn the_agents_terminal_is_found_among_the_panes() {
        let panes = super::parse_panes(
            "default %0 claude 100\ndefault %1 bash 300\nacct-company %0 codex 200\nweird %9 claude 999\nacct-../x %2 claude 999\n",
        );
        assert_eq!(panes.len(), 3, "{panes:?}");
        let chosen = super::choose_agent_pane(&panes, &[], &[]).unwrap();
        assert_eq!(
            (chosen.pane.as_str(), chosen.account.as_deref()),
            ("%0", Some("company")),
            "most recently used agent"
        );
        let hint = crate::notify::AgentPane {
            pane: "%0".into(),
            account: None,
            idle: false,
        };
        let chosen = super::choose_agent_pane(&panes, std::slice::from_ref(&hint), &[]).unwrap();
        assert_eq!(chosen, hint, "the hook's pane wins while it runs an agent");
        assert!(
            super::choose_agent_pane(&super::parse_panes("default %1 bash 1\n"), &[], &[])
                .is_none()
        );
    }

    #[test]
    fn a_screen_that_asks_the_user_is_recognized() {
        let asking = "● Bash(rm -rf build)\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n";
        assert!(super::screen_is_asking(asking));
        let prompt = "● Done. The header is fixed.\n\n────────\n❯ \n────────\n  ⏵⏵ auto mode on\n";
        assert!(!super::screen_is_asking(prompt));
        // Old questions far above the prompt don't count.
        let old = format!("Do you want to proceed?\n{}❯ \n", "line\n".repeat(20));
        assert!(!super::screen_is_asking(&old));
    }

    #[test]
    fn the_agent_note_tells_agents_about_local_sites_and_comments() {
        let mut pc = crate::compose::ProjectContainers {
            host_sites: vec!["example.com".into()],
            ..Default::default()
        };
        let n = agent_note(&at(&pc), &Default::default());
        assert!(
            n.contains("Sites on the user's computer: example.com"),
            "{n}"
        );
        assert!(!n.contains("get_devtools_comments"), "no browser yet: {n}");
        pc.browser = true;
        let n = agent_note(&at(&pc), &Default::default());
        for part in [
            "open_devtools",
            "get_devtools_comments",
            "resolve_devtools_comment",
        ] {
            assert!(n.contains(part), "{part} missing: {n}");
        }
    }

    use super::*;

    #[test]
    fn recipe_adds_only_clean_extra_packages() {
        let spec = ImageSpec {
            extra_packages: vec!["htop".into(), "npm:cowsay".into(), "bad; rm -rf /".into()],
            ..Default::default()
        };
        let r = recipe(&spec);
        assert!(r.contains("install -y --no-install-recommends htop &&"));
        assert!(r.contains("npm install -g --no-fund --no-audit cowsay"));
        assert!(!r.contains("rm -rf /\n"));
        assert_eq!(recipe(&ImageSpec::default()), AGENTS_DOCKERFILE);
    }

    #[test]
    fn only_the_desktop_gets_vs_code() {
        let terminal = recipe(&ImageSpec::default());
        assert!(!terminal.contains("packages.microsoft.com"));
        let desktop = recipe(&ImageSpec {
            kind: SandboxKind::Desktop,
            ..Default::default()
        });
        assert!(desktop.contains("packages.microsoft.com"));
        assert!(desktop.starts_with(AGENTS_DOCKERFILE));
    }

    #[test]
    fn the_build_script_runs_last_as_a_heredoc() {
        let spec = ImageSpec {
            extra_packages: vec!["htop".into()],
            build_script: "apt-get update\napt-get install -y wget\n".into(),
            ..Default::default()
        };
        let r = recipe(&spec);
        let at = r.find("RUN <<'PROMPTSCOPE_SCRIPT'\nset -e\napt-get update\napt-get install -y wget\nPROMPTSCOPE_SCRIPT\n");
        assert!(at.is_some(), "{r}");
        assert!(at > r.find("htop"), "after the packages");
        assert!(check_script(&spec.build_script).is_ok());
        assert!(check_script("echo hi\n  PROMPTSCOPE_SCRIPT\nrm -rf /").is_err());
    }

    #[test]
    fn text_for_the_sandbox_has_linux_line_endings() {
        assert_eq!(linux_lines("a\r\nb\r\n"), "a\nb\n");
        assert_eq!(linux_lines("one line"), "one line");
    }

    #[test]
    fn shells_start_in_tmux_for_the_clipboard_keys() {
        let p = SandboxProject {
            dir: PathBuf::from("/code/client"),
            slug: "client".into(),
            path: "/workspaces/client".into(),
        };
        let cmd = shell_command(&p, None);
        assert!(
            cmd.contains(" -e PROMPTSCOPE_PROJECT=client -w //workspaces/client ")
                && cmd.ends_with(" promptscope-shell"),
            "{cmd}"
        );
        assert!(!cmd.contains("PROMPTSCOPE_ACCOUNT"));
        assert!(shell_command(&p, Some("work")).contains(" -e PROMPTSCOPE_ACCOUNT=work "));
        assert!(!shell_command(&p, Some("bad; rm")).contains("PROMPTSCOPE_ACCOUNT"));
        for part in [
            "/usr/local/bin/promptscope-shell",
            "/usr/local/bin/promptscope-paste",
            "bind -n C-v run-shell",
            "-x promptscope-shell",
        ] {
            assert!(BASE_DOCKERFILE.contains(part), "{part}");
        }
    }

    #[test]
    fn local_company_proxy_is_reached_through_the_host() {
        assert_eq!(
            proxy_for_container("http://u:p@127.0.0.1:3128"),
            "http://u:p@host.docker.internal:3128"
        );
        assert_eq!(
            proxy_for_container("http://192.168.1.5:8080/"),
            "http://192.168.1.5:8080"
        );
    }

    #[test]
    fn base_image_is_tagged_with_its_dockerfile_hash() {
        let terminal = base_image(SandboxKind::Terminal);
        assert!(terminal.ends_with("-terminal"), "{terminal}");
        let base = base_image(SandboxKind::Desktop);
        assert_eq!(terminal, format!("{base}-terminal"));
        let tag = base.strip_prefix(&format!("{BASE_REPO}:")).unwrap();
        assert_eq!(tag.len(), 12);
        assert!(
            tag.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }

    #[test]
    fn updates_cover_the_agents_of_the_image() {
        let mut installed: Vec<&str> = [BASE_DOCKERFILE, AGENTS_DOCKERFILE]
            .iter()
            .flat_map(|d| d.lines())
            .filter_map(|l| l.strip_prefix("RUN npm install -g --no-fund --no-audit "))
            .flat_map(|l| l.trim_end_matches('\\').split_whitespace())
            .collect();
        installed.sort_unstable();
        let mut updated = NPM_AGENTS.to_vec();
        updated.sort_unstable();
        assert_eq!(installed, updated);
        assert!(BASE_DOCKERFILE.contains("pipx install mistral-vibe"));
        let script = update_script();
        assert!(
            script.contains("npm install -g --prefix ~/.local "),
            "{script}"
        );
        assert!(script.contains(&NPM_AGENTS.join(" ")), "{script}");
    }

    #[test]
    fn proprietary_tools_are_not_in_the_published_base() {
        for name in ["claude-code", "@github/copilot"] {
            assert!(!BASE_DOCKERFILE.contains(&format!("install -g --no-fund --no-audit {name}")));
            assert!(AGENTS_DOCKERFILE.contains(name), "{name}");
        }
        assert!(VSCODE_DOCKERFILE.contains("packages.microsoft.com"));
        assert!(!VSCODE_DOCKERFILE.contains("FROM "));
        assert!(!BASE_DOCKERFILE.contains("@anthropic-ai/claude-code"));
        assert!(!BASE_DOCKERFILE.contains("packages.microsoft.com"));
        assert!(AGENTS_DOCKERFILE.contains("FROM ${BASE}"));
    }

    /// Runs the script that registers the MCP server against a scratch home folder.
    #[test]
    fn mcp_registration_adds_and_removes_only_its_own_entries() {
        let python = ["python3", "python"].into_iter().find(|p| {
            Command::new(p)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        });
        let Some(python) = python else {
            return; // no Python here; the sandbox has it
        };
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        std::fs::write(
            h.join(".claude.json"),
            r#"{"theme": "dark", "mcpServers": {"other": {"type": "stdio"}}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(h.join(".codex")).unwrap();
        std::fs::write(
            h.join(".codex/config.toml"),
            "model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"x\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(h.join(".config/Code/User")).unwrap();
        std::fs::write(h.join(".config/Code/User/mcp.json"), "// comments\n{}").unwrap();
        let on = crate::compose::ProjectContainers {
            enabled: true,
            ..Default::default()
        };
        let off = crate::compose::ProjectContainers::default();
        let work = [crate::accounts::Account {
            name: "Work".into(),
            slug: "work".into(),
        }];
        let jira = crate::plugins::ForAgents {
            servers: vec![(
                "jira".into(),
                "jira".into(),
                crate::plugins::url("jira", "jira"),
            )],
            skills: vec![(
                "jira".into(),
                crate::plugins::Skill {
                    name: "create-ticket".into(),
                    description: "Make a good ticket.".into(),
                    files: vec![
                        (
                            "SKILL.md".into(),
                            b"---\nname: create-ticket\n---\nSteps".to_vec(),
                        ),
                        ("refs/template.md".into(), b"T".to_vec()),
                    ],
                },
            )],
            plugins: vec![("jira".into(), "Jira tickets".into())],
        };
        let none = crate::plugins::ForAgents::default();
        let run = |pc: &crate::compose::ProjectContainers,
                   plugins: &crate::plugins::ForAgents,
                   accounts: &[crate::accounts::Account],
                   notify: bool| {
            let mut c = Command::new(python);
            c.arg("-")
                .env("HOME", h)
                .env("USERPROFILE", h)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = c.spawn().unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(agents_script(&at(pc), plugins, accounts, notify, false).as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        let read_json = |p: &str| -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(h.join(p)).unwrap()).unwrap()
        };
        run(&on, &none, &work, false);
        let claude = read_json(".claude.json");
        assert_eq!(claude["theme"], "dark");
        assert_eq!(claude["mcpServers"]["other"]["type"], "stdio");
        assert_eq!(claude["mcpServers"]["promptscope"]["url"], crate::mcp::URL);
        assert_eq!(
            read_json(".gemini/settings.json")["mcpServers"]["promptscope"]["httpUrl"],
            crate::mcp::URL
        );
        assert_eq!(
            read_json(".config/opencode/opencode.json")["mcp"]["promptscope"]["type"],
            "remote"
        );
        assert_eq!(
            read_json(".copilot/mcp-config.json")["mcpServers"]["promptscope"]["type"],
            "http"
        );
        let toml = std::fs::read_to_string(h.join(".codex/config.toml")).unwrap();
        assert!(toml.contains("model = \"o3\"") && toml.contains("[mcp_servers.other]"));
        assert!(toml.contains(&format!(
            "[mcp_servers.promptscope]\nurl = \"{}\"\n",
            crate::mcp::URL
        )));
        // A file with comments is left alone.
        assert_eq!(
            std::fs::read_to_string(h.join(".config/Code/User/mcp.json")).unwrap(),
            "// comments\n{}"
        );
        // The account's own folders get the same, made if missing.
        assert_eq!(
            read_json(".accounts/work/claude/.claude.json")["mcpServers"]["promptscope"]["url"],
            crate::mcp::URL
        );
        assert!(
            std::fs::read_to_string(h.join(".accounts/work/codex/config.toml"))
                .unwrap()
                .contains("[mcp_servers.promptscope]")
        );
        for note in [
            ".claude/CLAUDE.md",
            ".accounts/work/claude/CLAUDE.md",
            ".accounts/work/codex/AGENTS.md",
        ] {
            assert!(
                std::fs::read_to_string(h.join(note))
                    .unwrap()
                    .contains("PromptScope sandbox"),
                "{note}"
            );
        }
        // Adding again changes nothing.
        assert_eq!(run(&on, &none, &work, false).trim(), "");

        // A plugin: its server, its skills in every agent's folder, and the note.
        run(&on, &jira, &work, false);
        let claude = read_json(".claude.json");
        assert_eq!(claude["mcpServers"]["promptscope"]["url"], crate::mcp::URL);
        assert_eq!(
            claude["mcpServers"]["jira"]["url"],
            crate::plugins::url("jira", "jira")
        );
        assert!(
            std::fs::read_to_string(h.join(".codex/config.toml"))
                .unwrap()
                .contains("[mcp_servers.jira]")
        );
        for dir in [
            ".promptscope/skills/jira/create-ticket",
            ".claude/skills/jira-create-ticket",
            ".codex/skills/jira-create-ticket",
            ".gemini/skills/jira-create-ticket",
            ".copilot/skills/jira-create-ticket",
            ".config/opencode/skills/jira-create-ticket",
            ".accounts/work/claude/skills/jira-create-ticket",
        ] {
            assert_eq!(
                std::fs::read_to_string(h.join(dir).join("refs/template.md")).unwrap(),
                "T",
                "{dir}"
            );
        }
        let note = std::fs::read_to_string(h.join(".gemini/GEMINI.md")).unwrap();
        assert!(
            note.contains("**jira**: Jira tickets MCP server: `jira`.")
                && note.contains("/home/agent/.promptscope/skills/jira/create-ticket/SKILL.md"),
            "{note}"
        );
        assert_eq!(run(&on, &jira, &work, false).trim(), "");
        // Only the plugin: the promptscope server goes, the plugin stays.
        run(&off, &jira, &work, false);
        let claude = read_json(".claude.json");
        assert!(claude["mcpServers"].get("promptscope").is_none());
        assert!(claude["mcpServers"].get("jira").is_some());
        // The plugin removed: its server and skills go too.
        run(&off, &none, &[], false);
        assert!(!h.join(".claude/skills/jira-create-ticket").exists());
        assert!(!h.join(".promptscope/skills/jira").exists());
        let claude = read_json(".claude.json");
        assert!(claude["mcpServers"].get("promptscope").is_none());
        assert!(
            read_json(".accounts/work/claude/.claude.json")["mcpServers"]
                .get("promptscope")
                .is_none()
        );
        // The note stays, without the tools and the plugin.
        let note = std::fs::read_to_string(h.join(".accounts/work/claude/CLAUDE.md")).unwrap();
        assert!(note.contains("Heavy work"), "{note}");
        assert!(
            !note.contains("MCP server") && !note.contains("Jira"),
            "{note}"
        );
        assert_eq!(claude["mcpServers"]["other"]["type"], "stdio");
        let toml = std::fs::read_to_string(h.join(".codex/config.toml")).unwrap();
        assert_eq!(
            toml,
            "model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"x\"\n"
        );
    }

    /// The notification hooks: added next to the user's own, kept once, taken away again.
    #[test]
    fn notify_hooks_add_and_remove_only_their_own() {
        let Some(python) = ["python3", "python"].into_iter().find(|p| {
            Command::new(p)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        }) else {
            return; // no Python here; the sandbox has it
        };
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        std::fs::create_dir_all(h.join(".claude")).unwrap();
        let own_hook = r#"{"hooks": [{"type": "command", "command": "say hi"}]}"#;
        std::fs::write(
            h.join(".claude/settings.json"),
            format!(r#"{{"model": "opus", "hooks": {{"Stop": [{own_hook}]}}}}"#),
        )
        .unwrap();
        std::fs::create_dir_all(h.join(".codex")).unwrap();
        let codex = "model = \"o3\"\n\n[tui]\nx = 1\n";
        std::fs::write(h.join(".codex/config.toml"), codex).unwrap();
        let work = [crate::accounts::Account {
            name: "Work".into(),
            slug: "work".into(),
        }];
        let pc = crate::compose::ProjectContainers::default();
        let none = crate::plugins::ForAgents::default();
        let run = |notify: bool| {
            let mut child = Command::new(python)
                .arg("-")
                .env("HOME", h)
                .env("USERPROFILE", h)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(agents_script(&at(&pc), &none, &work, notify, false).as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        let read_json = |p: &str| -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(h.join(p)).unwrap()).unwrap()
        };

        run(true);
        assert!(h.join(".local/bin/promptscope-notify").exists());
        for settings in [
            ".claude/settings.json",
            ".accounts/work/claude/settings.json",
        ] {
            let s = read_json(settings);
            let stop = s["hooks"]["Stop"].as_array().unwrap();
            let last = stop.last().unwrap()["hooks"][0]["command"]
                .as_str()
                .unwrap();
            assert!(
                last.ends_with("promptscope-notify claude done"),
                "{settings}"
            );
            let wait = s["hooks"]["Notification"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap();
            assert!(
                wait.ends_with("promptscope-notify claude waiting"),
                "{settings}"
            );
        }
        let s = read_json(".claude/settings.json");
        assert_eq!(s["model"], "opus");
        assert_eq!(s["hooks"]["Stop"][0]["hooks"][0]["command"], "say hi");
        for toml in [".codex/config.toml", ".accounts/work/codex/config.toml"] {
            let t = std::fs::read_to_string(h.join(toml)).unwrap();
            let first = t.lines().next().unwrap();
            assert!(
                first.starts_with("notify = [") && first.ends_with("\"codex\"]"),
                "{toml}"
            );
        }
        assert!(
            std::fs::read_to_string(h.join(".codex/config.toml"))
                .unwrap()
                .ends_with(codex)
        );
        // Again: nothing changes.
        assert_eq!(run(true).trim(), "");

        // Someone else's Codex notify is left alone.
        std::fs::write(
            h.join(".accounts/work/codex/config.toml"),
            "notify = [\"mine\"]\n",
        )
        .unwrap();
        run(true);
        assert_eq!(
            std::fs::read_to_string(h.join(".accounts/work/codex/config.toml")).unwrap(),
            "notify = [\"mine\"]\n"
        );

        // Off: only the user's own hook and settings stay.
        run(false);
        assert!(!h.join(".local/bin/promptscope-notify").exists());
        let s = read_json(".claude/settings.json");
        assert_eq!(s["hooks"]["Stop"].as_array().unwrap().len(), 1);
        assert!(s["hooks"].get("Notification").is_none());
        assert!(
            read_json(".accounts/work/claude/settings.json")
                .get("hooks")
                .is_none()
        );
        assert_eq!(
            std::fs::read_to_string(h.join(".codex/config.toml")).unwrap(),
            codex
        );
        assert_eq!(run(false).trim(), "");
    }

    /// rtk's hooks: added next to the user's own, kept once, taken away again; not added when
    /// the user has set up rtk there, or when the image has no rtk.
    #[test]
    fn rtk_hooks_add_and_remove_only_their_own() {
        let Some(python) = ["python3", "python"].into_iter().find(|p| {
            Command::new(p)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        }) else {
            return; // no Python here; the sandbox has it
        };
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let write = |p: &str, text: &str| {
            std::fs::create_dir_all(h.join(p).parent().unwrap()).unwrap();
            std::fs::write(h.join(p), text).unwrap();
        };
        let read_json = |p: &str| -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(h.join(p)).unwrap()).unwrap()
        };
        let own = r#"{"model": "opus", "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "say hi"}]}]}}"#;
        write(".claude/settings.json", own);
        write(".gemini/settings.json", r#"{"theme": "dark"}"#);
        // The account's Codex has the user's own rtk hook.
        let theirs = r#"{"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "rtk hook codex"}]}]}}"#;
        write(".accounts/work/codex/hooks.json", theirs);
        let work = [crate::accounts::Account {
            name: "Work".into(),
            slug: "work".into(),
        }];
        let rtk = h.join("rtk").to_string_lossy().replace('\\', "/");
        let run = |shorten: bool| {
            let none = crate::plugins::ForAgents::default();
            let script = agents_script(&at(&Default::default()), &none, &work, false, shorten)
                .replace("/usr/local/bin/rtk", &rtk);
            let mut child = Command::new(python)
                .arg("-")
                .env("HOME", h)
                .env("USERPROFILE", h)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(script.as_bytes()).unwrap();
            drop(stdin);
            let out = child.wait_with_output().unwrap();
            let err = String::from_utf8_lossy(&out.stderr).to_string();
            assert!(out.status.success(), "{err}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run(true);
        assert!(!h.join(".codex/hooks.json").exists(), "no rtk in the image");

        write("rtk", "");
        run(true);
        let hook = |file: &str, event: &str, i: usize| {
            read_json(file)["hooks"][event][i]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let pre = "PreToolUse";
        assert_eq!(hook(".claude/settings.json", pre, 0), "say hi");
        for (file, i) in [
            (".claude/settings.json", 1),
            (".accounts/work/claude/settings.json", 0),
        ] {
            assert_eq!(hook(file, pre, i), format!("{rtk} hook claude"));
        }
        assert_eq!(
            hook(".codex/hooks.json", pre, 0),
            format!("{rtk} hook codex")
        );
        let gemini = hook(".gemini/settings.json", "BeforeTool", 0);
        assert!(
            gemini.starts_with(&format!("{rtk} hook gemini | sed ")),
            "{gemini}"
        );
        assert_eq!(
            read_json(".copilot/hooks/promptscope-rtk.json")["hooks"][pre][0]["command"],
            format!("{rtk} hook copilot")
        );
        // Again: nothing changes.
        assert_eq!(run(true), "");

        run(false);
        let json = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        assert_eq!(read_json(".claude/settings.json"), json(own));
        assert_eq!(
            read_json(".gemini/settings.json"),
            json(r#"{"theme": "dark"}"#)
        );
        assert_eq!(read_json(".codex/hooks.json"), json("{}"));
        assert!(!h.join(".copilot/hooks/promptscope-rtk.json").exists());
        // Theirs was never touched.
        let codex = std::fs::read_to_string(h.join(".accounts/work/codex/hooks.json")).unwrap();
        assert_eq!(codex, theirs);
        assert_eq!(run(false), "");
    }

    #[test]
    fn tag_changes_with_the_recipe() {
        let plain = ImageSpec::default();
        let with = |f: fn(&mut ImageSpec)| {
            let mut s = plain.clone();
            f(&mut s);
            image_tag(&s)
        };
        assert_ne!(
            image_tag(&plain),
            with(|s| s.extra_packages = vec!["htop".into()])
        );
        assert_ne!(image_tag(&plain), with(|s| s.kind = SandboxKind::Desktop));
        assert_ne!(
            image_tag(&plain),
            with(|s| s.build_script = "echo hi".into())
        );
        assert!(image_tag(&plain).starts_with("promptscope-sandbox:"));
        assert!(image_tag(&plain).contains("-terminal-"));
        assert!(with(|s| s.kind = SandboxKind::Desktop).contains("-desktop-"));
    }
}
