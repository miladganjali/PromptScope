//! The sandbox firewall, tested against a real sandbox container: nothing leaves it except
//! through the relay and PromptScope, it cannot reach this computer's own services, and
//! when the company proxy or PromptScope is down, requests fail instead of going out
//! another way.
//!
//! Needs Docker and the sandbox base image, so it is ignored by default. Run it with
//!
//! ```text
//! cargo test --test sandbox_firewall -- --ignored
//! ```
//!
//! The image is this version's base image (pulled if it is not here yet), or the one named in
//! `PROMPTSCOPE_SANDBOX_IMAGE`. The test uses its own container name, so a running sandbox is
//! not touched.

use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::Request;
use promptscope::mitm::{Ca, InterceptConfig, InterceptHandle, new_token, start};
use promptscope::projects::SandboxProject;
use promptscope::sandbox::{SandboxKind, base_image, engine_gateway};
use tokio::net::TcpListener;

/// A port where nothing listens: a company proxy that is down.
const DEAD_PROXY: &str = "http://127.0.0.1:9";
const RELAY: &str = "http://127.0.0.1:3128";

fn docker(args: &[&str]) -> Output {
    Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("running docker (is Docker installed?)")
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
    .trim()
    .to_string()
}

/// Removes the test container however the test ends.
struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", &self.0]);
    }
}

impl Container {
    fn exec(&self, user: &str, cmd: &[&str]) -> Output {
        let mut args = vec!["exec", "-u", user, self.0.as_str()];
        args.extend_from_slice(cmd);
        docker(&args)
    }

    /// curl as the agent user, with no proxy from the environment. Returns curl's exit code
    /// and the HTTP status it got ("000" when it got none).
    fn curl(&self, extra: &[&str], url: &str) -> (i32, String) {
        let mut cmd = vec![
            "curl",
            "-s",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "--noproxy",
            "",
        ];
        cmd.extend_from_slice(extra);
        cmd.push(url);
        let out = self.exec("agent", &cmd);
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        )
    }
}

/// A web server on this computer that counts the requests that reach it.
async fn counting_server(addrs: &[std::net::IpAddr]) -> (u16, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = first.local_addr().unwrap().port();
    let mut listeners = vec![first];
    for ip in addrs {
        listeners.push(TcpListener::bind(SocketAddr::new(*ip, port)).await.unwrap());
    }
    for l in listeners {
        let h = hits.clone();
        let app = Router::new().fallback(move |_req: Request| {
            let h = h.clone();
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                "reached"
            }
        });
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    }
    (port, hits)
}

async fn start_promptscope(
    dir: &Path,
    port: u16,
    token: &str,
    company_proxy: Option<&str>,
    allow_own_addresses: bool,
) -> InterceptHandle {
    let own = allow_own_addresses;
    start_with_projects(dir, port, token, company_proxy, own, vec![]).await
}

async fn start_with_projects(
    dir: &Path,
    port: u16,
    token: &str,
    company_proxy: Option<&str>,
    allow_own_addresses: bool,
    projects: Vec<SandboxProject>,
) -> InterceptHandle {
    let cfg = InterceptConfig {
        also_listen: engine_gateway().into_iter().collect(),
        containers: None,
        plugins: None,
        projects,
        log_dir: dir.join("logs"),
        ca_dir: dir.to_path_buf(),
        company_proxy: company_proxy.map(str::to_string),
        port,
        token: token.to_string(),
        passthrough: vec![],
        allow_own_addresses,
        mic: None,
    };
    start(cfg, Arc::new(|_| {})).await.unwrap()
}

/// This version's base image of that kind: here already, downloaded, or built here from
/// `sandbox/base.Dockerfile` (a few minutes). `PROMPTSCOPE_SANDBOX_IMAGE` names another
/// image for the terminal kind.
fn sandbox_image(kind: SandboxKind) -> String {
    let image = match (kind, std::env::var("PROMPTSCOPE_SANDBOX_IMAGE")) {
        (SandboxKind::Terminal, Ok(i)) => i,
        _ => base_image(kind),
    };
    if docker(&["image", "inspect", &image]).status.success()
        || docker(&["pull", &image]).status.success()
    {
        return image;
    }
    let target = match kind {
        SandboxKind::Terminal => "terminal",
        SandboxKind::Desktop => "desktop",
    };
    let built = Command::new("docker")
        .args(["build", "--target", target, "-t", &image, "-"])
        .stdin(std::fs::File::open("sandbox/base.Dockerfile").expect("sandbox/base.Dockerfile"))
        .output()
        .expect("running docker build");
    assert!(
        built.status.success(),
        "sandbox image {image} is not here, could not be pulled, and did not build: {}",
        text(&built)
    );
    image
}

/// Starts the sandbox image the way PromptScope does (same entrypoint, firewall and relay),
/// under a test name, and waits until the relay answers.
async fn start_sandbox(image: &str, proxy_port: u16, token: &str, ca_pem: &str) -> Container {
    start_sandbox_with(image, proxy_port, token, ca_pem, &[]).await
}

/// `extra`: more arguments for `docker run`, such as the projects' folders.
async fn start_sandbox_with(
    image: &str,
    proxy_port: u16,
    token: &str,
    ca_pem: &str,
    extra: &[&str],
) -> Container {
    let name = format!(
        "promptscope-firewall-test-{}",
        token[..8].to_ascii_lowercase()
    );
    let _ = docker(&["rm", "-f", &name]);
    let port_env = format!("PS_PROXY_PORT={proxy_port}");
    let ca_env = format!("PS_CA_PEM={ca_pem}");
    let mut args = vec![
        "run",
        "-d",
        "--init",
        "--name",
        &name,
        "--cap-add",
        "NET_ADMIN",
    ];
    if engine_gateway().is_some() {
        args.extend(["--add-host", "host.docker.internal:host-gateway"]);
    }
    args.extend_from_slice(extra);
    args.extend(["-e", &port_env, "-e", &ca_env, image]);
    let run = docker(&args);
    assert!(run.status.success(), "docker run: {}", text(&run));
    let c = Container(name);

    // The token goes in as PromptScope hands it over: a root-only file.
    let mut child = Command::new("docker")
        .args([
            "exec", "-i", "-u", "root", &c.0, "sh", "-c",
            "umask 077; cat > /run/promptscope-token.tmp && mv /run/promptscope-token.tmp /run/promptscope-token",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(token.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success(), "handing over the token");

    // Wait for the firewall and the relay.
    for _ in 0..60 {
        let rules = text(&c.exec("root", &["iptables", "-S", "OUTPUT"]));
        let relay_up = c
            .exec("agent", &["bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/3128"])
            .status
            .success();
        // iptables prints the relay user as its number.
        if rules.contains("--uid-owner") && relay_up {
            return c;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let logs = docker(&["logs", &c.0]);
    panic!(
        "the sandbox did not start its firewall and relay:\n{}",
        text(&logs)
    );
}

// Several threads: the docker commands block, and PromptScope and the site must keep
// answering meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and the sandbox image; run with --ignored"]
async fn sandbox_traffic_only_leaves_through_promptscope() {
    let image = sandbox_image(SandboxKind::Terminal);
    let dir = tempfile::tempdir().unwrap();
    let token = new_token();
    let gateway: Vec<_> = engine_gateway().into_iter().collect();
    let (site_port, hits) = counting_server(&gateway).await;
    // The test's site runs on this computer, which PromptScope normally refuses (step 5),
    // so these first steps let it through.
    let ps = start_promptscope(dir.path(), 0, &token, None, true).await;
    let ps_port = ps.addr.port();
    let ca = Ca::load_or_create(dir.path()).unwrap();
    let c = start_sandbox(&image, ps_port, &token, &ca.cert_pem).await;

    // 1. The firewall blocks everything going out by default.
    let rules = text(&c.exec("root", &["iptables", "-S", "OUTPUT"]));
    assert!(rules.contains("-P OUTPUT DROP"), "IPv4 rules:\n{rules}");
    let accepts: Vec<&str> = rules
        .lines()
        .filter(|l| l.contains("-j ACCEPT") && !l.contains("-o lo") && !l.contains("ESTABLISHED"))
        .collect();
    assert_eq!(accepts.len(), 1, "only the relay may go out:\n{rules}");
    assert!(
        accepts[0].contains(&format!("--dport {ps_port}")) && accepts[0].contains("--uid-owner"),
        "the one open rule is the relay's, to PromptScope's port:\n{rules}"
    );

    // The address the sandbox reaches this computer at, from that rule: name lookups are
    // blocked too, so host.docker.internal cannot be looked up again.
    let host_ip = accepts[0]
        .split_whitespace()
        .skip_while(|w| *w != "-d")
        .nth(1)
        .and_then(|a| a.split('/').next())
        .expect("the relay rule names this computer's address")
        .to_string();
    let site_via_relay = format!("http://127.0.0.1:{site_port}/");
    let site_direct = format!("http://{host_ip}:{site_port}/");
    let rules6 = c.exec("root", &["ip6tables", "-S", "OUTPUT"]);
    if rules6.status.success() {
        assert!(
            text(&rules6).contains("-P OUTPUT DROP"),
            "IPv6 rules:\n{}",
            text(&rules6)
        );
    } else {
        eprintln!("note: ip6tables is not available here: {}", text(&rules6));
    }

    // 2. The agent cannot change the firewall.
    let changed = c.exec("agent", &["iptables", "-P", "OUTPUT", "ACCEPT"]);
    assert!(
        !changed.status.success(),
        "the agent user changed the firewall"
    );

    // 3. The normal path works: relay → PromptScope → the site.
    let (code, status) = c.curl(&["-m", "20", "-x", RELAY], &site_via_relay);
    assert_eq!(
        (code, status.as_str()),
        (0, "200"),
        "request through PromptScope"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 4. Going around the relay is blocked: to the site on this computer, to PromptScope
    //    itself, and to the internet.
    let (code, _) = c.curl(&["-m", "5"], &site_direct);
    assert_ne!(code, 0, "the agent reached this computer directly");
    let (code, _) = c.curl(&["-m", "5"], &format!("http://{host_ip}:{ps_port}/"));
    assert_ne!(code, 0, "the agent reached PromptScope without the relay");
    let (code, _) = c.curl(&["-m", "5"], "https://example.com/");
    assert_ne!(code, 0, "the agent reached the internet directly");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "a blocked request reached the site"
    );

    // 5. As PromptScope runs: this computer's own addresses are refused, by address and
    //    by name.
    ps.stop().await;
    let ps = start_promptscope(dir.path(), ps_port, &token, None, false).await;
    for url in [
        site_via_relay.clone(),
        format!("http://localhost:{site_port}/"),
    ] {
        let (_, status) = c.curl(&["-m", "20", "-x", RELAY], &url);
        assert_eq!(status, "403", "{url} through PromptScope");
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "the sandbox reached a service on this computer"
    );

    // 6. Company proxy down: PromptScope fails the request and does not go direct. (The
    //    site is let through again, so the dead proxy is what stops it.)
    ps.stop().await;
    let ps = start_promptscope(dir.path(), ps_port, &token, Some(DEAD_PROXY), true).await;
    let (_, status) = c.curl(&["-m", "20", "-x", RELAY], &site_via_relay);
    assert_ne!(
        status, "200",
        "a request went out with the company proxy down"
    );
    let (_, status) = c.curl(&["-m", "20", "-x", RELAY], "https://example.com/");
    assert_ne!(
        status, "200",
        "an internet request went out with the company proxy down"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "the site was reached with the proxy down"
    );

    // 7. PromptScope closed: the sandbox has no way out at all.
    ps.stop().await;
    let (_, status) = c.curl(&["-m", "10", "-x", RELAY], &site_via_relay);
    assert_ne!(status, "200", "a request went out with PromptScope closed");
    let (code, _) = c.curl(&["-m", "5"], &site_direct);
    assert_ne!(
        code, 0,
        "the agent reached this computer with PromptScope closed"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "the site was reached with PromptScope closed"
    );
}

/// Two projects in one sandbox: a terminal opened for each starts in that project's folder,
/// and its model calls are recorded under that project (and the account it was opened with),
/// whatever the agent itself says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and the sandbox image; run with --ignored"]
async fn terminals_of_two_projects_are_told_apart() {
    let image = sandbox_image(SandboxKind::Terminal);
    let dir = tempfile::tempdir().unwrap();
    let token = new_token();
    let project = |slug: &str| {
        let folder = dir.path().join(slug);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("name.txt"), slug).unwrap();
        SandboxProject {
            dir: folder,
            slug: slug.into(),
            path: format!("/workspaces/{slug}"),
        }
    };
    let projects = vec![project("client"), project("my-app")];
    let (site_port, _) = counting_server(&[]).await;
    let ps = start_with_projects(dir.path(), 0, &token, None, true, projects.clone()).await;
    let ca = Ca::load_or_create(dir.path()).unwrap();
    let mounts: Vec<String> = projects
        .iter()
        .map(|p| format!("type=bind,source={},target={}", p.dir.display(), p.path))
        .collect();
    let extra = [
        "--mount",
        &mounts[0],
        "--mount",
        &mounts[1],
        "-e",
        "PS_FIRST_PROJECT=/workspaces/client",
    ];
    let c = start_sandbox_with(&image, ps.addr.port(), &token, &ca.cert_pem, &extra).await;

    // No project is at /workspace: the name leads to the first one.
    let first = text(&c.exec("agent", &["cat", "/workspace/name.txt"]));
    assert_eq!(first, "client");

    // Open a terminal as PromptScope does, and type into it. The header is an agent
    // pretending to be in the other project: the relay must drop it.
    for (p, account) in [(&projects[0], ""), (&projects[1], "work")] {
        let (tag, acct) = (
            format!("PROMPTSCOPE_PROJECT={}", p.slug),
            format!("PROMPTSCOPE_ACCOUNT={account}"),
        );
        let opened = docker(&[
            "exec",
            "-d",
            "-t",
            "-u",
            "agent",
            "-e",
            &tag,
            "-e",
            &acct,
            "-w",
            &p.path,
            &c.0,
            "promptscope-shell",
        ]);
        assert!(opened.status.success(), "{}", text(&opened));
        let line = format!(
            "cp name.txt ~/seen-{slug}; curl -s --noproxy '' -H 'X-PromptScope-Project: other' \
             -d '{{\"model\":\"{slug}\",\"messages\":[]}}' http://127.0.0.1:{site_port}/v1/messages",
            slug = p.slug
        );
        // Type it in the terminal that is in this project's folder, once it is there.
        let send = format!(
            r#"for i in $(seq 40); do
                 for s in /tmp/tmux-$(id -u)/*; do
                   pane=$(tmux -S "$s" list-panes -a -F '#{{pane_id}} #{{pane_current_path}}' 2>/dev/null | grep ' {}$' | cut -d' ' -f1)
                   [ -n "$pane" ] && sleep 1 && exec tmux -S "$s" send-keys -t "$pane" "$0" Enter
                 done; sleep 0.5
               done; echo "no terminal in {}"; exit 1"#,
            p.path, p.path
        );
        let sent = c.exec("agent", &["bash", "-c", &send, &line]);
        assert!(sent.status.success(), "{}", text(&sent));
    }

    let mut calls = vec![];
    for _ in 0..60 {
        calls = promptscope::capture::list_captures(&dir.path().join("logs"));
        if calls.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(calls.len(), 2, "both terminals' calls are recorded");
    for (p, account) in [(&projects[0], None), (&projects[1], Some("work"))] {
        let m = calls
            .iter()
            .find(|m| m.model.as_deref() == Some(&p.slug))
            .unwrap();
        assert_eq!(m.project, Some(p.dir.display().to_string()));
        assert_eq!(m.account.as_deref(), account);
        let seen = text(&c.exec("agent", &["sh", "-c", "cat ~/seen-$0", &p.slug]));
        assert_eq!(seen, p.slug, "the terminal is in its project's folder");
    }
    ps.stop().await;
}

/// The desktop's VNC server asks for a password (new for each start), so a web page that
/// connects to it from the user's browser cannot open the desktop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and the desktop sandbox image; run with --ignored"]
async fn desktop_needs_its_password() {
    let image = sandbox_image(SandboxKind::Desktop);
    let dir = tempfile::tempdir().unwrap();
    let token = new_token();
    let ps = start_promptscope(dir.path(), 0, &token, None, false).await;
    let ca = Ca::load_or_create(dir.path()).unwrap();
    let c = start_sandbox(&image, ps.addr.port(), &token, &ca.cert_pem).await;

    // The password PromptScope puts in the link: root's only.
    let mut password = String::new();
    for _ in 0..40 {
        password = text(&c.exec("root", &["cat", "/run/promptscope-vnc-password"]));
        if password.len() == 8 && !password.contains(' ') {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(password.len(), 8, "no VNC password: {password}");
    let as_agent = c.exec("agent", &["cat", "/run/promptscope-vnc-password"]);
    assert!(
        !as_agent.status.success(),
        "the agent user can read the password file"
    );

    // Ask the VNC server which kinds of login it offers: 2 is a password, 1 is none.
    let ask = r#"
import socket, sys, time
for _ in range(40):
    try:
        s = socket.create_connection(("127.0.0.1", 5900), 2)
        break
    except OSError:
        time.sleep(0.5)
else:
    sys.exit("the VNC server did not start")
version = s.recv(12)
s.sendall(version)
n = s.recv(1)[0]
print(" ".join(str(b) for b in s.recv(n)))
"#;
    let offered = text(&c.exec("agent", &["python3", "-c", ask]));
    let kinds: Vec<&str> = offered.split_whitespace().collect();
    assert!(
        kinds.contains(&"2"),
        "VNC offers no password login: {offered}"
    );
    assert!(
        !kinds.contains(&"1"),
        "VNC lets anyone in without a password: {offered}"
    );
    ps.stop().await;
}
