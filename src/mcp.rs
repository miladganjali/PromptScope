//! The MCP server that lets agents in the sandbox manage the project's Docker Compose
//! containers, without Docker inside the sandbox and without the Docker socket.
//!
//! Agents reach it at `http://127.0.0.1:3128/mcp` inside the sandbox: the relay there adds
//! the token and passes the request to the intercept proxy (`mitm.rs`), which hands it here.
//! It speaks MCP's Streamable HTTP transport with plain JSON responses. Every tool works on
//! the one compose project of the project folder, never on Docker in general; `compose.rs`
//! checks and approves what `up` and `build` run.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::compose::{self, Config, Project, ProjectContainers};
use crate::projects::{self, SandboxProject};
use crate::proxy::{EventSink, ProxyEvent};

/// The address agents in the sandbox use.
pub const URL: &str = "http://127.0.0.1:3128/mcp";
const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// Where tool calls are kept, in the log folder, so the list shows them after a restart.
pub const CALLS_FILE: &str = "container-calls.jsonl";

const INSTRUCTIONS: &str = "This server is PromptScope's link from this sandbox to the user's computer. \
Which tools work depends on what the user turned on in PromptScope.

Project containers (containers_status, container_logs, compose_config, restart, start, stop, up, build, \
down, exec) manage this project's Docker Compose containers, which run on the user's computer, outside this \
sandbox. Use containers_status first. Services are reached from the sandbox by their service name (for \
example http://web:80 or db:5432). `up` and `build` need the user's approval in PromptScope whenever the \
compose configuration changed; if a call says it is waiting for approval, ask the user to approve it and try \
again. The user may also have PromptScope refuse settings that give containers power over the host \
(privileged mode, host networking, the Docker socket, files outside the project).

Programs on the user's computer: host_programs lists the programs the user allows (for example yarn, node, \
npx, cypress or blender) and the ports you may open there. run_on_host runs one in the project folder on the \
user's computer: use it instead of running those programs here, because the user's computer has the real \
tools, browsers and links, and is faster. Pass the program and its arguments separately; there is no shell, \
so no pipes or &&. Paths under the project's folder here are mapped to its folder there. For something that keeps \
running (a dev server, a watcher) pass background: true, then read its output with host_output (it can wait \
for a line such as `Local:`) and stop it with host_stop. A server on the user's computer is reached from \
this sandbox at http://host.docker.internal:<port>: the ports your background runs listen on open by \
themselves while they run (host_output shows them), and host_programs lists any others the user opened. \
`localhost` here is this sandbox, not the user's computer. host_programs also lists the sites on the \
user's computer (names such as example.com) that you may open by their name.

Heavy work (test suites, builds, browser tests) can overload the user's computer. host_programs says how much \
CPU and memory it and Docker have now: look before you start heavy work. Run one heavy thing at a time, \
wherever it runs (this sandbox, the user's computer or a container). Test runners start a worker for each CPU \
core: give a small fixed number, such as `jest --maxWorkers=2`. While you work run only the tests that matter, \
and the full suite once at the end. All runs on the user's computer share one limit on memory and processes.

Calls that take longer than about 40 seconds go on in the background: then call job_status, which waits for \
them to end, and never start them again meanwhile. \
When several projects are open in this sandbox, tools take a `project`: name the one you work in, and only \
that one. A run may need the user's approval in PromptScope: if a call \
says it is waiting, ask the user to answer it, then call job_status.";

/// Where the server finds the sandbox's projects and their current settings (read on every
/// call, so a change in PromptScope applies at once).
#[derive(Clone)]
pub struct Setup {
    pub projects: Vec<SandboxProject>,
    pub load: LoadSettings,
}

/// The settings of the project in a folder.
pub type LoadSettings = Arc<dyn Fn(&Path) -> ProjectContainers + Send + Sync>;

impl Setup {
    fn all(&self) -> impl Iterator<Item = ProjectContainers> + '_ {
        self.projects.iter().map(|p| (self.load)(&p.dir))
    }

    /// What the one Chrome on the user's computer may open: the sites of every project that
    /// has it turned on.
    pub fn browser(&self) -> ProjectContainers {
        let mut sum = ProjectContainers::default();
        for pc in self.all().filter(crate::browser::offered) {
            sum.browser = true;
            for s in pc.host_sites {
                crate::local::add_site(&mut sum.host_sites, s);
            }
        }
        sum
    }

    /// The projects whose site a page is, for messages about it.
    pub fn projects_of_page(&self, url: &str) -> Vec<SandboxProject> {
        let Ok(u) = reqwest::Url::parse(url) else {
            return vec![];
        };
        let (Some(host), Some(port)) = (u.host_str(), u.port_or_known_default()) else {
            return vec![];
        };
        self.projects
            .iter()
            .filter(|p| {
                let pc = (self.load)(&p.dir);
                crate::browser::offered(&pc)
                    && crate::local::site_listed(&pc.host_sites, host, port)
            })
            .cloned()
            .collect()
    }

    /// The project a call is for: the only one, the one it names, or the one its `cwd` is in.
    /// Never a guess, since each project allows different things.
    fn pick(&self, args: &Value) -> Result<&SandboxProject, String> {
        let named = args["project"].as_str().map(str::trim).unwrap_or("");
        if !named.is_empty() {
            return projects::find(&self.projects, named).ok_or_else(|| {
                format!(
                    "There is no project `{named}` here. Projects: {}.",
                    projects::list(&self.projects)
                )
            });
        }
        if let [one] = self.projects.as_slice() {
            return Ok(one);
        }
        args["cwd"]
            .as_str()
            .and_then(|c| projects::at_path(&self.projects, c.trim()))
            .ok_or_else(|| {
                format!(
                    "Several projects are open in this sandbox. Say which one you work in with `project`: {}.",
                    projects::list(&self.projects)
                )
            })
    }
}

pub struct Server {
    setup: Setup,
    sink: EventSink,
    log_dir: PathBuf,
    /// By project (its slug): the call that changes the stack, while it runs. Only one at a
    /// time, so a retry cannot run `docker compose up` twice at once.
    running: std::sync::Mutex<BTreeMap<String, Running>>,
    /// By project: how the last call that went on in the background ended, for `job_status`.
    finished: std::sync::Mutex<BTreeMap<String, Finished>>,
}

struct Running {
    tool: String,
    args: String,
    started: std::time::Instant,
}

struct Finished {
    tool: String,
    args: String,
    result: ToolResult,
    at: std::time::Instant,
}

/// MCP clients give up on a call after about a minute, so a call answers within this
/// time and keeps going in the background if it needs longer.
const ANSWER_WITHIN: Duration = Duration::from_secs(40);
/// How long `job_status` waits for a running call to end, so agents need not ask again and
/// again: every question makes the model read its whole conversation once more.
const JOB_WAIT: Duration = Duration::from_secs(40);

/// Tools about background runs, which have a number of their own, so they need no project.
fn needs_no_project(tool: &str) -> bool {
    matches!(tool, "host_output" | "host_stop")
}

/// Tools that only read, so they run even while another call changes the stack.
fn reads_only(tool: &str) -> bool {
    matches!(
        tool,
        "containers_status"
            | "container_logs"
            | "compose_config"
            | "job_status"
            | "host_programs"
            | "host_output"
            | "host_stop"
    )
}

fn ago(t: std::time::Instant) -> String {
    let s = t.elapsed().as_secs();
    if s < 90 {
        format!("{s} seconds")
    } else {
        format!("{} minutes", s / 60)
    }
}

/// One tool call, as the list shows it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Call {
    pub at: DateTime<Utc>,
    pub tool: String,
    pub args: String,
    /// The project folder, when the call is about one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub ok: bool,
    /// The first line of the result.
    pub result: String,
}

impl Call {
    pub fn text(&self) -> String {
        let args = if self.args.is_empty() {
            String::new()
        } else {
            format!(" {}", self.args)
        };
        let failed = if self.ok { "" } else { "refused/failed: " };
        if self.tool == "run_on_host" {
            return format!("agent → this computer:{args} → {failed}{}", self.result);
        }
        format!(
            "agent → containers: {}{args} → {failed}{}",
            self.tool, self.result
        )
    }
}

/// The tool calls saved in `log_dir`, oldest first.
pub fn list_calls(log_dir: &Path) -> Vec<Call> {
    std::fs::read_to_string(log_dir.join(CALLS_FILE))
        .map(|s| {
            s.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a request that reached the intercept proxy is for this server: `/mcp` in origin
/// form (from the relay) or addressed to the relay itself.
pub fn is_mcp_request<B>(req: &Request<B>) -> bool {
    req.uri().path() == "/mcp" && addressed_to_relay(req)
}

/// Whether a request is in origin form (from the relay) or addressed to the relay itself,
/// `127.0.0.1:3128` in the sandbox.
pub(crate) fn addressed_to_relay<B>(req: &Request<B>) -> bool {
    match req.uri().authority() {
        None => true,
        Some(a) => matches!(a.host(), "127.0.0.1" | "localhost") && a.port_u16() == Some(3128),
    }
}

/// The tools, with a `project` argument when there are several projects to choose from.
fn tools(projects: &[SandboxProject]) -> Value {
    let mut list = tool_list();
    if projects.len() < 2 {
        return list;
    }
    let slugs: Vec<&str> = projects.iter().map(|p| p.slug.as_str()).collect();
    let project = json!({
        "type": "string",
        "enum": slugs,
        "description": format!("The project you work in, by your current folder: {}", projects::list(projects)),
    });
    for t in list.as_array_mut().into_iter().flatten() {
        let name = t["name"].as_str().unwrap_or("").to_string();
        if needs_no_project(&name) {
            continue;
        }
        t["inputSchema"]["properties"]["project"] = project.clone();
        if matches!(name.as_str(), "job_status" | "host_programs") {
            continue; // without one, they answer for every project
        }
        match t["inputSchema"]["required"].as_array_mut() {
            Some(r) => r.push(json!("project")),
            None => t["inputSchema"]["required"] = json!(["project"]),
        }
    }
    list
}

fn tool_list() -> Value {
    let service = json!({"type": "string", "description": "A service name from the compose file"});
    let optional_service =
        json!({"type": "string", "description": "A service name; leave out for all services"});
    json!([
        {"name": "containers_status",
         "description": "List the project's compose services and their containers: state, health and ports.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "container_logs",
         "description": "The latest log lines of a service.",
         "inputSchema": {"type": "object", "properties": {
             "service": service,
             "tail": {"type": "integer", "description": "How many lines (default 200, at most 1000)"},
             "since": {"type": "string", "description": "Only lines since then, e.g. 10m or 2026-01-02T15:04:05"}},
           "required": ["service"]}},
        {"name": "compose_config",
         "description": "The project's resolved compose configuration (read-only).",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "restart", "description": "Restart a service's containers (or all).",
         "inputSchema": {"type": "object", "properties": {"service": optional_service}}},
        {"name": "stop", "description": "Stop a service's containers (or all), keeping them.",
         "inputSchema": {"type": "object", "properties": {"service": optional_service}}},
        {"name": "start", "description": "Start stopped containers of a service (or all).",
         "inputSchema": {"type": "object", "properties": {"service": optional_service}}},
        {"name": "up",
         "description": "Create and start the stack (docker compose up -d), or only some services. Needs the user's approval when the compose configuration changed.",
         "inputSchema": {"type": "object", "properties": {
             "services": {"type": "array", "items": {"type": "string"}, "description": "Leave out for all services"}}}},
        {"name": "build",
         "description": "Rebuild a service's image and recreate its container. Needs the user's approval when the compose configuration changed.",
         "inputSchema": {"type": "object", "properties": {"service": service}, "required": ["service"]}},
        {"name": "down",
         "description": "Stop and remove the stack's containers and networks. Volumes (data) are kept.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "job_status",
         "description": "How the last long call ended (up, build, exec…), or that it is still running. It waits up to 40 seconds for the call to end, so do not sleep or check other tools first. Calls that take longer than about 40 seconds go on in the background.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "host_programs",
         "description": "The programs on the user's computer that run_on_host may run, whether each run needs the user's approval, and how much CPU and memory the computer and Docker have now.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "run_on_host",
         "description": "Run one of the allowed programs on the user's computer (not in this sandbox), in the project folder. No shell: give the program and its arguments separately. Paths under the project's folder here are mapped to its folder there. Heavy runs one at a time, with few workers (e.g. jest --maxWorkers=2).",
         "inputSchema": {"type": "object", "properties": {
             "program": {"type": "string", "description": "A name from host_programs, e.g. yarn"},
             "args": {"type": "array", "items": {"type": "string"}, "description": "The arguments, one per item, e.g. [\"run\", \"build\"]"},
             "cwd": {"type": "string", "description": "A folder in the project to run in (relative, or its path in this sandbox); default the project folder"},
             "timeout_seconds": {"type": "integer", "description": "Stop it after this long (default 600, at most 3600). Not for background runs"},
             "background": {"type": "boolean", "description": "Keep it running after the call (a dev server, a watcher): returns a job number for host_output and host_stop"}},
           "required": ["program"]}},
        {"name": "host_output",
         "description": "Whether a background run_on_host job still runs, and the end of its output. Without job, lists the background runs.",
         "inputSchema": {"type": "object", "properties": {
             "job": {"type": "integer", "description": "The job number run_on_host gave"},
             "lines": {"type": "integer", "description": "How many of the last lines to show (default 60, at most 400)"},
             "until": {"type": "string", "description": "Wait until the output contains this text, e.g. `Local:` or `compiled`"},
             "wait_seconds": {"type": "integer", "description": "How long to wait for `until` (default 25, at most 30); call again to wait longer"}}}},
        {"name": "host_stop",
         "description": "Stop a background run_on_host job and everything it started.",
         "inputSchema": {"type": "object", "properties": {
             "job": {"type": "integer", "description": "The job number run_on_host gave"}},
           "required": ["job"]}},
        {"name": "exec",
         "description": "Run a shell command inside a running service container (sh -c). Only for services the user allowed in PromptScope. Heavy runs one at a time, with few workers.",
         "inputSchema": {"type": "object", "properties": {
             "service": service,
             "command": {"type": "string", "description": "The command, run with sh -c"},
             "timeout_seconds": {"type": "integer", "description": "Stop it after this long (default 600, at most 3600)"}},
           "required": ["service", "command"]}}
    ])
}

pub(crate) type ToolResult = Result<String, String>;

impl Server {
    pub fn new(setup: Setup, sink: EventSink, log_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            setup,
            sink,
            log_dir,
            running: Default::default(),
            finished: Default::default(),
        })
    }

    /// Whether the user lets the sandbox open this port on this computer.
    pub fn host_port_allowed(&self, port: u16) -> bool {
        self.setup.all().any(|pc| pc.open_ports().contains(&port))
    }

    /// Whether the user lets the sandbox open this local site (`local.rs`).
    pub fn host_site_allowed(&self, host: &str, port: u16) -> bool {
        self.setup
            .all()
            .any(|pc| crate::local::site_listed(&pc.host_sites, host, port))
    }

    /// Why the sandbox may not open this port of a site the user listed; `None` when no
    /// project lists the site.
    pub fn host_site_refusal(&self, host: &str, port: u16) -> Option<String> {
        let mut sites = vec![];
        for s in self.setup.all().flat_map(|pc| pc.host_sites) {
            if s.name.eq_ignore_ascii_case(host.trim_end_matches('.')) {
                crate::local::add_site(&mut sites, s);
            }
        }
        (!sites.is_empty()).then(|| crate::local::site_refusal(&sites, host, port))
    }

    /// Answer one HTTP request.
    pub async fn handle<B>(self: Arc<Self>, req: Request<B>) -> Response<Body>
    where
        B: axum::body::HttpBody<Data = axum::body::Bytes> + Send + 'static,
        B::Error: Into<axum::BoxError>,
    {
        if req.method() != Method::POST {
            let mut r = Response::new(Body::from("PromptScope MCP: POST JSON-RPC messages here"));
            *r.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
            r.headers_mut()
                .insert(header::ALLOW, header::HeaderValue::from_static("POST"));
            return r;
        }
        let bytes = match axum::body::to_bytes(Body::new(req.into_body()), 4 * 1024 * 1024).await {
            Ok(b) => b,
            Err(_) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &rpc_error(Value::Null, -32700, "could not read the request"),
                );
            }
        };
        let msg: Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &rpc_error(Value::Null, -32700, "not JSON"),
                );
            }
        };
        let reply = match msg {
            Value::Array(items) => {
                let mut out = vec![];
                for m in items {
                    if let Some(r) = self.clone().message(m).await {
                        out.push(r);
                    }
                }
                (!out.is_empty()).then_some(Value::Array(out))
            }
            m => self.clone().message(m).await,
        };
        match reply {
            Some(r) => json_response(StatusCode::OK, &r),
            None => {
                let mut r = Response::new(Body::empty());
                *r.status_mut() = StatusCode::ACCEPTED;
                r
            }
        }
    }

    /// Answer one JSON-RPC message; `None` for notifications and responses.
    pub async fn message(self: Arc<Self>, m: Value) -> Option<Value> {
        let id = m.get("id").cloned()?;
        let method = m["method"].as_str().unwrap_or("").to_string();
        let params = m.get("params").cloned().unwrap_or(Value::Null);
        Some(match method.as_str() {
            "initialize" => {
                let asked = params["protocolVersion"].as_str().unwrap_or("");
                let version = if PROTOCOLS.contains(&asked) {
                    asked
                } else {
                    PROTOCOLS[1]
                };
                rpc_result(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {"tools": {"listChanged": false}},
                        "serverInfo": {"name": "promptscope-containers", "title": "PromptScope project containers", "version": env!("CARGO_PKG_VERSION")},
                        "instructions": INSTRUCTIONS,
                    }),
                )
            }
            "ping" => rpc_result(id, json!({})),
            "tools/list" => rpc_result(id, json!({"tools": tools(&self.setup.projects)})),
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or("").to_string();
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let result = self.clone().call_in_time(name, args).await;
                let (text, is_error) = match result {
                    Ok(t) => (t, false),
                    Err(e) => (e, true),
                };
                rpc_result(
                    id,
                    json!({"content": [{"type": "text", "text": text}], "isError": is_error}),
                )
            }
            "" => rpc_error(id, -32600, "not a JSON-RPC request"),
            other => rpc_error(id, -32601, &format!("unknown method {other}")),
        })
    }

    /// Run a tool, answering within `ANSWER_WITHIN`: a call that takes longer goes on in
    /// the background, and `job_status` tells how it ended.
    async fn call_in_time(self: Arc<Self>, name: String, args: Value) -> ToolResult {
        if name == "job_status" {
            self.wait_for_job(&args, JOB_WAIT).await;
            let r = self.job_status(&args);
            self.record(&name, &args, &r);
            return r;
        }
        let exclusive = !reads_only(&name);
        let project = match self.setup.pick(&args) {
            Ok(p) => Some(p.clone()),
            Err(e) if exclusive => {
                let e = Err(e);
                self.record(&name, &args, &e);
                return e;
            }
            Err(_) => None, // `call` says so when it needs one
        };
        let slug = project.as_ref().map(|p| p.slug.clone()).unwrap_or_default();
        if exclusive {
            let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(r) = running.get(&slug) {
                let e = Err(format!(
                    "`{}` is still running (for {}). Only one call that changes the stack runs at a time: wait, then call job_status to see how it ended. Do not start it again.",
                    r.tool,
                    ago(r.started)
                ));
                drop(running);
                self.record(&name, &args, &e);
                return e;
            }
            running.insert(
                slug.clone(),
                Running {
                    tool: name.clone(),
                    args: describe_args(&args),
                    started: std::time::Instant::now(),
                },
            );
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let me = self.clone();
        let (n, a) = (name.clone(), args.clone());
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| me.call(&n, &a)))
                .unwrap_or_else(|_| Err("the tool crashed".into()));
            me.record(&n, &a, &r);
            let _ = tx.send(r.clone());
            if exclusive {
                // The result first: `job_status` looks for it as soon as nothing runs.
                me.finished
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(
                        slug.clone(),
                        Finished {
                            tool: n,
                            args: describe_args(&a),
                            result: r,
                            at: std::time::Instant::now(),
                        },
                    );
                me.running
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&slug);
            }
        });
        match tokio::time::timeout(ANSWER_WITHIN, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err("the tool crashed".into()),
            Err(_) if project.is_some_and(|p| crate::host::waiting(&p.dir)) => Ok(format!(
                "`{name}` is waiting for the user's approval in PromptScope. Ask the user to answer it there, then call job_status to see how it ended. Do not start it again."
            )),
            Err(_) => Ok(format!(
                "`{name}` is still running ({} seconds so far; pulling images or building can take minutes). It goes on in the background. Call job_status, which waits for it to end. Do not start it again.",
                ANSWER_WITHIN.as_secs()
            )),
        }
    }

    /// Wait until the project's running call ends, at most `limit`. Without a project to
    /// wait for (several are open and none is named) it does not wait.
    async fn wait_for_job(&self, args: &Value, limit: Duration) {
        let Ok(project) = self.setup.pick(args) else {
            return;
        };
        let end = std::time::Instant::now() + limit;
        while std::time::Instant::now() < end
            && self
                .running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&project.slug)
        {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// `job_status`: for the project it names, else for every project.
    fn job_status(&self, args: &Value) -> ToolResult {
        if args["project"].as_str().is_some() || self.setup.projects.len() < 2 {
            return self.project_job(&self.setup.pick(args)?.slug);
        }
        let mut out = String::new();
        for p in &self.setup.projects {
            let text = self.project_job(&p.slug).unwrap_or_else(|e| e);
            out.push_str(&format!("Project {}: {text}\n", p.slug));
        }
        Ok(out)
    }

    /// What runs now, or how the last call that went on in the background ended.
    fn project_job(&self, slug: &str) -> ToolResult {
        if let Some(r) = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(slug)
        {
            let args = if r.args.is_empty() {
                String::new()
            } else {
                format!(" ({})", r.args)
            };
            return Ok(format!(
                "`{}`{args} is still running, for {} now. Call job_status again to keep waiting.",
                r.tool,
                ago(r.started)
            ));
        }
        let finished = self.finished.lock().unwrap_or_else(|e| e.into_inner());
        match finished.get(slug) {
            None => Ok("Nothing is running, and nothing ran in the background yet.".into()),
            Some(f) => {
                let args = if f.args.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", f.args)
                };
                let head = format!("`{}`{args} finished {} ago", f.tool, ago(f.at));
                match &f.result {
                    Ok(t) => Ok(format!("{head}:\n{t}")),
                    Err(e) => Err(format!("{head} and failed:\n{e}")),
                }
            }
        }
    }

    /// Show the call in PromptScope and keep it in the log folder.
    fn record(&self, tool: &str, raw: &Value, result: &ToolResult) {
        let args = if tool == "run_on_host" {
            command_line(raw)
        } else {
            describe_args(raw)
        };
        let project = self
            .setup
            .pick(raw)
            .ok()
            .filter(|_| !needs_no_project(tool));
        record_call(
            &self.log_dir,
            &self.sink,
            tool,
            args,
            project.map(|p| p.dir.as_path()),
            result,
        );
    }

    /// Run a tool. `Err` is shown to the agent as a failed call.
    pub fn call(&self, name: &str, args: &Value) -> ToolResult {
        match name {
            "host_programs" if self.setup.pick(args).is_err() && args["project"].is_null() => {
                let mut out = String::new();
                for p in &self.setup.projects {
                    let list = host_programs(&(self.setup.load)(&p.dir));
                    out.push_str(&format!("## Project {} ({})\n{list}\n", p.slug, p.path));
                }
                return Ok(out + &computer());
            }
            "host_output" => {
                return match args["job"].as_u64() {
                    None => Ok(crate::host::list_jobs()),
                    Some(id) => crate::host::output(
                        id,
                        args["lines"].as_u64().unwrap_or(60).clamp(1, 400) as usize,
                        args["until"].as_str().filter(|u| !u.is_empty()),
                        Duration::from_secs(args["wait_seconds"].as_u64().unwrap_or(25).min(30)),
                    ),
                };
            }
            "host_stop" => {
                return match args["job"].as_u64() {
                    Some(id) => crate::host::stop(id),
                    None => Err("Say which job (the number run_on_host gave).".into()),
                };
            }
            _ => {}
        }
        let at = self.setup.pick(args)?;
        let dir = &at.dir;
        let pc = (self.setup.load)(dir);
        match name {
            "host_programs" => return Ok(host_programs(&pc) + &computer()),
            "run_on_host" => return self.run_on_host(at, &pc, args),
            _ => {}
        }
        if !pc.enabled {
            return Err(
                "Project containers are turned off in PromptScope (Sandbox → Project containers)."
                    .into(),
            );
        }
        let project = Project::new(dir, &pc).map_err(|e| format!("{e:#}"))?;
        let config = || project.config().map_err(|e| format!("{e:#}"));
        let service_arg = |cfg: &Config, required: bool| -> Result<Option<String>, String> {
            match args["service"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(s) if compose::has_service(cfg, s) => Ok(Some(s.to_string())),
                Some(s) => Err(format!(
                    "There is no service `{s}`. Services: {}",
                    cfg.services().join(", ")
                )),
                None if required => Err(format!(
                    "Say which service. Services: {}",
                    cfg.services().join(", ")
                )),
                None => Ok(None),
            }
        };
        let minutes = |m: u64| Duration::from_secs(m * 60);
        match name {
            "containers_status" => {
                let cfg = config()?;
                let out = run(
                    &project,
                    &[
                        "ps",
                        "--all",
                        "--format",
                        "table {{.Service}}\t{{.State}}\t{{.Status}}\t{{.Ports}}",
                    ],
                    minutes(1),
                )?;
                let joined = self.join(&pc, &cfg);
                let mut text = format!(
                    "Project `{}`, services: {}.\n\n",
                    cfg.name(),
                    cfg.services().join(", ")
                );
                if out.lines().count() <= 1 {
                    text.push_str("No containers yet: use `up` to start the stack.\n");
                } else {
                    text.push_str(&out);
                    text.push('\n');
                }
                text.push_str(&joined);
                Ok(text)
            }
            "container_logs" => {
                let cfg = config()?;
                let service = service_arg(&cfg, true)?.unwrap_or_default();
                let tail = args["tail"]
                    .as_u64()
                    .unwrap_or(200)
                    .clamp(1, 1000)
                    .to_string();
                let mut a = vec!["logs", "--no-color", "--tail", &tail];
                let since = args["since"].as_str().unwrap_or("").trim().to_string();
                if !since.is_empty() {
                    if !since
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || ":.-+".contains(c))
                    {
                        return Err("`since` must look like 10m or 2026-01-02T15:04:05".into());
                    }
                    a.extend(["--since", &since]);
                }
                a.push(&service);
                let out = run(&project, &a, minutes(1))?;
                Ok(if out.trim().is_empty() {
                    format!("No log lines from `{service}`.")
                } else {
                    out
                })
            }
            "compose_config" => run(&project, &["config", "--no-env-resolution"], minutes(1)),
            "restart" | "stop" | "start" => {
                let cfg = config()?;
                let service = service_arg(&cfg, false)?;
                let mut a = vec![name];
                if let Some(s) = &service {
                    a.push(s);
                }
                let out = run(&project, &a, minutes(10))?;
                let joined = if name == "stop" {
                    String::new()
                } else {
                    self.join(&pc, &cfg)
                };
                Ok(format!("{}\n{out}{joined}", done(name, service.as_deref())))
            }
            "up" | "build" => {
                let cfg = config()?;
                let mut services: Vec<String> = vec![];
                if name == "build" {
                    services.extend(service_arg(&cfg, true)?);
                } else if let Some(list) = args["services"].as_array() {
                    for s in list.iter().filter_map(Value::as_str) {
                        if !compose::has_service(&cfg, s) {
                            return Err(format!(
                                "There is no service `{s}`. Services: {}",
                                cfg.services().join(", ")
                            ));
                        }
                        services.push(s.to_string());
                    }
                }
                let checked = compose::check(&cfg, dir);
                if pc.strict && !checked.risky.is_empty() {
                    return Err(format!(
                        "PromptScope will not run this compose configuration: it gives containers power over this computer, and the user has PromptScope refuse that.\n- {}\nRemove these settings from the compose file, or ask the user to turn off \"Refuse risky settings\".",
                        checked.risky.join("\n- ")
                    ));
                }
                if pc.approved.as_deref() != Some(cfg.hash().as_str()) {
                    return Err("Waiting for approval: the compose configuration is new or changed since the user approved it. Ask the user to review and approve it in PromptScope (Sandbox → Project containers), then try again.".into());
                }
                // Run exactly what was checked: the resolved configuration, not the files,
                // which may change in between.
                let resolved = resolved_file(dir, &cfg).map_err(|e| format!("{e:#}"))?;
                // Services keep their `profiles` in it, so the same ones are turned on.
                let pinned = Project {
                    dir: dir.clone(),
                    files: vec![resolved],
                    profiles: pc.profiles.clone(),
                };
                let mut out = String::new();
                let refs: Vec<&str> = services.iter().map(String::as_str).collect();
                if name == "build" {
                    let mut a = vec!["--progress", "quiet", "build"];
                    a.extend(&refs);
                    out.push_str(&run(&pinned, &a, minutes(60))?);
                    out.push('\n');
                }
                let mut a = vec!["up", "-d", "--quiet-pull"];
                a.extend(&refs);
                out.push_str(&run(&pinned, &a, minutes(60))?);
                let joined = self.join(&pc, &cfg);
                Ok(format!(
                    "{}\n{out}\n{joined}",
                    done(
                        name,
                        services
                            .first()
                            .map(String::as_str)
                            .filter(|_| services.len() == 1)
                    )
                ))
            }
            "down" => {
                if let Ok(cfg) = project.config() {
                    compose::leave_networks(&cfg);
                }
                let out = run(&project, &["down"], minutes(10))?;
                Ok(format!("The stack is down (volumes kept).\n{out}"))
            }
            "exec" => {
                let cfg = config()?;
                let service = service_arg(&cfg, true)?.unwrap_or_default();
                if !pc.exec_services.iter().any(|s| s == &service) {
                    return Err(format!(
                        "Running commands in `{service}` is not allowed. The user can allow it in PromptScope (Sandbox → Project containers → Allow commands)."
                    ));
                }
                let command = args["command"].as_str().unwrap_or("").to_string();
                if command.trim().is_empty() {
                    return Err("Give a command to run.".into());
                }
                let secs = args["timeout_seconds"]
                    .as_u64()
                    .unwrap_or(600)
                    .clamp(1, 3600);
                let ran = project
                    .run_whole(
                        &["exec", "-T", &service, "sh", "-c", &command],
                        Duration::from_secs(secs),
                    )
                    .map_err(|e| format!("{e:#}"))?;
                let out = crate::shorten::answer(&ran);
                if ran.ok {
                    Ok(if out.trim().is_empty() {
                        "(no output)".into()
                    } else {
                        out
                    })
                } else {
                    Err(format!("The command failed:\n{out}"))
                }
            }
            other => Err(format!("unknown tool {other}")),
        }
    }

    fn run_on_host(&self, at: &SandboxProject, pc: &ProjectContainers, args: &Value) -> ToolResult {
        use crate::host::{self, Answer};
        if pc.host_programs.is_empty() {
            return Err("The user allows no programs on their computer for this project. They can add some in PromptScope (Sandbox → Programs on this computer).".into());
        }
        let program = args["program"].as_str().unwrap_or("").trim();
        if program.is_empty() {
            return Err(format!(
                "Say which program. Allowed: {}.",
                host::names(&pc.host_programs)
            ));
        }
        let argv: Vec<String> = match &args["args"] {
            Value::Null => vec![],
            Value::Array(a) => a
                .iter()
                .map(|v| v.as_str().map(String::from))
                .collect::<Option<_>>()
                .ok_or("`args` must be a list of strings.")?,
            _ => return Err("`args` must be a list of strings, one argument per item.".into()),
        };
        let dir = &at.dir;
        let run = host::prepare(&pc.host_programs, at, program, &argv, args["cwd"].as_str())?;
        if run.needs_approval {
            match host::ask(dir, &run, Duration::from_secs(600)) {
                None => {
                    return Err(format!(
                        "`{}` needs the user's approval, and the PromptScope window that asks for it is not open. The user can open it, or let this program run without asking.",
                        run.command
                    ));
                }
                Some(Answer::Deny) => {
                    return Err(format!("The user did not allow `{}`.", run.command));
                }
                Some(Answer::Once | Answer::Always) => {}
            }
        }
        if args["background"].as_bool() == Some(true) {
            let id = host::start(&run, &self.log_dir)?;
            return Ok(format!(
                "Started `{}` in the background as job {id} on the user's computer. Read its output with host_output (job {id}, e.g. until `Local:`), stop it with host_stop. The ports it listens on are open to this sandbox while it runs, at http://host.docker.internal:<port>; host_output shows which.",
                run.command
            ));
        }
        let secs = args["timeout_seconds"]
            .as_u64()
            .unwrap_or(600)
            .clamp(1, 3600);
        let ran = host::run(&run, Duration::from_secs(secs))?;
        let out = crate::shorten::answer(&ran);
        let out = if out.trim().is_empty() {
            "(no output)".to_string()
        } else {
            out
        };
        if ran.ok {
            Ok(out)
        } else {
            Err(format!("`{}` failed:\n{out}", run.command))
        }
    }

    /// Join the stack's networks when the user allows it; a line for the agent.
    fn join(&self, pc: &ProjectContainers, cfg: &Config) -> String {
        if !pc.join_network {
            return "The sandbox is not on the stack's network (off in PromptScope): services are not reachable from here.".into();
        }
        match compose::join_networks(cfg) {
            Ok(nets) if nets.is_empty() => String::new(),
            Ok(_) => {
                let names = cfg.services();
                let example = names.first().map(String::as_str).unwrap_or("web");
                format!(
                    "The sandbox is on the stack's network: reach services by name, e.g. `{example}`."
                )
            }
            Err(e) => format!("Could not put the sandbox on the stack's network: {e:#}"),
        }
    }
}

/// The answer of `host_programs`.
fn host_programs(pc: &ProjectContainers) -> String {
    let mut out = if pc.host_programs.is_empty() {
        "No programs on the user's computer are allowed for this project. The user can add some in PromptScope (Sandbox → Programs on this computer).
".to_string()
    } else {
        let mut out = String::from(
            "Programs you may run on the user's computer with run_on_host, in the project folder:
",
        );
        for p in &pc.host_programs {
            out.push_str(&format!(
                "- {}: {}
",
                p.name,
                if p.ask {
                    "asks the user before each new command"
                } else {
                    "runs without asking"
                }
            ));
        }
        out
    };
    out.push_str(
        "\nA server you start with run_on_host (background) is open to this sandbox while it runs, at http://host.docker.internal:<port> (`localhost` here is this sandbox).\n",
    );
    let ports = pc.open_ports();
    if !ports.is_empty() {
        out.push_str(&format!(
            "Other ports the user opened, as http://host.docker.internal:<port>: {}.\n",
            crate::local::ports_text(&ports)
        ));
    }
    let sites = pc.named_sites();
    if !sites.is_empty() {
        out.push_str(&format!(
            "Sites on the user's computer you may open by their name, on http:// and https://: {}.\n",
            crate::local::sites_text(&sites)
        ));
    }
    out
}

/// The end of `host_programs`' answer: what the computer has, and the background runs.
fn computer() -> String {
    let mut out = format!("\n{}", crate::host::capacity());
    let jobs = crate::host::list_jobs();
    if jobs.starts_with("No ") {
        return out;
    }
    out.push_str(&format!("\nBackground runs:\n{jobs}\n"));
    out
}

fn done(tool: &str, service: Option<&str>) -> String {
    let what = match service {
        Some(s) => format!("`{s}`"),
        None => "the stack".to_string(),
    };
    match tool {
        "restart" => format!("Restarted {what}."),
        "stop" => format!("Stopped {what}."),
        "start" => format!("Started {what}."),
        "build" => format!("Rebuilt and recreated {what}."),
        _ => format!("Started {what}."),
    }
}

fn run(project: &Project, args: &[&str], timeout: Duration) -> ToolResult {
    let (ok, out) = project.run(args, timeout).map_err(|e| format!("{e:#}"))?;
    if ok {
        Ok(out)
    } else {
        Err(format!("docker compose {} failed:\n{out}", args[0]))
    }
}

/// Write the checked configuration to a file that `up` and `build` then use.
fn resolved_file(dir: &Path, cfg: &Config) -> anyhow::Result<PathBuf> {
    let key = crate::sandbox::fnv(&compose::key(dir));
    let f = crate::settings::data_dir()
        .join("approved-compose")
        .join(format!("{key:016x}.run.json"));
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&f, serde_json::to_string_pretty(&cfg.value)?)?;
    Ok(f)
}

/// A `run_on_host` call as a command line: `yarn run build (in web)`.
fn command_line(args: &Value) -> String {
    let mut parts = vec![args["program"].as_str().unwrap_or("?").to_string()];
    if let Some(a) = args["args"].as_array() {
        parts.extend(a.iter().map(|v| v.as_str().unwrap_or("?").to_string()));
    }
    let mut line: String = parts.join(" ").chars().take(160).collect();
    if let Some(c) = args["cwd"].as_str().filter(|c| !c.trim().is_empty()) {
        line.push_str(&format!(" (in {c})"));
    }
    if args["background"].as_bool() == Some(true) {
        line.push_str(" (background)");
    }
    line
}

pub(crate) fn describe_args(args: &Value) -> String {
    let Some(m) = args.as_object() else {
        return String::new();
    };
    m.iter()
        .map(|(k, v)| {
            let v = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let v: String = v.chars().take(80).collect();
            format!("{k}={v}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Show a tool call in PromptScope and keep it in the log folder's `CALLS_FILE`.
pub(crate) fn record_call(
    log_dir: &Path,
    sink: &EventSink,
    tool: &str,
    args: String,
    project: Option<&Path>,
    result: &ToolResult,
) {
    let (ok, text) = match result {
        Ok(t) => (true, t),
        Err(e) => (false, e),
    };
    let first = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let call = Call {
        at: Utc::now(),
        tool: tool.to_string(),
        args,
        project: project.map(|p| p.display().to_string()),
        ok,
        result: first.chars().take(200).collect(),
    };
    if let Ok(line) = serde_json::to_string(&call) {
        use std::io::Write;
        let _ = std::fs::create_dir_all(log_dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_dir.join(CALLS_FILE))
        {
            let _ = writeln!(f, "{line}");
        }
    }
    sink(ProxyEvent::ToolCall(call));
}

pub(crate) fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub(crate) fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

pub(crate) fn json_response(status: StatusCode, v: &Value) -> Response<Body> {
    let mut r = Response::new(Body::from(v.to_string()));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn server(
        pc: ProjectContainers,
        dir: PathBuf,
    ) -> (Arc<Server>, Arc<Mutex<Vec<ProxyEvent>>>, tempfile::TempDir) {
        let events = Arc::new(Mutex::new(vec![]));
        let e = events.clone();
        let logs = tempfile::tempdir().unwrap();
        let s = Server::new(
            Setup {
                projects: vec![SandboxProject::only(dir)],
                load: Arc::new(move |_| pc.clone()),
            },
            Arc::new(move |ev| e.lock().unwrap().push(ev)),
            logs.path().to_path_buf(),
        );
        (s, events, logs)
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn initialize_and_list_tools() {
        let (s, _, _) = server(ProjectContainers::default(), PathBuf::from("."));
        let rt = rt();
        let r = rt.block_on(s.clone().message(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}))).unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        let r = rt.block_on(s.clone().message(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "1999-01-01"}}))).unwrap();
        assert_eq!(r["result"]["protocolVersion"], PROTOCOLS[1]);
        assert!(
            rt.block_on(
                s.clone()
                    .message(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            )
            .is_none()
        );
        let r = rt
            .block_on(
                s.clone()
                    .message(json!({"jsonrpc": "2.0", "id": "a", "method": "tools/list"})),
            )
            .unwrap();
        let names: Vec<&str> = r["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(
            names.contains(&"containers_status")
                && names.contains(&"exec")
                && names.contains(&"up")
                && names.contains(&"run_on_host")
                && names.contains(&"host_programs")
                && names.contains(&"host_output")
                && names.contains(&"host_stop")
        );
        let r = rt
            .block_on(s.message(json!({"jsonrpc": "2.0", "id": 2, "method": "nope"})))
            .unwrap();
        assert_eq!(r["error"]["code"], -32601);
    }

    #[test]
    fn calls_are_refused_while_turned_off_and_are_logged() {
        let (s, events, logs) = server(ProjectContainers::default(), PathBuf::from("."));
        let r = rt().block_on(s.message(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "containers_status", "arguments": {}}}))).unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("turned off")
        );
        assert!(
            matches!(&events.lock().unwrap()[0], ProxyEvent::ToolCall(c) if !c.ok && c.tool == "containers_status")
        );
        assert_eq!(list_calls(logs.path()).len(), 1);
    }

    fn echo_program(ask: bool) -> (crate::compose::HostProgram, Vec<&'static str>) {
        let (path, args) = if cfg!(windows) {
            ("cmd.exe", vec!["/c", "echo", "hello from the host"])
        } else {
            ("sh", vec!["-c", "echo hello from the host"])
        };
        (
            crate::compose::HostProgram {
                name: "shell".into(),
                path: PathBuf::from(path),
                ask,
                allowed: vec![],
            },
            args,
        )
    }

    #[test]
    fn host_programs_run_without_the_containers() {
        let dir = tempfile::tempdir().unwrap();
        let (prog, args) = echo_program(false);
        let pc = ProjectContainers {
            host_programs: vec![prog],
            ..Default::default()
        };
        let (s, events, _) = server(pc, dir.path().to_path_buf());
        let list = s.call("host_programs", &json!({})).unwrap();
        assert!(list.contains("shell: runs without asking"), "{list}");
        assert!(list.contains("CPU cores"), "{list}");
        let out = s
            .call("run_on_host", &json!({"program": "shell", "args": args}))
            .unwrap();
        assert!(out.contains("hello from the host"), "{out}");
        let e = s
            .call("run_on_host", &json!({"program": "bash", "args": []}))
            .unwrap_err();
        assert!(e.contains("Allowed: shell"), "{e}");
        let e = s
            .call(
                "run_on_host",
                &json!({"program": "shell", "args": "rm -rf /"}),
            )
            .unwrap_err();
        assert!(e.contains("list of strings"), "{e}");
        // Through tools/call it is logged as a command line.
        rt().block_on(s.message(json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "run_on_host", "arguments": {"program": "shell", "args": args}}})));
        let ev = events.lock().unwrap();
        let ProxyEvent::ToolCall(c) = ev.last().unwrap() else {
            panic!("no tool call event")
        };
        assert!(
            c.text().starts_with("agent → this computer: shell "),
            "{}",
            c.text()
        );
    }

    /// Two projects: `shop` allows a program, `client` allows nothing.
    fn two_projects() -> (Arc<Server>, Vec<&'static str>, [tempfile::TempDir; 3]) {
        let dirs = [(); 3].map(|_| tempfile::tempdir().unwrap());
        let (prog, args) = echo_program(false);
        let shop = dirs[0].path().to_path_buf();
        let project = |i: usize, slug: &str, path: &str| SandboxProject {
            dir: dirs[i].path().to_path_buf(),
            slug: slug.into(),
            path: path.into(),
        };
        let setup = Setup {
            projects: vec![
                project(0, "shop", "/workspace"),
                project(1, "client", "/workspaces/client"),
            ],
            load: Arc::new(move |d| {
                let mut pc = ProjectContainers::default();
                if d == shop {
                    pc.host_programs = vec![prog.clone()];
                    pc.host_ports = vec![5000];
                }
                pc.browser = true;
                pc.host_sites = vec![
                    if d == shop {
                        "shop.test"
                    } else {
                        "client.test"
                    }
                    .into(),
                ];
                pc
            }),
        };
        let s = Server::new(setup, Arc::new(|_| {}), dirs[2].path().to_path_buf());
        (s, args, dirs)
    }

    #[test]
    fn with_two_projects_a_call_says_which_and_each_has_its_own_permissions() {
        let (s, args, dirs) = two_projects();
        let run = |extra: Value| {
            let mut a = json!({"program": "shell", "args": args});
            for (k, v) in extra.as_object().unwrap() {
                a[k] = v.clone();
            }
            s.call("run_on_host", &a)
        };
        let e = run(json!({})).unwrap_err();
        assert!(
            e.contains("Say which one") && e.contains("client (/workspaces/client)"),
            "{e}"
        );
        assert!(run(json!({"project": "shop"})).unwrap().contains("hello"));
        assert!(run(json!({"cwd": "/workspace"})).unwrap().contains("hello"));
        // What one project allows, the other does not.
        for other in [
            json!({"project": "client"}),
            json!({"cwd": "/workspaces/client"}),
        ] {
            let e = run(other).unwrap_err();
            assert!(e.contains("allows no programs"), "{e}");
        }
        // Naming one project does not open the other's folder.
        assert!(run(json!({"project": "shop", "cwd": "/workspaces/client"})).is_err());
        assert!(
            run(json!({"project": "nope"}))
                .unwrap_err()
                .contains("There is no project")
        );
        let e = s.call("containers_status", &json!({})).unwrap_err();
        assert!(e.contains("Say which one"), "{e}");
        let list = s.call("host_programs", &json!({})).unwrap();
        assert!(
            list.contains("## Project shop") && list.contains("## Project client"),
            "{list}"
        );
        assert!(s.host_port_allowed(5000) && !s.host_port_allowed(5001));
        // The log says which project.
        rt().block_on(s.clone().call_in_time(
            "run_on_host".into(),
            json!({"program": "shell", "args": args, "project": "shop"}),
        ))
        .unwrap();
        let calls = list_calls(dirs[2].path());
        assert_eq!(calls[0].project, Some(dirs[0].path().display().to_string()));
    }

    #[test]
    fn a_long_call_in_one_project_does_not_hold_up_the_other() {
        let (s, args, _dirs) = two_projects();
        s.running.lock().unwrap().insert(
            "client".into(),
            Running {
                tool: "up".into(),
                args: String::new(),
                started: std::time::Instant::now(),
            },
        );
        let rt = rt();
        let call = |project: &str| {
            let a = json!({"program": "shell", "args": args, "project": project});
            rt.block_on(s.clone().call_in_time("run_on_host".into(), a))
        };
        assert!(call("shop").unwrap().contains("hello"));
        assert!(call("client").unwrap_err().contains("still running"));
        let all = s.job_status(&json!({})).unwrap();
        assert!(
            all.contains("Project shop: `run_on_host`") && all.contains("Project client: `up`"),
            "{all}"
        );
    }

    #[test]
    fn tools_ask_for_the_project_only_when_there_are_several() {
        let (s, _, _dirs) = two_projects();
        let find = |list: &Value, name: &str| {
            list.as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == name)
                .unwrap()["inputSchema"]
                .clone()
        };
        let two = tools(&s.setup.projects);
        assert_eq!(find(&two, "up")["required"], json!(["project"]));
        assert_eq!(
            find(&two, "exec")["required"],
            json!(["service", "command", "project"])
        );
        assert_eq!(
            find(&two, "up")["properties"]["project"]["enum"],
            json!(["shop", "client"])
        );
        assert!(find(&two, "host_output")["properties"]["project"].is_null());
        assert_eq!(tools(&s.setup.projects[..1]), tool_list());
    }

    #[test]
    fn a_page_belongs_to_the_project_that_lists_its_site() {
        let (s, _, _dirs) = two_projects();
        assert_eq!(
            s.setup.browser().host_sites,
            ["shop.test".into(), "client.test".into()]
        );
        let why = s.host_site_refusal("shop.test", 5199).unwrap();
        assert!(
            why.contains("port 5199 is not allowed for shop.test"),
            "{why}"
        );
        assert!(s.host_site_refusal("google.com", 443).is_none());
        let of = |url: &str| -> Vec<String> {
            s.setup
                .projects_of_page(url)
                .into_iter()
                .map(|p| p.slug)
                .collect()
        };
        assert_eq!(of("https://client.test/cart?x=1"), ["client"]);
        assert_eq!(of("http://shop.test/"), ["shop"]);
        assert!(of("https://example.org/").is_empty() && of("about:blank").is_empty());
    }

    #[test]
    fn a_denied_host_run_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (mut prog, args) = echo_program(true);
        prog.name = "denied-shell".into();
        let pc = ProjectContainers {
            host_programs: vec![prog],
            ..Default::default()
        };
        let (s, _, _) = server(pc, dir.path().to_path_buf());
        crate::host::set_watcher(|| {});
        let answerer = std::thread::spawn(|| {
            for _ in 0..500 {
                if let Some(r) = crate::host::pending()
                    .into_iter()
                    .find(|r| r.run.program == "denied-shell")
                {
                    crate::host::answer(r.id, crate::host::Answer::Deny);
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let e = s
            .call(
                "run_on_host",
                &json!({"program": "denied-shell", "args": args}),
            )
            .unwrap_err();
        answerer.join().unwrap();
        assert!(e.contains("did not allow"), "{e}");
    }

    #[test]
    fn a_missing_compose_file_is_explained() {
        let dir = tempfile::tempdir().unwrap();
        let pc = ProjectContainers {
            enabled: true,
            ..Default::default()
        };
        let (s, _, _) = server(pc, dir.path().to_path_buf());
        let e = s.call("containers_status", &json!({})).unwrap_err();
        assert!(e.contains("no compose file"), "{e}");
    }

    #[test]
    fn one_change_at_a_time_and_job_status_reports() {
        let (s, _, _) = server(ProjectContainers::default(), PathBuf::from("."));
        let slug = s.setup.projects[0].slug.clone();
        s.running.lock().unwrap().insert(
            slug.clone(),
            Running {
                tool: "up".into(),
                args: String::new(),
                started: std::time::Instant::now(),
            },
        );
        let rt = rt();
        let e = rt
            .block_on(s.clone().call_in_time("up".into(), json!({})))
            .unwrap_err();
        assert!(
            e.contains("still running") && e.contains("Do not start it again"),
            "{e}"
        );
        // Reading still works (here it fails only because the feature is off).
        let r = rt.block_on(
            s.clone()
                .call_in_time("containers_status".into(), json!({})),
        );
        assert!(r.unwrap_err().contains("turned off"));
        assert!(
            s.job_status(&json!({}))
                .unwrap()
                .contains("`up` is still running")
        );
        s.running.lock().unwrap().clear();
        s.finished.lock().unwrap().insert(
            slug,
            Finished {
                tool: "up".into(),
                args: String::new(),
                result: Ok("Started the stack.".into()),
                at: std::time::Instant::now(),
            },
        );
        let t = s.job_status(&json!({})).unwrap();
        assert!(
            t.contains("`up` finished") && t.contains("Started the stack."),
            "{t}"
        );
    }

    #[test]
    fn job_status_waits_for_the_running_call() {
        let (s, _, _) = server(ProjectContainers::default(), PathBuf::from("."));
        let slug = s.setup.projects[0].slug.clone();
        s.running.lock().unwrap().insert(
            slug.clone(),
            Running {
                tool: "up".into(),
                args: String::new(),
                started: std::time::Instant::now(),
            },
        );
        let rt = rt();
        // It gives up at the limit while the call still runs.
        rt.block_on(s.wait_for_job(&json!({}), Duration::from_millis(50)));
        assert!(s.job_status(&json!({})).unwrap().contains("still running"));
        let me = s.clone();
        let ends = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            me.finished.lock().unwrap().insert(
                slug.clone(),
                Finished {
                    tool: "up".into(),
                    args: String::new(),
                    result: Ok("Started the stack.".into()),
                    at: std::time::Instant::now(),
                },
            );
            me.running.lock().unwrap().remove(&slug);
        });
        let t = rt
            .block_on(s.clone().call_in_time("job_status".into(), json!({})))
            .unwrap();
        ends.join().unwrap();
        assert!(t.contains("Started the stack."), "{t}");
    }

    #[test]
    fn only_mcp_paths_are_taken() {
        let r = |uri: &str| Request::builder().uri(uri).body(()).unwrap();
        assert!(is_mcp_request(&r("/mcp")));
        assert!(is_mcp_request(&r("http://127.0.0.1:3128/mcp")));
        assert!(!is_mcp_request(&r("/mcpx")));
        assert!(!is_mcp_request(&r("http://example.com/mcp")));
        assert!(!is_mcp_request(&r("http://127.0.0.1:8080/mcp")));
    }

    #[test]
    fn http_answers_json_and_accepts_notifications() {
        let (s, _, _) = server(ProjectContainers::default(), PathBuf::from("."));
        let rt = rt();
        let req = Request::builder()
            .method("POST")
            .uri("/mcp")
            .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
            .unwrap();
        let r = rt.block_on(s.clone().handle(req));
        assert_eq!(r.status(), StatusCode::OK);
        let req = Request::builder()
            .method("POST")
            .uri("/mcp")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            ))
            .unwrap();
        assert_eq!(
            rt.block_on(s.clone().handle(req)).status(),
            StatusCode::ACCEPTED
        );
        let req = Request::builder()
            .method("GET")
            .uri("/mcp")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            rt.block_on(s.handle(req)).status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
}
