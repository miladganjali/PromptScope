//! The sandbox's intercept proxy: token check, plain-HTTP forwarding with capture, and
//! HTTPS decryption with the local CA.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::Response;
use promptscope::mitm::{Ca, InterceptConfig, InterceptHandle, PROXY_USER, start};
use promptscope::proxy::{ProxyEvent, install_crypto};
use tokio::net::TcpListener;

async fn fake_anthropic() -> u16 {
    let app = Router::new().fallback(|_req: Request| async {
        Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from(concat!(
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"pong\"}}\n\n"
            )))
            .unwrap()
    });
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    port
}

type Events = Arc<Mutex<Vec<ProxyEvent>>>;

async fn start_intercept(dir: &Path) -> (InterceptHandle, Events) {
    start_with_projects(dir, vec![]).await
}

async fn start_with_projects(
    dir: &Path,
    projects: Vec<promptscope::projects::SandboxProject>,
) -> (InterceptHandle, Events) {
    let events: Events = Arc::default();
    let e = events.clone();
    let cfg = InterceptConfig {
        also_listen: vec![],
        containers: None,
        plugins: None,
        projects,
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

fn client(proxy: &str, ca_pem: Option<&str>) -> reqwest::Client {
    install_crypto();
    let mut b = reqwest::Client::builder().proxy(reqwest::Proxy::all(proxy).unwrap());
    if let Some(pem) = ca_pem {
        b = b.tls_certs_only([reqwest::Certificate::from_pem(pem.as_bytes()).unwrap()]);
    }
    b.build().unwrap()
}

async fn wait_for_md(dir: &Path) -> String {
    for _ in 0..100 {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                if e.path().extension().is_some_and(|x| x == "md") {
                    return std::fs::read_to_string(e.path()).unwrap();
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no capture written");
}

#[tokio::test]
async fn refuses_clients_without_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let (h, _) = start_intercept(dir.path()).await;
    let res = client(&format!("http://{}", h.addr), None)
        .get("http://example.invalid/")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::PROXY_AUTHENTICATION_REQUIRED);
    let res = client(&format!("http://{PROXY_USER}:wrong@{}", h.addr), None)
        .get("http://example.invalid/")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::PROXY_AUTHENTICATION_REQUIRED);
}

#[tokio::test]
async fn captures_plain_http_model_calls_with_full_url() {
    let up = fake_anthropic().await;
    let dir = tempfile::tempdir().unwrap();
    let (h, events) = start_intercept(dir.path()).await;
    let res = client(&format!("http://{PROXY_USER}:tok123@{}", h.addr), None)
        .post(format!("http://127.0.0.1:{up}/v1/messages"))
        .header("x-api-key", "sk-live-secret")
        .body(r#"{"model":"m","messages":[{"role":"user","content":"ping"}]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.text().await.unwrap().contains("pong"));
    let md = wait_for_md(&dir.path().join("logs")).await;
    assert!(
        md.contains(&format!("http://127.0.0.1:{up}/v1/messages")),
        "{md}"
    );
    assert!(!md.contains("sk-live-secret") && !md.contains("tok123"));
    let captured = events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, ProxyEvent::Captured(m) if m.agent == "sandbox"));
    assert!(captured);
}

#[tokio::test]
async fn decrypts_https_with_the_local_ca() {
    let dir = tempfile::tempdir().unwrap();
    let (h, events) = start_intercept(dir.path()).await;
    let ca = Ca::load_or_create(dir.path()).unwrap();
    // Nothing listens on port 9 here, so a 502 written by PromptScope proves the TLS
    // handshake was made with a certificate from our CA that the client trusted.
    let res = client(
        &format!("http://{PROXY_USER}:tok123@{}", h.addr),
        Some(&ca.cert_pem),
    )
    .post("https://localhost:9/v1/messages")
    .body("{}")
    .send()
    .await
    .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    assert!(
        res.text()
            .await
            .unwrap()
            .contains("PromptScope could not reach localhost")
    );
    let printed = format!("{:?}", events.lock().unwrap());
    assert!(printed.contains("UpstreamError"), "{printed}");
}

#[tokio::test]
async fn also_listens_on_extra_addresses_and_still_wants_the_token() {
    // Stands in for Docker Engine's bridge gateway: another address on this machine.
    let extra: std::net::IpAddr = "127.0.0.2".parse().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = InterceptConfig {
        also_listen: vec![extra],
        containers: None,
        plugins: None,
        projects: vec![],
        log_dir: dir.path().join("logs"),
        ca_dir: dir.path().to_path_buf(),
        company_proxy: None,
        port: 0,
        token: "tok123".into(),
        passthrough: vec![],
        allow_own_addresses: true,
        mic: None,
    };
    let h = start(cfg, Arc::new(|_| {})).await.unwrap();
    let at = std::net::SocketAddr::new(extra, h.addr.port());
    let res = client(&format!("http://{at}"), None)
        .get("http://example.invalid/")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::PROXY_AUTHENTICATION_REQUIRED);
    let upstream = fake_anthropic().await;
    let res = client(&format!("http://{PROXY_USER}:tok123@{at}"), None)
        .post(format!("http://127.0.0.1:{upstream}/v1/messages"))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    h.stop().await;
}

/// As PromptScope runs it, the sandbox cannot reach this computer's own services by
/// `127.0.0.1`, `localhost` or `[::1]`, in plain HTTP or through a tunnel.
#[tokio::test]
async fn refuses_this_computers_own_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = InterceptConfig {
        also_listen: vec![],
        containers: None,
        plugins: None,
        projects: vec![],
        log_dir: dir.path().join("logs"),
        ca_dir: dir.path().to_path_buf(),
        company_proxy: None,
        port: 0,
        token: "tok123".into(),
        passthrough: vec!["localhost".into()],
        allow_own_addresses: false,
        mic: None,
    };
    let h = start(cfg, Arc::new(|_| {})).await.unwrap();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = hits.clone();
    let app = Router::new().fallback(move |_req: Request| {
        let counted = counted.clone();
        async move {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            "reached"
        }
    });
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    let proxy = format!("http://{PROXY_USER}:tok123@{}", h.addr);
    for url in [
        format!("http://127.0.0.1:{port}/"),
        format!("http://localhost:{port}/"),
        format!("http://[::1]:{port}/"),
        format!("http://0.0.0.0:{port}/"),
    ] {
        let res = client(&proxy, None).get(&url).send().await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{url}");
    }
    // A tunnel (CONNECT), decrypted or passed through, is refused the same way.
    for host in ["127.0.0.1", "localhost"] {
        let err = client(&proxy, None)
            .get(format!("https://{host}:{port}/"))
            .send()
            .await;
        assert!(err.is_err(), "https://{host}:{port} was not refused");
    }
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    h.stop().await;
}

/// The sandbox relay names the account in a header: the capture gets it, the provider
/// never sees it.
#[tokio::test]
async fn tags_sandbox_calls_with_the_relay_account_header() {
    let seen: Arc<Mutex<Vec<bool>>> = Arc::default();
    let s = seen.clone();
    let app = Router::new().fallback(move |req: Request| {
        let s = s.clone();
        async move {
            s.lock()
                .unwrap()
                .push(req.headers().contains_key("x-promptscope-account"));
            Response::builder()
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap()
        }
    });
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let (h, _) = start_intercept(dir.path()).await;
    let res = client(&format!("http://{PROXY_USER}:tok123@{}", h.addr), None)
        .post(format!("http://127.0.0.1:{up}/v1/messages"))
        .header("x-promptscope-account", "work")
        .body(r#"{"model":"m","messages":[{"role":"user","content":"ping"}]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    wait_for_md(&dir.path().join("logs")).await;
    assert_eq!(*seen.lock().unwrap(), [false]);
    let metas = promptscope::capture::list_captures(&dir.path().join("logs"));
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].account.as_deref(), Some("work"));
}

/// The relay names the project the same way. With several projects, a call that names none,
/// or an unknown one, is not put under a guess.
#[tokio::test]
async fn records_the_project_the_relay_names_and_keeps_it_from_the_provider() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let s = seen.clone();
    let app = Router::new().fallback(move |req: Request| {
        let s = s.clone();
        async move {
            s.lock()
                .unwrap()
                .extend(req.headers().keys().map(|k| k.to_string()));
            Response::builder()
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap()
        }
    });
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let project = |slug: &str, path: &str| promptscope::projects::SandboxProject {
        dir: format!("/code/{slug}").into(),
        slug: slug.into(),
        path: path.into(),
    };
    let shop = project("shop", "/workspace");
    let two = vec![shop.clone(), project("client", "/workspaces/client")];
    for (projects, tag, want) in [
        (two.clone(), Some("client"), Some("/code/client")),
        (two.clone(), Some("nope"), None),
        (two, None, None),
        (vec![shop], None, Some("/code/shop")),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (h, _) = start_with_projects(dir.path(), projects).await;
        let mut req = client(&format!("http://{PROXY_USER}:tok123@{}", h.addr), None)
            .post(format!("http://127.0.0.1:{up}/v1/messages"))
            .body(r#"{"model":"m","messages":[{"role":"user","content":"ping"}]}"#);
        if let Some(t) = tag {
            req = req.header("x-promptscope-project", t);
        }
        assert_eq!(req.send().await.unwrap().status(), 200);
        wait_for_md(&dir.path().join("logs")).await;
        let metas = promptscope::capture::list_captures(&dir.path().join("logs"));
        assert_eq!(metas[0].project.as_deref(), want, "{tag:?}");
    }
    let seen = seen.lock().unwrap();
    assert!(
        !seen.is_empty() && !seen.iter().any(|h| h.starts_with("x-promptscope")),
        "{seen:?}"
    );
}

/// `/@name` at the start of a path is an account only in the base URL of an agent on this
/// computer. Here it is the site's own path: npm's `/@openai/codex/…`, say.
#[tokio::test]
async fn passes_paths_that_start_with_an_at_sign_unchanged() {
    let app = Router::new().fallback(|req: Request| async move { req.uri().to_string() });
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let (h, _) = start_intercept(dir.path()).await;
    let path = "/@openai/codex/-/codex-1.0.0.tgz?x=1";
    let res = client(&format!("http://{PROXY_USER}:tok123@{}", h.addr), None)
        .get(format!("http://127.0.0.1:{port}{path}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.text().await.unwrap(), path);
}
