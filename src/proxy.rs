//! The proxy: forwards every request to the real upstream (optionally through a company
//! proxy), streams the response straight back to the agent, and writes a capture for each
//! real model call.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use tokio::sync::{mpsc, oneshot};
use tokio_stream::wrappers::ReceiverStream;

use crate::agents::Upstream;
use crate::capture::{Meta, write_capture};
use crate::net::redact_proxy_url;
use crate::projects::SandboxProject;
use crate::render::{Capture, decode, detect_format, parse_json};

pub const BURST_THRESHOLD: usize = 20;
pub const BURST_WINDOW: Duration = Duration::from_secs(2);

/// Hop-by-hop headers are about one connection, so they are not forwarded.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
];

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    pub upstream: Upstream,
    pub agent: String,
    pub log_dir: PathBuf,
    /// Company proxy URL (may include user:password), or None to connect directly.
    pub company_proxy: Option<String>,
    /// Port to listen on, on 127.0.0.1. 0 picks a free port.
    pub port: u16,
    /// The project folder, recorded with each capture for the usage totals.
    pub project: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub enum ProxyEvent {
    Captured(Meta),
    Housekeeping {
        at: DateTime<Utc>,
        method: String,
        path: String,
        status: u16,
    },
    UpstreamError {
        at: DateTime<Utc>,
        method: String,
        path: String,
        message: String,
    },
    BurstSuppressed {
        at: DateTime<Utc>,
        key: String,
    },
    WriteError {
        at: DateTime<Utc>,
        message: String,
    },
    /// An agent in the sandbox used a project-containers tool (`mcp.rs`).
    ToolCall(crate::mcp::Call),
    /// An agent in the sandbox finished or waits for the user (`notify.rs`).
    AgentNotice(crate::notify::Notice),
    /// The sandbox wanted, opened or closed this computer's microphone (`mic.rs`).
    Microphone(crate::mic::Event),
}

pub type EventSink = Arc<dyn Fn(ProxyEvent) + Send + Sync>;

/// Stops writing captures when the same call fails in a tight loop (requests are still forwarded).
pub struct BurstGuard {
    threshold: usize,
    window: Duration,
    seen: HashMap<String, Vec<Instant>>,
    warned: HashSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Burst {
    Ok,
    FirstSuppress,
    Suppress,
}

impl BurstGuard {
    pub fn new(threshold: usize, window: Duration) -> Self {
        Self {
            threshold,
            window,
            seen: HashMap::new(),
            warned: HashSet::new(),
        }
    }

    pub fn check(&mut self, key: &str, now: Instant) -> Burst {
        let times = self.seen.entry(key.to_string()).or_default();
        times.retain(|t| now.duration_since(*t) < self.window);
        times.push(now);
        if times.len() <= self.threshold {
            self.warned.remove(key);
            Burst::Ok
        } else if self.warned.insert(key.to_string()) {
            Burst::FirstSuppress
        } else {
            Burst::Suppress
        }
    }
}

/// Everything a forward needs, shared by the reverse proxy and the sandbox's intercept proxy.
pub(crate) struct Shared {
    agent: String,
    log_dir: PathBuf,
    /// The projects a request may be from; the only one is recorded with every capture.
    projects: Vec<SandboxProject>,
    client: reqwest::Client,
    sink: EventSink,
    guard: Mutex<BurstGuard>,
    /// Store `https://host/path` instead of just `/path` (the intercept proxy sees many hosts).
    full_url: bool,
}

impl Shared {
    pub(crate) fn new(
        agent: &str,
        log_dir: PathBuf,
        projects: Vec<SandboxProject>,
        company_proxy: Option<&str>,
        sink: EventSink,
        full_url: bool,
        block_own_addresses: bool,
    ) -> Result<Arc<Self>> {
        // With a company proxy the client only connects to the proxy (which may itself be
        // on this computer); the sandbox's targets are checked before forwarding instead.
        let client = if block_own_addresses && company_proxy.is_none() {
            build_client_with(None, Some(crate::egress::OwnAddressFilter))?
        } else {
            build_client(company_proxy)?
        };
        std::fs::create_dir_all(&log_dir)
            .with_context(|| format!("creating log folder {}", log_dir.display()))?;
        Ok(Arc::new(Self {
            agent: agent.to_string(),
            log_dir,
            projects,
            client,
            sink,
            guard: Mutex::new(BurstGuard::new(BURST_THRESHOLD, BURST_WINDOW)),
            full_url,
        }))
    }

    /// The project folder to record: the one the request names, else the only one.
    fn project(&self, named: Option<&str>) -> Option<PathBuf> {
        let p = match (named, self.projects.as_slice()) {
            (_, [one]) => Some(one),
            (Some(slug), all) => all.iter().find(|p| p.slug == slug),
            (None, _) => None,
        };
        p.map(|p| p.dir.clone())
    }
}

struct Reverse {
    shared: Arc<Shared>,
    upstream: Upstream,
}

pub struct ProxyHandle {
    pub addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl ProxyHandle {
    /// Stop listening. In-flight replies are cut off after a short grace period.
    pub async fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut self.task).await;
        self.task.abort();
    }
}

/// TLS crypto for the upstream connection. `ring` builds with just a C compiler on Windows
/// and Linux (aws-lc-rs would also need CMake); rustls marks it deprecated only because it
/// lacks post-quantum key exchange.
#[allow(deprecated)]
pub fn install_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub fn build_client(company_proxy: Option<&str>) -> Result<reqwest::Client> {
    build_client_with(company_proxy, None)
}

fn build_client_with(
    company_proxy: Option<&str>,
    resolver: Option<crate::egress::OwnAddressFilter>,
) -> Result<reqwest::Client> {
    install_crypto();
    let mut b = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    if let Some(r) = resolver {
        b = b.dns_resolver(r);
    }
    if let Some(p) = company_proxy {
        b = b.proxy(reqwest::Proxy::all(p).map_err(|e| {
            anyhow::anyhow!("invalid company proxy URL {}: {e}", redact_proxy_url(p))
        })?);
    }
    b.build().context("building HTTP client")
}

pub async fn start(cfg: ProxyConfig, sink: EventSink) -> Result<ProxyHandle> {
    let shared = Shared::new(
        &cfg.agent,
        cfg.log_dir.clone(),
        cfg.project
            .clone()
            .map(SandboxProject::only)
            .into_iter()
            .collect(),
        cfg.company_proxy.as_deref(),
        sink,
        false,
        false,
    )?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", cfg.port))
        .await
        .with_context(|| format!("port {} is busy or not allowed", cfg.port))?;
    let addr = listener.local_addr()?;
    let state = Arc::new(Reverse {
        shared,
        upstream: cfg.upstream,
    });
    let app = Router::new().fallback(handle).with_state(state);
    let (tx, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
    });
    Ok(ProxyHandle {
        addr,
        shutdown: Some(tx),
        task,
    })
}

fn error_chain(e: &dyn std::error::Error) -> String {
    let mut parts = vec![e.to_string()];
    let mut src = e.source();
    while let Some(s) = src {
        let t = s.to_string();
        if !parts.iter().any(|p| p.contains(&t)) {
            parts.push(t);
        }
        src = s.source();
    }
    redact_proxy_url(&parts.join(": "))
}

fn header_pairs(h: &HeaderMap) -> Vec<(String, String)> {
    h.iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                String::from_utf8_lossy(v.as_bytes()).to_string(),
            )
        })
        .collect()
}

/// A request from an agent on this computer. Its base URL may start with `/@slug`, the
/// account it runs as: that goes on as the account header. (Only here: in the sandbox's
/// requests `/@name` is the site's own path, such as an npm scope.)
async fn handle(State(st): State<Arc<Reverse>>, mut req: Request) -> Response {
    let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
    if let (Some(account), rest) = crate::accounts::split_path(path)
        && let (Ok(uri), Ok(value)) = (rest.parse(), HeaderValue::from_str(&account))
    {
        *req.uri_mut() = uri;
        req.headers_mut().insert(crate::accounts::HEADER, value);
    }
    forward(&st.shared, &st.upstream, req).await
}

/// Forward one request to `upstream`, stream the reply back and write a capture when it is a
/// model call.
pub(crate) async fn forward(st: &Arc<Shared>, upstream_at: &Upstream, req: Request) -> Response {
    let started_at = Utc::now();
    let t0 = Instant::now();
    let (parts, body) = req.into_parts();

    // Some agents try WebSockets first; refuse so they fall back to plain HTTP we can read.
    if parts.headers.contains_key(header::UPGRADE) {
        return (
            StatusCode::UPGRADE_REQUIRED,
            [(header::CONNECTION, "close")],
        )
            .into_response();
    }

    let mut parts = parts;
    let method = parts.method.to_string();
    let path_and_query = parts
        .uri
        .path_and_query()
        .map_or("/", |p| p.as_str())
        .to_string();
    // Which account, from `handle` or the sandbox's relay. The header is not sent on.
    let account = parts
        .headers
        .remove(crate::accounts::HEADER)
        .and_then(|v| v.to_str().ok().map(str::to_string))
        .filter(|s| crate::accounts::valid_slug(s));
    // Which project's terminal, from the sandbox's relay. Not sent on either.
    let project = parts.headers.remove(crate::projects::HEADER);
    let project = st.project(project.as_ref().and_then(|v| v.to_str().ok()));
    let request_body = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(b) => b,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };

    let mut headers = reqwest::header::HeaderMap::new();
    for (k, v) in &parts.headers {
        let name = k.as_str();
        // accept-encoding is dropped so the reply comes back uncompressed and readable.
        if HOP_BY_HOP.contains(&name)
            || name == "host"
            || name == "content-length"
            || name == "accept-encoding"
        {
            continue;
        }
        headers.append(k.clone(), v.clone());
    }

    let url = format!("{}{}", upstream_at.base_url(), path_and_query);
    let upstream = st
        .client
        .request(parts.method.clone(), &url)
        .headers(headers)
        .body(request_body.clone())
        .send()
        .await;
    let upstream = match upstream {
        Ok(r) => r,
        Err(e) => {
            let message = error_chain(&e);
            (st.sink)(ProxyEvent::UpstreamError {
                at: Utc::now(),
                method: method.clone(),
                path: path_only(&path_and_query),
                message: message.clone(),
            });
            let body = serde_json::json!({ "error": { "type": "proxy_error", "message": format!("PromptScope could not reach {}: {message}", upstream_at.host) } });
            return (
                StatusCode::BAD_GATEWAY,
                [(header::CONTENT_TYPE, "application/json")],
                body.to_string(),
            )
                .into_response();
        }
    };

    let status = upstream.status();
    let mut response_headers = HeaderMap::new();
    for (k, v) in upstream.headers() {
        if HOP_BY_HOP.contains(&k.as_str()) || k == header::CONTENT_LENGTH {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(k.as_str().as_bytes()),
            HeaderValue::from_bytes(v.as_bytes()),
        ) {
            response_headers.append(name, value);
        }
    }
    let response_header_pairs = header_pairs(&response_headers);

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    let shared = st.clone();
    let request_headers = header_pairs(&parts.headers);
    let captured_url = if st.full_url {
        url.clone()
    } else {
        path_and_query.clone()
    };
    tokio::spawn(async move {
        let mut stream = upstream.bytes_stream();
        let mut buf: Vec<u8> = vec![];
        let mut complete = true;
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(b) => {
                    buf.extend_from_slice(&b);
                    // Stream straight back to the agent, unbuffered.
                    if tx.send(Ok(b)).await.is_err() {
                        complete = false; // the agent went away
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(std::io::Error::other(error_chain(&e)))).await;
                    complete = false;
                    break;
                }
            }
        }
        drop(tx);
        if complete {
            let capture = Capture {
                agent: shared.agent.clone(),
                method,
                url: captured_url,
                started_at,
                duration_ms: t0.elapsed().as_millis() as u64,
                status: status.as_u16(),
                request_headers,
                response_headers: response_header_pairs,
                request_body: request_body.to_vec(),
                response_body: buf,
                account,
            };
            on_complete(&shared, capture, project.as_deref());
        }
    });

    let mut res = Response::new(Body::from_stream(ReceiverStream::new(rx)));
    *res.status_mut() = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    *res.headers_mut() = response_headers;
    res
}

fn path_only(url: &str) -> String {
    url.split('?').next().unwrap_or("").to_string()
}

fn on_complete(st: &Shared, c: Capture, project: Option<&std::path::Path>) {
    let path = path_only(&c.url);
    let body = parse_json(&String::from_utf8_lossy(&decode(
        &c.request_body,
        crate::render::header(&c.request_headers, "content-encoding"),
    )));
    let Some(format) = detect_format(&c.method, &c.url, body.as_ref()) else {
        (st.sink)(ProxyEvent::Housekeeping {
            at: c.started_at,
            method: c.method,
            path,
            status: c.status,
        });
        return;
    };

    let key = format!("{} {} {}", c.method, path, c.status);
    let burst = st
        .guard
        .lock()
        .map(|mut g| g.check(&key, Instant::now()))
        .unwrap_or(Burst::Ok);
    match burst {
        Burst::Ok => {}
        Burst::FirstSuppress => {
            (st.sink)(ProxyEvent::BurstSuppressed {
                at: Utc::now(),
                key,
            });
            return;
        }
        Burst::Suppress => return,
    }

    match write_capture(&st.log_dir, &c, format, project) {
        Ok(meta) => (st.sink)(ProxyEvent::Captured(meta)),
        Err(e) => (st.sink)(ProxyEvent::WriteError {
            at: Utc::now(),
            message: format!("{e:#}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_guard_suppresses_and_recovers() {
        let mut g = BurstGuard::new(3, Duration::from_secs(1));
        let t = Instant::now();
        for i in 0..3 {
            assert_eq!(g.check("k", t + Duration::from_millis(i)), Burst::Ok);
        }
        assert_eq!(
            g.check("k", t + Duration::from_millis(3)),
            Burst::FirstSuppress
        );
        assert_eq!(g.check("k", t + Duration::from_millis(4)), Burst::Suppress);
        assert_eq!(g.check("k", t + Duration::from_secs(5)), Burst::Ok);
    }
}
