//! Plugin MCP servers run on this computer and are reached through the intercept proxy at
//! `/plugins/<plugin>/<server>/mcp`, as agents in the sandbox reach them through the relay.
//! A small Python MCP server stands in for a real one (skipped where there is no Python).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use promptscope::mitm::{InterceptConfig, InterceptHandle, PROXY_USER, start};
use promptscope::plugins::{self, PluginEntry, Setup};
use promptscope::proxy::{ProxyEvent, install_crypto};
use serde_json::{Value, json};

/// Answers MCP over stdio. `initialize` says how many times it was asked, so the test sees
/// that the bridge asks once. `ask_user` asks the client for its roots first, which
/// PromptScope refuses; `crash` makes it exit; `helper` starts a process of its own and tells the
/// port it listens on.
const FAKE_SERVER: &str = r#"
import json, sys
inits = 0
def send(m):
    sys.stdout.write(json.dumps(m) + "\n")
    sys.stdout.flush()
print("starting (not JSON)", flush=True)
for line in sys.stdin:
    m = json.loads(line)
    method, mid = m.get("method"), m.get("id")
    if method == "initialize":
        inits += 1
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": "2025-06-18",
              "capabilities": {"tools": {}}, "serverInfo": {"name": "fake", "version": str(inits)}}})
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": mid, "result": {"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}})
    elif method == "tools/call":
        name, args = m["params"]["name"], m["params"].get("arguments", {})
        if name == "crash":
            sys.exit(1)
        if name == "helper":
            code = "import socket,time; s=socket.create_server(('127.0.0.1',0)); print(s.getsockname()[1],flush=True); time.sleep(60)"
            import subprocess
            p = subprocess.Popen([sys.executable, "-c", code], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE)
            text = p.stdout.readline().decode().strip()
        elif name == "ask_user":
            send({"jsonrpc": "2.0", "id": "s1", "method": "roots/list"})
            reply = json.loads(sys.stdin.readline())
            text = reply.get("error", {}).get("message", "no error")
        else:
            text = "echo " + args.get("text", "") + " token=" + __import__("os").environ.get("FAKE_TOKEN", "")
        send({"jsonrpc": "2.0", "id": mid, "result": {"content": [{"type": "text", "text": text}], "isError": False}})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "unknown"}})
"#;

fn python() -> Option<PathBuf> {
    ["python3", "python"].into_iter().find_map(|p| {
        let out = Command::new(p)
            .args(["-c", "import sys; print(sys.executable)"])
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
    })
}

/// A plugin "fake" with one server "main" running the fake server, installed in `root`.
fn install_fake(root: &Path, python: &Path) -> PluginEntry {
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("server.py"), FAKE_SERVER).unwrap();
    let manifest = json!({
        "name": "fake",
        "settings": [{"name": "TOKEN", "secret": true}],
        "mcpServers": {"main": {
            "command": python,
            "args": ["-u", "server.py"],
            "env": {"FAKE_TOKEN": "${TOKEN}"}
        }}
    });
    std::fs::write(
        src.join(plugins::MANIFEST),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let mut entries = vec![];
    let staged = plugins::fetch(&root.join("installed"), &src.to_string_lossy()).unwrap();
    plugins::install(&root.join("installed"), staged, &mut entries).unwrap();
    entries.remove(0)
}

type Events = Arc<Mutex<Vec<ProxyEvent>>>;

async fn start_with(
    dir: &Path,
    entries: Arc<Mutex<Vec<PluginEntry>>>,
    secret: Option<&'static str>,
) -> (InterceptHandle, Events) {
    let events: Events = Arc::default();
    let e = events.clone();
    let cfg = InterceptConfig {
        also_listen: vec![],
        containers: None,
        plugins: Some(Setup {
            root: dir.join("installed"),
            load: Arc::new(move || entries.lock().unwrap().clone()),
            secret: Arc::new(move |p, k| {
                (p == "fake" && k == "TOKEN")
                    .then(|| secret.map(String::from))
                    .flatten()
            }),
        }),
        projects: vec![],
        log_dir: dir.join("logs"),
        ca_dir: dir.to_path_buf(),
        company_proxy: None,
        port: 0,
        token: "tok123".into(),
        passthrough: vec![],
        allow_own_addresses: true,
        mic: None,
    };
    let h = start(cfg, Arc::new(move |ev| e.lock().unwrap().push(ev)))
        .await
        .unwrap();
    (h, events)
}

struct Agent {
    client: reqwest::Client,
}

impl Agent {
    fn new(h: &InterceptHandle) -> Self {
        install_crypto();
        let proxy = format!("http://{PROXY_USER}:tok123@{}", h.addr);
        Self {
            client: reqwest::Client::builder()
                .proxy(reqwest::Proxy::all(proxy).unwrap())
                .build()
                .unwrap(),
        }
    }

    async fn rpc(&self, path: &str, msg: Value) -> (u16, Value) {
        let res = self
            .client
            .post(format!("http://127.0.0.1:3128{path}"))
            .header("content-type", "application/json")
            .body(msg.to_string())
            .send()
            .await
            .unwrap();
        let status = res.status().as_u16();
        let text = res.text().await.unwrap();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn call(&self, id: i64, tool: &str, args: Value) -> Value {
        self.rpc(
            "/plugins/fake/main/mcp",
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                   "params": {"name": tool, "arguments": args}}),
        )
        .await
        .1
    }
}

fn text(v: &Value) -> String {
    v["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_use_a_plugin_server_on_this_computer() {
    let Some(python) = python() else { return };
    let dir = tempfile::tempdir().unwrap();
    let entry = install_fake(dir.path(), &python);
    let entries = Arc::new(Mutex::new(vec![entry]));
    let (h, events) = start_with(dir.path(), entries.clone(), Some("s3cret")).await;
    let a = Agent::new(&h);
    let b = Agent::new(&h);
    let path = "/plugins/fake/main/mcp";

    // Two agents start sessions; the server is asked to initialize only once.
    for agent in [&a, &b] {
        let (status, v) = agent
            .rpc(
                path,
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                               "params": {"protocolVersion": "2025-06-18"}}),
            )
            .await;
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["id"], 1);
        assert_eq!(v["result"]["serverInfo"]["version"], "1", "{v}");
        let (status, _) = agent
            .rpc(
                path,
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            )
            .await;
        assert_eq!(status, 202);
    }
    let (_, v) = a
        .rpc(
            path,
            json!({"jsonrpc": "2.0", "id": "x", "method": "tools/list"}),
        )
        .await;
    assert_eq!(v["id"], "x");
    assert_eq!(v["result"]["tools"][0]["name"], "echo");

    // Both use the same id at the same time and each gets its own answer. The secret
    // reaches the server, on this computer.
    let (ra, rb) = tokio::join!(
        a.call(7, "echo", json!({"text": "from a"})),
        b.call(7, "echo", json!({"text": "from b"}))
    );
    assert_eq!((ra["id"].clone(), rb["id"].clone()), (json!(7), json!(7)));
    assert_eq!(text(&ra), "echo from a token=s3cret");
    assert_eq!(text(&rb), "echo from b token=s3cret");

    // The server's own requests are refused, and it carries on.
    let v = a.call(8, "ask_user", json!({})).await;
    assert_eq!(text(&v), "PromptScope does not support this request");

    // The calls show in PromptScope, as "plugin:tool".
    let calls: Vec<String> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            ProxyEvent::ToolCall(c) => Some(c.tool.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls.iter().filter(|t| *t == "fake:echo").count(),
        2,
        "{calls:?}"
    );
    assert!(
        promptscope::mcp::list_calls(&dir.path().join("logs"))
            .iter()
            .any(|c| c.tool == "fake:ask_user")
    );

    // A crash fails that call; the next call starts the server again.
    let v = a.call(9, "crash", json!({})).await;
    assert!(
        v["error"]["message"].as_str().unwrap().contains("stopped"),
        "{v}"
    );
    let v = a.call(10, "echo", json!({"text": "again"})).await;
    assert_eq!(text(&v), "echo again token=s3cret");

    // What the server started (as npx starts Node, and that Chrome) ends with it.
    let port: u16 = text(&a.call(11, "helper", json!({})).await)
        .parse()
        .unwrap();
    let helper_runs = || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();
    assert!(helper_runs());

    // Turned off in PromptScope: the agent is told why, with no tools.
    entries.lock().unwrap()[0].enabled = false;
    let (_, v) = a
        .rpc(
            path,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .await;
    assert_eq!(v["result"]["tools"], json!([]));
    let since = std::time::Instant::now();
    while helper_runs() && since.elapsed().as_secs() < 10 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!helper_runs(), "the server's helper still runs");
    let v = a.call(12, "echo", json!({})).await;
    assert_eq!(v["result"]["isError"], true);
    assert!(text(&v).contains("turned off"), "{v}");

    // Unknown plugins and servers are not found.
    let (status, _) = a
        .rpc(
            "/plugins/nope/main/mcp",
            json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
        )
        .await;
    assert_eq!(status, 404);
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plugin_that_is_not_ready_says_why() {
    let Some(python) = python() else { return };
    let dir = tempfile::tempdir().unwrap();
    let mut entry = install_fake(dir.path(), &python);
    // Its commands changed since they were approved.
    entry.approved = "something else".into();
    let entries = Arc::new(Mutex::new(vec![entry]));
    let (h, _) = start_with(dir.path(), entries.clone(), None).await;
    let a = Agent::new(&h);
    let path = "/plugins/fake/main/mcp";
    let (_, v) = a
        .rpc(
            path,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                          "params": {"protocolVersion": "2025-06-18"}}),
        )
        .await;
    let why = v["result"]["instructions"].as_str().unwrap();
    assert!(why.contains("approve"), "{why}");

    // Approved, but the secret is not set: the agent learns which setting is missing.
    let root = dir.path().join("installed");
    plugins::approve(&root, &mut entries.lock().unwrap()[0]).unwrap();
    let v = a.call(2, "echo", json!({})).await;
    assert!(text(&v).contains("needs these settings: TOKEN"), "{v}");
    h.stop().await;
}
