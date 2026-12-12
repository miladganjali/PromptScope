use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use promptscope::agents::Upstream;
use promptscope::proxy::{ProxyConfig, ProxyEvent, ProxyHandle, install_crypto, start};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(String, HeaderMap, String)>>>);

/// A fake provider: streams SSE for /v1/messages, plain JSON for everything else.
async fn fake_upstream(seen: Seen) -> u16 {
    let app = Router::new().fallback(move |req: Request| {
        let seen = seen.clone();
        async move {
            let uri = req.uri().to_string();
            let headers = req.headers().clone();
            let body = String::from_utf8(axum::body::to_bytes(req.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap();
            seen.0.lock().unwrap().push((uri.clone(), headers, body));
            if uri.starts_with("/v1/messages") && !uri.contains("count_tokens") {
                let sse = concat!(
                    "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7,\"cache_creation_input_tokens\":100,\"cache_read_input_tokens\":2000,\"output_tokens\":1}}}\n\n",
                    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"pong\"}}\n\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":42}}\n\n"
                );
                Response::builder().header("content-type", "text/event-stream").body(Body::from(sse)).unwrap()
            } else {
                ([("content-type", "application/json")], "{\"ok\":true}").into_response()
            }
        }
    });
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    port
}

type Events = Arc<Mutex<Vec<ProxyEvent>>>;

async fn start_proxy(
    upstream: Upstream,
    company_proxy: Option<String>,
    dir: &Path,
) -> (ProxyHandle, Events) {
    let events: Events = Arc::default();
    let e = events.clone();
    let cfg = ProxyConfig {
        upstream,
        agent: "claude-code".into(),
        log_dir: dir.to_path_buf(),
        company_proxy,
        port: 0,
        project: Some(dir.join("my-project")),
    };
    let h = start(cfg, Arc::new(move |ev| e.lock().unwrap().push(ev)))
        .await
        .unwrap();
    (h, events)
}

fn client() -> reqwest::Client {
    install_crypto();
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn local(port: u16) -> Upstream {
    Upstream {
        https: false,
        host: "127.0.0.1".into(),
        port,
    }
}

async fn wait_for_files(dir: &Path, n: usize) -> Vec<String> {
    for _ in 0..100 {
        let files: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            // The usage index lives next to the captures.
            .filter(|f| !f.starts_with(promptscope::usage_index::FILE))
            .collect();
        if files.len() >= n {
            let mut files = files;
            files.sort();
            return files;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {n} files");
}

#[tokio::test]
async fn forwards_verbatim_and_streams_back() {
    let seen = Seen::default();
    let up = fake_upstream(seen.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, _) = start_proxy(local(up), None, dir.path()).await;
    let res = client()
        .post(format!("http://{}/v1/messages?beta=true", h.addr))
        .header("x-api-key", "sk-live-secret")
        .header("accept-encoding", "gzip")
        .body(r#"{"model":"m","messages":[{"role":"user","content":"ping"}]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.text().await.unwrap().contains("pong"));
    let seen = seen.0.lock().unwrap();
    assert_eq!(seen[0].0, "/v1/messages?beta=true");
    assert_eq!(seen[0].1.get("x-api-key").unwrap(), "sk-live-secret");
    assert!(seen[0].1.get("accept-encoding").is_none());
    assert!(seen[0].2.contains("\"ping\""));
}

#[tokio::test]
async fn writes_capture_files_without_secrets() {
    let up = fake_upstream(Seen::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, events) = start_proxy(local(up), None, dir.path()).await;
    let res = client()
        .post(format!("http://{}/v1/messages", h.addr))
        .header("x-api-key", "sk-live-secret")
        .body(r#"{"model":"m","system":"SYS","messages":[{"role":"user","content":"ping"}]}"#)
        .send()
        .await
        .unwrap();
    res.text().await.unwrap();
    let files = wait_for_files(dir.path(), 4).await;
    let exts: Vec<String> = files
        .iter()
        .map(|f| f.split_once("_claude-code").unwrap().1.to_string())
        .collect();
    assert_eq!(exts, [".md", ".meta.json", ".request.txt", ".response.txt"]);
    let all: String = files
        .iter()
        .map(|f| std::fs::read_to_string(dir.path().join(f)).unwrap())
        .collect();
    assert!(!all.contains("sk-live-secret"));
    let md = std::fs::read_to_string(dir.path().join(&files[0])).unwrap();
    assert!(md.contains("SYS") && md.contains("pong"));
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ProxyEvent::Captured(m) if m.model.as_deref() == Some("m")))
    );
    // The project and the usage go into the meta, for the usage totals.
    let meta_file = files.iter().find(|f| f.ends_with(".meta.json")).unwrap();
    let meta: promptscope::capture::Meta =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join(meta_file)).unwrap())
            .unwrap();
    assert_eq!(
        meta.project,
        Some(dir.path().join("my-project").display().to_string())
    );
    let t = promptscope::usage::tokens(meta.usage.as_ref().unwrap());
    assert_eq!(
        (t.input, t.cache_write, t.cache_read, t.output),
        (7, 100, 2000, 42)
    );
    // And the call is in the usage index with the same tokens.
    let calls = promptscope::usage_index::calls(dir.path(), None).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].tokens, t);
}

#[tokio::test]
async fn housekeeping_is_forwarded_not_logged() {
    let seen = Seen::default();
    let up = fake_upstream(seen.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, events) = start_proxy(local(up), None, dir.path()).await;
    let c = client();
    c.post(format!("http://{}/v1/messages/count_tokens", h.addr))
        .body("{}")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    c.get(format!("http://{}/v1/models", h.addr))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(seen.0.lock().unwrap().len(), 2);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ProxyEvent::Housekeeping { .. }))
            .count(),
        2
    );
}

#[tokio::test]
async fn refuses_websocket_upgrades() {
    let dir = tempfile::tempdir().unwrap();
    let (h, _) = start_proxy(local(1), None, dir.path()).await;
    let mut s = TcpStream::connect(h.addr).await.unwrap();
    s.write_all(b"GET /v1/responses HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n").await.unwrap();
    let mut buf = [0u8; 64];
    let n = s.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 426"));
}

#[tokio::test]
async fn returns_502_when_upstream_is_down() {
    let dir = tempfile::tempdir().unwrap();
    let (h, events) = start_proxy(local(1), None, dir.path()).await;
    let res = client()
        .post(format!("http://{}/v1/messages", h.addr))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ProxyEvent::UpstreamError { .. }))
    );
}

/// A fake company proxy: answers plain HTTP itself, refuses CONNECT tunnels with 403.
async fn fake_company_proxy(log: Arc<Mutex<Vec<String>>>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                log.lock().unwrap().push(head.clone());
                if head.starts_with("CONNECT") {
                    let _ = s
                        .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                        .await;
                } else {
                    let body = "{\"via\":\"corp\"}";
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
                }
            });
        }
    });
    port
}

#[tokio::test]
async fn goes_through_company_proxy_with_credentials() {
    let log = Arc::default();
    let corp = fake_company_proxy(Arc::clone(&log)).await;
    let dir = tempfile::tempdir().unwrap();
    let up = Upstream {
        https: false,
        host: "api.example.test".into(),
        port: 80,
    };
    let (h, _) = start_proxy(
        up,
        Some(format!("http://alice:s3cret@127.0.0.1:{corp}")),
        dir.path(),
    )
    .await;
    let res = client()
        .get(format!("http://{}/v1/models", h.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(res.text().await.unwrap(), "{\"via\":\"corp\"}");
    let head = log.lock().unwrap()[0].clone();
    assert!(
        head.starts_with("GET http://api.example.test/v1/models"),
        "{head}"
    );
    let lower = head.to_ascii_lowercase();
    assert!(
        lower.contains("proxy-authorization: basic ywxpy2u6cznjcmv0"),
        "{head}"
    );
}

#[tokio::test]
async fn tunnels_https_and_hides_proxy_password() {
    let log = Arc::default();
    let corp = fake_company_proxy(Arc::clone(&log)).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, events) = start_proxy(
        Upstream::https("api.anthropic.com"),
        Some(format!("http://alice:s3cret@127.0.0.1:{corp}")),
        dir.path(),
    )
    .await;
    let res = client()
        .post(format!("http://{}/v1/messages", h.addr))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    let body = res.text().await.unwrap();
    assert!(log.lock().unwrap()[0].starts_with("CONNECT api.anthropic.com:443"));
    let printed: String = events
        .lock()
        .unwrap()
        .iter()
        .map(|e| format!("{e:?}"))
        .collect();
    assert!(
        !body.contains("s3cret") && !printed.contains("s3cret"),
        "{body}\n{printed}"
    );
}

/// An agent launched with a named account reaches the proxy at `/@slug`: the prefix is not
/// sent on, and the capture and the usage index name the account. The header the sandbox
/// relay uses is not sent on either.
#[tokio::test]
async fn names_the_account_from_the_path_or_header_and_strips_it() {
    let seen = Seen::default();
    let up = fake_upstream(seen.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (h, _) = start_proxy(local(up), None, dir.path()).await;
    let body = r#"{"model":"m","messages":[{"role":"user","content":"ping"}]}"#;
    client()
        .post(format!("http://{}/@work/v1/messages?beta=true", h.addr))
        .body(body)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    wait_for_files(dir.path(), 4).await;
    client()
        .post(format!("http://{}/v1/messages", h.addr))
        .header("x-promptscope-account", "home")
        .body(body)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    wait_for_files(dir.path(), 8).await;
    {
        let seen = seen.0.lock().unwrap();
        assert_eq!(seen[0].0, "/v1/messages?beta=true");
        assert_eq!(seen[1].0, "/v1/messages");
        assert!(seen[1].1.get("x-promptscope-account").is_none());
    }
    let mut accounts: Vec<Option<String>> = promptscope::usage_index::calls(dir.path(), None)
        .unwrap()
        .into_iter()
        .map(|c| c.account)
        .collect();
    accounts.sort();
    assert_eq!(
        accounts,
        [Some("home".to_string()), Some("work".to_string())]
    );
    let metas = promptscope::capture::list_captures(dir.path());
    assert!(metas.iter().all(|m| !m.url.contains("/@")));
}
