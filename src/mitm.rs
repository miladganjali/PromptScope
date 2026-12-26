//! The sandbox's intercept proxy: an HTTP forward proxy that decrypts HTTPS with a local
//! certificate authority, so every model call made inside the sandbox is captured, even by
//! apps that have no base-URL setting.
//!
//! The CA's private key stays on the host; only its public certificate is given to the
//! sandbox. Each client must send `Proxy-Authorization` with the token of this run.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, date_time_ymd,
};
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::agents::Upstream;
use crate::proxy::{EventSink, Shared, forward, install_crypto};

pub const CA_CERT_FILE: &str = "sandbox-ca.pem";
pub const CA_KEY_FILE: &str = "sandbox-ca.key";
pub const PROXY_USER: &str = "promptscope";

/// The local certificate authority that signs a certificate for each host the sandbox visits.
pub struct Ca {
    issuer: Issuer<'static, KeyPair>,
    cert_der: CertificateDer<'static>,
    pub cert_pem: String,
    /// One key for every leaf certificate: generating keys is the slow part, and the leaf
    /// key never leaves this process.
    leaf_key: KeyPair,
    configs: Mutex<HashMap<String, Arc<ServerConfig>>>,
}

fn year() -> i32 {
    chrono::Datelike::year(&chrono::Utc::now())
}

impl Ca {
    /// Load the CA from `dir`, or create it the first time.
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        install_crypto();
        let cert_path = dir.join(CA_CERT_FILE);
        let key_path = dir.join(CA_KEY_FILE);
        let (cert_pem, key) = if cert_path.is_file() && key_path.is_file() {
            let pem = std::fs::read_to_string(&cert_path)?;
            let key = KeyPair::from_pem(&std::fs::read_to_string(&key_path)?)
                .context("reading the sandbox CA key")?;
            (pem, key)
        } else {
            std::fs::create_dir_all(dir)?;
            let key = KeyPair::generate()?;
            let mut params = CertificateParams::default();
            let mut dn = DistinguishedName::new();
            dn.push(DnType::CommonName, "PromptScope sandbox CA");
            dn.push(DnType::OrganizationName, "PromptScope (local only)");
            params.distinguished_name = dn;
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            params.key_usages = vec![
                KeyUsagePurpose::KeyCertSign,
                KeyUsagePurpose::CrlSign,
                KeyUsagePurpose::DigitalSignature,
            ];
            params.not_before = date_time_ymd(year() - 1, 1, 1);
            params.not_after = date_time_ymd(year() + 10, 1, 1);
            let cert = params.self_signed(&key)?;
            std::fs::write(&key_path, key.serialize_pem())?;
            std::fs::write(&cert_path, cert.pem())?;
            (cert.pem(), key)
        };
        let cert_der = CertificateDer::from(
            pem_body(&cert_pem).context("the sandbox CA certificate is not valid PEM")?,
        );
        let issuer = Issuer::from_ca_cert_der(&cert_der, key)
            .map_err(|e| anyhow!("reading the sandbox CA certificate: {e}"))?;
        Ok(Self {
            issuer,
            cert_der,
            cert_pem,
            leaf_key: KeyPair::generate()?,
            configs: Mutex::new(HashMap::new()),
        })
    }

    pub fn cert_path(dir: &Path) -> PathBuf {
        dir.join(CA_CERT_FILE)
    }

    /// The TLS config that presents a certificate for `host`, made on first use.
    pub fn server_config(&self, host: &str) -> Result<Arc<ServerConfig>> {
        if let Some(c) = self.configs.lock().unwrap().get(host) {
            return Ok(c.clone());
        }
        let leaf = self.leaf_cert(host)?;
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.leaf_key.serialize_der()));
        let mut config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone(), self.cert_der.clone()], key)?;
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let config = Arc::new(config);
        self.configs
            .lock()
            .unwrap()
            .insert(host.to_string(), config.clone());
        Ok(config)
    }

    /// A certificate for `host` signed by the CA.
    fn leaf_cert(&self, host: &str) -> Result<rcgen::Certificate> {
        let mut params = CertificateParams::new(vec![host.to_string()])?;
        params
            .distinguished_name
            .push(DnType::CommonName, host.to_string());
        // A random serial for every certificate. Without one, rcgen derives it from the
        // key, which all leaf certificates share, and browsers reject two different
        // certificates with the same issuer and serial (SEC_ERROR_REUSED_ISSUER_AND_SERIAL).
        let mut serial: [u8; 16] = rand::random();
        serial[0] &= 0x7f; // keep it positive
        serial[0] |= 0x01; // and 16 bytes long
        params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));
        params.is_ca = IsCa::NoCa;
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        params.not_before = date_time_ymd(year() - 1, 1, 1);
        params.not_after = date_time_ymd(year() + 1, 1, 1);
        Ok(params.signed_by(&self.leaf_key, &self.issuer)?)
    }
}

fn pem_body(pem: &str) -> Option<Vec<u8>> {
    let body: String = pem
        .lines()
        .skip_while(|l| !l.starts_with("-----BEGIN CERTIFICATE-----"))
        .skip(1)
        .take_while(|l| !l.starts_with("-----END"))
        .collect();
    base64_decode(body.trim())
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = vec![];
    let mut buf = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        if c == b'=' {
            break;
        }
        let v = B64.iter().position(|&x| x == c)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

/// A random token for this run, used as the proxy password.
pub fn new_token() -> String {
    let bytes: [u8; 18] = rand::random();
    base64_encode(&bytes).replace(['+', '/'], "x")
}

#[derive(Clone)]
pub struct InterceptConfig {
    pub log_dir: PathBuf,
    /// Folder holding the CA files.
    pub ca_dir: PathBuf,
    pub company_proxy: Option<String>,
    pub port: u16,
    pub token: String,
    /// Hosts tunnelled without decryption (e.g. apps that pin certificates).
    pub passthrough: Vec<String>,
    /// Addresses to listen on besides 127.0.0.1, on the same port: Docker Engine's bridge
    /// gateway, where containers reach the host.
    pub also_listen: Vec<IpAddr>,
    /// The project-containers MCP server's projects, when there are any.
    pub containers: Option<crate::mcp::Setup>,
    /// The installed plugins, whose MCP servers run on this computer (`plugins.rs`).
    pub plugins: Option<crate::plugins::Setup>,
    /// The projects in the sandbox: which one a capture is from.
    pub projects: Vec<crate::projects::SandboxProject>,
    /// Only for tests, whose fake servers run on this computer: let the sandbox reach this
    /// computer's own addresses (`egress.rs`). Always false in PromptScope.
    pub allow_own_addresses: bool,
    /// This computer's microphone for the sandbox (`mic.rs`); `None`: never.
    pub mic: Option<Arc<crate::mic::Mic>>,
}

struct State {
    shared: Arc<Shared>,
    ca: Arc<Ca>,
    expected_auth: String,
    passthrough: Vec<String>,
    company_proxy: Option<String>,
    allow_own_addresses: bool,
    mcp: Option<Arc<crate::mcp::Server>>,
    plugins: Option<Arc<crate::plugins::Bridge>>,
    notify: crate::notify::Notifier,
    mic: Option<Arc<crate::mic::Mic>>,
    sink: EventSink,
    /// For ports on this computer the user opened to the sandbox: never through the
    /// company proxy.
    direct: reqwest::Client,
}

pub struct InterceptHandle {
    pub addr: SocketAddr,
    shutdown: watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl InterceptHandle {
    pub async fn stop(self) {
        let _ = self.shutdown.send(true);
        for mut task in self.tasks {
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut task).await;
            task.abort();
        }
    }
}

pub async fn start(cfg: InterceptConfig, sink: EventSink) -> Result<InterceptHandle> {
    let mcp = cfg
        .containers
        .clone()
        .map(|setup| crate::mcp::Server::new(setup, sink.clone(), cfg.log_dir.clone()));
    let plugins = cfg.plugins.clone().map(|setup| {
        crate::plugins::Bridge::new(
            setup,
            cfg.containers.clone(),
            cfg.company_proxy.clone(),
            sink.clone(),
            cfg.log_dir.clone(),
        )
    });
    let notify = crate::notify::Notifier::new(sink.clone(), cfg.projects.clone());
    let event_sink = sink.clone();
    let shared = Shared::new(
        "sandbox",
        cfg.log_dir.clone(),
        cfg.projects.clone(),
        cfg.company_proxy.as_deref(),
        sink,
        true,
        !cfg.allow_own_addresses,
    )?;
    let ca = Ca::load_or_create(&cfg.ca_dir)?;
    // Docker Desktop forwards host.docker.internal to the host's loopback, so there the
    // proxy never listens on the network. Docker Engine reaches the host through the
    // bridge's gateway instead (`also_listen`): only containers can reach that address,
    // and they still need the token.
    let first = TcpListener::bind(("127.0.0.1", cfg.port))
        .await
        .with_context(|| format!("port {} is busy or not allowed", cfg.port))?;
    let addr = first.local_addr()?;
    let mut listeners = vec![first];
    for ip in &cfg.also_listen {
        listeners.push(
            TcpListener::bind((*ip, addr.port()))
                .await
                .with_context(|| format!("listening on {ip}:{} for the sandbox", addr.port()))?,
        );
    }
    let state = Arc::new(State {
        shared,
        ca: Arc::new(ca),
        expected_auth: format!(
            "Basic {}",
            base64_encode(format!("{PROXY_USER}:{}", cfg.token).as_bytes())
        ),
        passthrough: cfg
            .passthrough
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect(),
        company_proxy: cfg.company_proxy,
        allow_own_addresses: cfg.allow_own_addresses,
        notify,
        mic: cfg.mic,
        sink: event_sink,
        mcp,
        plugins,
        direct: crate::proxy::build_client(None)?,
    });
    let (tx, rx) = watch::channel(false);
    let tasks = listeners
        .into_iter()
        .map(|listener| {
            let state = state.clone();
            let mut rx = rx.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = rx.changed() => break,
                        accepted = listener.accept() => {
                            let Ok((stream, _)) = accepted else { continue };
                            let st = state.clone();
                            tokio::spawn(async move {
                                let svc = service_fn(move |req| {
                                    let st = st.clone();
                                    async move { Ok::<_, Infallible>(proxy_request(st, req).await) }
                                });
                                let _ = hyper::server::conn::http1::Builder::new()
                                    .preserve_header_case(true)
                                    .serve_connection(TokioIo::new(stream), svc)
                                    .with_upgrades()
                                    .await;
                            });
                        }
                    }
                }
            })
        })
        .collect();
    Ok(InterceptHandle {
        addr,
        shutdown: tx,
        tasks,
    })
}

fn simple(status: StatusCode, text: &str) -> Response<Body> {
    let mut r = Response::new(Body::from(text.to_string()));
    *r.status_mut() = status;
    r
}

pub(crate) fn split_authority(authority: &str, default_port: u16) -> (String, u16) {
    match authority.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => match p.parse() {
            Ok(port) => (h.trim_matches(['[', ']']).to_string(), port),
            Err(_) => (authority.to_string(), default_port),
        },
        _ => (authority.to_string(), default_port),
    }
}

fn is_passthrough(list: &[String], host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    list.iter()
        .any(|p| host == *p || host.ends_with(&format!(".{}", p.trim_start_matches("*."))))
}

async fn proxy_request(st: Arc<State>, req: Request<Incoming>) -> Response<Body> {
    let authorized = req
        .headers()
        .get(header::PROXY_AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == st.expected_auth);
    if !authorized {
        let mut r = simple(
            StatusCode::PROXY_AUTHENTICATION_REQUIRED,
            "PromptScope: proxy token missing or wrong",
        );
        r.headers_mut().insert(
            header::PROXY_AUTHENTICATE,
            header::HeaderValue::from_static("Basic realm=\"PromptScope sandbox\""),
        );
        return r;
    }

    if let Some((plugin, server)) = crate::plugins::route(&req) {
        let mut req = req;
        req.headers_mut().remove(header::PROXY_AUTHORIZATION);
        return match &st.plugins {
            Some(b) => b.clone().handle(plugin, server, req).await,
            None => simple(StatusCode::NOT_FOUND, "PromptScope: no plugins here"),
        };
    }

    if crate::notify::is_notify_request(&req) {
        return st.notify.handle(req).await;
    }

    if crate::mic::is_mic_request(&req) {
        return match &st.mic {
            Some(m) => m.handle(&req, &st.sink),
            None => simple(StatusCode::NOT_FOUND, "PromptScope: no microphone here"),
        };
    }

    if crate::mcp::is_mcp_request(&req) {
        let mut req = req;
        req.headers_mut().remove(header::PROXY_AUTHORIZATION);
        return match &st.mcp {
            Some(m) => m.clone().handle(req).await,
            None => simple(
                StatusCode::NOT_FOUND,
                "PromptScope: no project folder, so no project containers",
            ),
        };
    }

    // This computer, as the sandbox names it: only the ports the user opened.
    if let Some(authority) = req.uri().authority().map(|a| a.to_string()) {
        let connect = req.method() == Method::CONNECT;
        let (host, port) = split_authority(&authority, if connect { 443 } else { 80 });
        if host.eq_ignore_ascii_case(HOST_ALIAS) {
            let listed = st.mcp.as_ref().is_some_and(|m| m.host_port_allowed(port));
            // Or a port a dev server the agent started with run_on_host listens on.
            let by_job = !listed
                && st.mcp.is_some()
                && tokio::task::spawn_blocking(move || crate::host::port_open_by_job(port))
                    .await
                    .unwrap_or(false);
            if !listed && !by_job {
                return simple(
                    StatusCode::FORBIDDEN,
                    &format!(
                        "PromptScope: port {port} on the user's computer is not open to the sandbox. Ports a dev server started with run_on_host (background) listens on open by themselves while it runs; for other servers the user can open the port in PromptScope (Sandbox → Programs on this computer)."
                    ),
                );
            }
            if !connect {
                return crate::local::to_host_port(&st.direct, req, port).await;
            }
            tokio::spawn(async move {
                let Ok(upgraded) = hyper::upgrade::on(req).await else {
                    return;
                };
                if let Ok(mut server) = crate::local::connect_local(port).await {
                    let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(upgraded), &mut server)
                        .await;
                }
            });
            return Response::new(Body::empty());
        }
    }

    // A local site the user listed (`example.com` in their hosts file): this computer's
    // web server, by its name, on a port they allow for it.
    if let Some(authority) = req.uri().authority().map(|a| a.to_string()) {
        let connect = req.method() == Method::CONNECT;
        let (host, port) = split_authority(&authority, if connect { 443 } else { 80 });
        if st
            .mcp
            .as_ref()
            .is_some_and(|m| m.host_site_allowed(&host, port))
        {
            if !connect {
                return match crate::local::site_client(&host, port) {
                    Ok(client) => crate::local::to_site(&client, req, &host, port, false).await,
                    Err(e) => simple(StatusCode::BAD_GATEWAY, &format!("PromptScope: {e}")),
                };
            }
            tokio::spawn(async move {
                let Ok(upgraded) = hyper::upgrade::on(req).await else {
                    return;
                };
                site_tunnel(st.ca.clone(), TokioIo::new(upgraded), host, port).await;
            });
            return Response::new(Body::empty());
        }
        if let Some(why) = st
            .mcp
            .as_ref()
            .and_then(|m| m.host_site_refusal(&host, port))
        {
            return simple(StatusCode::FORBIDDEN, &format!("PromptScope: {why}"));
        }
    }

    // This computer is reachable only as host.docker.internal or a listed site (above),
    // never by its own addresses: those would open every service on it to the sandbox.
    if !st.allow_own_addresses
        && let Some(authority) = req.uri().authority().map(|a| a.to_string())
    {
        let connect = req.method() == Method::CONNECT;
        let (host, port) = split_authority(&authority, if connect { 443 } else { 80 });
        if let Some(why) = crate::egress::refusal(&host, port).await {
            return simple(StatusCode::FORBIDDEN, &why);
        }
    }

    if req.method() == Method::CONNECT {
        let Some(authority) = req.uri().authority().map(|a| a.to_string()) else {
            return simple(StatusCode::BAD_REQUEST, "CONNECT needs host:port");
        };
        let (host, port) = split_authority(&authority, 443);
        // The account and the project the sandbox relay named for this tunnel: those of
        // every request inside it.
        let tags = Tags::of(&req);
        tokio::spawn(async move {
            let upgraded = match hyper::upgrade::on(req).await {
                Ok(u) => TokioIo::new(u),
                Err(_) => return,
            };
            if is_passthrough(&st.passthrough, &host) {
                let _ = tunnel(
                    upgraded,
                    &host,
                    port,
                    st.company_proxy.as_deref(),
                    !st.allow_own_addresses,
                )
                .await;
            } else {
                intercept(st, upgraded, host, port, tags).await;
            }
        });
        return Response::new(Body::empty());
    }

    // Plain http:// request in absolute form.
    let Some(authority) = req.uri().authority().map(|a| a.to_string()) else {
        return simple(
            StatusCode::BAD_REQUEST,
            "PromptScope is a proxy: send absolute URLs or CONNECT",
        );
    };
    let (host, port) = split_authority(&authority, 80);
    let upstream = Upstream {
        https: false,
        host,
        port,
    };
    let mut req = req.map(Body::new);
    req.headers_mut().remove(header::PROXY_AUTHORIZATION);
    forward(&st.shared, &upstream, req).await
}

use crate::local::HOST_ALIAS;

/// PromptScope's own headers, which say who a request in the sandbox is from.
const TAG_HEADERS: [&str; 2] = [crate::accounts::HEADER, crate::projects::HEADER];

/// The tags on a tunnel's CONNECT request.
struct Tags(Vec<(&'static str, header::HeaderValue)>);

impl Tags {
    fn of<B>(req: &Request<B>) -> Self {
        Self(
            TAG_HEADERS
                .into_iter()
                .filter_map(|name| {
                    let v = req.headers().get(name)?;
                    crate::accounts::valid_slug(v.to_str().ok()?).then(|| (name, v.clone()))
                })
                .collect(),
        )
    }

    /// Put the tunnel's tags on a request inside it, unless the request has its own (Claude
    /// Code's `ANTHROPIC_CUSTOM_HEADERS`). `forward` reads the headers and removes them.
    fn put(&self, mut req: Request<Body>) -> Request<Body> {
        for (name, value) in &self.0 {
            if !req.headers().contains_key(*name) {
                req.headers_mut().insert(*name, value.clone());
            }
        }
        req
    }
}

/// Decrypt the tunnel with a certificate for `host` and forward each request inside it.
async fn intercept(
    st: Arc<State>,
    io: TokioIo<hyper::upgrade::Upgraded>,
    host: String,
    port: u16,
    tags: Tags,
) {
    let config = match st.ca.server_config(&host) {
        Ok(c) => c,
        Err(_) => return,
    };
    let tls = match tokio_rustls::TlsAcceptor::from(config).accept(io).await {
        Ok(t) => t,
        Err(_) => return, // the client does not trust the CA, or gave up
    };
    let upstream = Upstream {
        https: true,
        host,
        port,
    };
    let svc = service_fn(move |req: Request<Incoming>| {
        let st = st.clone();
        let upstream = upstream.clone();
        let req = tags.put(req.map(Body::new));
        async move {
            Ok::<_, Infallible>(if is_upgrade(&req) {
                upgrade(&st, &upstream, req).await
            } else {
                forward(&st.shared, &upstream, req).await
            })
        }
    });
    let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
        .serve_connection_with_upgrades(TokioIo::new(tls), svc)
        .await;
}

/// A tunnel to a listed local site. Any port may carry https or plain http (a WebSocket, for
/// one), so its first byte decides: a TLS handshake starts with 0x16.
async fn site_tunnel<IO>(ca: Arc<Ca>, mut io: IO, host: String, port: u16)
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let Ok(first) = io.read_u8().await else {
        return;
    };
    let (r, w) = tokio::io::split(io);
    let mut io = tokio::io::join(std::io::Cursor::new([first]).chain(r), w);
    if first == 0x16 {
        intercept_site(ca, io, host, port).await;
    } else if let Ok(mut server) = crate::local::connect_local(port).await {
        let _ = tokio::io::copy_bidirectional(&mut io, &mut server).await;
    }
}

/// Decrypt a tunnel to a listed local site with a certificate for its name (the sandbox
/// trusts the CA) and send each request to this computer's web server for that name.
async fn intercept_site<IO>(ca: Arc<Ca>, io: IO, host: String, port: u16)
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let Ok(config) = ca.server_config(&host) else {
        return;
    };
    let Ok(tls) = tokio_rustls::TlsAcceptor::from(config).accept(io).await else {
        return;
    };
    let Ok(client) = crate::local::site_client(&host, port) else {
        return;
    };
    let svc = service_fn(move |req: Request<Incoming>| {
        let client = client.clone();
        let host = host.clone();
        async move { Ok::<_, Infallible>(crate::local::to_site(&client, req, &host, port, true).await) }
    });
    let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
        .serve_connection(TokioIo::new(tls), svc)
        .await;
}

/// A WebSocket (or other HTTP/1.1 upgrade) request: `forward`'s HTTP client cannot carry one.
fn is_upgrade<B>(req: &Request<B>) -> bool {
    req.headers().contains_key(header::UPGRADE)
        && req
            .headers()
            .get_all(header::CONNECTION)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
}

/// Pass an upgrade request inside a decrypted tunnel to the real server over a TLS connection
/// of its own and, when it switches protocols, splice the two connections. Speech input
/// (Claude Code's voice mode) is a WebSocket like this. Not a model call: no capture, a
/// housekeeping line only.
async fn upgrade(st: &Arc<State>, upstream: &Upstream, mut req: Request<Body>) -> Response<Body> {
    let path = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "/".into());
    let shown = format!(
        "https://{}{}",
        upstream.host,
        path.split('?').next().unwrap_or("/")
    );
    let client_side = hyper::upgrade::on(&mut req);
    for name in TAG_HEADERS {
        req.headers_mut().remove(name);
    }
    // The head only: an upgrade request has no body, and the body may not cross an await.
    let (parts, _) = req.into_parts();
    let result = upgrade_upstream(st, upstream, &path, &parts.method, &parts.headers).await;
    let (status, headers, server, body) = match result {
        Ok(r) => r,
        Err(e) => {
            (st.sink)(crate::proxy::ProxyEvent::UpstreamError {
                at: chrono::Utc::now(),
                method: parts.method.to_string(),
                path: shown,
                message: format!("{e:#}"),
            });
            return simple(StatusCode::BAD_GATEWAY, &format!("PromptScope: {e:#}"));
        }
    };
    (st.sink)(crate::proxy::ProxyEvent::Housekeeping {
        at: chrono::Utc::now(),
        method: parts.method.to_string(),
        path: shown,
        status: status.as_u16(),
    });
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    *resp.headers_mut() = headers;
    if status == StatusCode::SWITCHING_PROTOCOLS {
        tokio::spawn(async move {
            if let Ok(client) = client_side.await {
                let mut server = server;
                let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(client), &mut server).await;
            }
        });
    }
    resp
}

type UpstreamTls = tokio_rustls::client::TlsStream<TcpStream>;

/// Send the request's head to the real server and read its answer: the status, the headers,
/// the connection (to splice after 101) and, for any other answer, its body.
async fn upgrade_upstream(
    st: &State,
    upstream: &Upstream,
    path: &str,
    method: &Method,
    headers: &header::HeaderMap,
) -> Result<(StatusCode, header::HeaderMap, UpstreamTls, Vec<u8>)> {
    let tcp = connect_upstream(
        &upstream.host,
        upstream.port,
        st.company_proxy.as_deref(),
        !st.allow_own_addresses,
    )
    .await?;
    let mut server = tls_connect(&upstream.host, tcp).await?;
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    if !headers.contains_key(header::HOST) {
        let host = if upstream.port == 443 {
            upstream.host.clone()
        } else {
            format!("{}:{}", upstream.host, upstream.port)
        };
        head.push_str(&format!("host: {host}\r\n"));
    }
    for (name, value) in headers {
        if name == header::PROXY_AUTHORIZATION {
            continue;
        }
        head.push_str(name.as_str());
        head.push_str(": ");
        head.push_str(&String::from_utf8_lossy(value.as_bytes()));
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    server.write_all(head.as_bytes()).await?;
    let (status, headers) = read_response_head(&mut server).await?;
    let mut body = vec![];
    if status != StatusCode::SWITCHING_PROTOCOLS {
        // An error page: read what comes, within limits.
        let _ = tokio::time::timeout(
            Duration::from_secs(10),
            (&mut server).take(1024 * 1024).read_to_end(&mut body),
        )
        .await;
    }
    Ok((status, headers, server, body))
}

async fn tls_connect(host: &str, tcp: TcpStream) -> Result<UpstreamTls> {
    use rustls_platform_verifier::ConfigVerifierExt;
    install_crypto();
    let config = rustls::ClientConfig::with_platform_verifier()
        .context("loading this computer's trusted certificates")?;
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).context("server name")?;
    tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .with_context(|| format!("TLS to {host}"))
}

/// Read an HTTP/1.1 response head, byte by byte so nothing after it is taken.
async fn read_response_head<S: tokio::io::AsyncRead + Unpin>(
    s: &mut S,
) -> Result<(StatusCode, header::HeaderMap)> {
    let mut buf = vec![];
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if s.read(&mut byte).await? == 0 || buf.len() > 64 * 1024 {
            bail!("the server closed the connection");
        }
        buf.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .and_then(|c| StatusCode::from_u16(c).ok())
        .context("bad status line")?;
    let mut headers = header::HeaderMap::new();
    for line in lines.filter(|l| !l.is_empty()) {
        if let Some((k, v)) = line.split_once(':')
            && let (Ok(k), Ok(v)) = (
                header::HeaderName::from_bytes(k.trim().as_bytes()),
                header::HeaderValue::from_str(v.trim()),
            )
        {
            headers.append(k, v);
        }
    }
    Ok((status, headers))
}

/// Pipe the client straight to `host:port`, through the company proxy when there is one.
async fn tunnel(
    mut client: TokioIo<hyper::upgrade::Upgraded>,
    host: &str,
    port: u16,
    company_proxy: Option<&str>,
    block_own_addresses: bool,
) -> Result<()> {
    let mut server = connect_upstream(host, port, company_proxy, block_own_addresses).await?;
    tokio::io::copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}

/// A TCP connection to `host:port`, through the company proxy when there is one.
async fn connect_upstream(
    host: &str,
    port: u16,
    company_proxy: Option<&str>,
    block_own_addresses: bool,
) -> Result<TcpStream> {
    Ok(match company_proxy {
        // Connect to the addresses checked here, so the name cannot point at this
        // computer the second time it is looked up.
        None if block_own_addresses => {
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host, port))
                .await?
                .filter(|a| !crate::egress::is_own_address(a.ip()))
                .collect();
            TcpStream::connect(&addrs[..]).await?
        }
        None => TcpStream::connect((host, port)).await?,
        Some(p) => connect_via(p, host, port).await?,
    })
}

async fn connect_via(proxy: &str, host: &str, port: u16) -> Result<TcpStream> {
    let url = reqwest::Url::parse(proxy).context("company proxy URL")?;
    let phost = url.host_str().context("company proxy URL has no host")?;
    let pport = url.port_or_known_default().unwrap_or(8080);
    let mut s = TcpStream::connect((phost, pport)).await?;
    let mut head = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n");
    if !url.username().is_empty() {
        let user = percent_decode(url.username());
        let pass = percent_decode(url.password().unwrap_or(""));
        head.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            base64_encode(format!("{user}:{pass}").as_bytes())
        ));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await?;
    let mut buf = vec![];
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if s.read(&mut byte).await? == 0 || buf.len() > 16 * 1024 {
            bail!("company proxy closed the connection");
        }
        buf.push(byte[0]);
    }
    let status = String::from_utf8_lossy(&buf);
    if !status
        .split_whitespace()
        .nth(1)
        .is_some_and(|c| c.starts_with('2'))
    {
        bail!(
            "company proxy refused the tunnel: {}",
            status.lines().next().unwrap_or("")
        );
    }
    Ok(s)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_requests_are_recognized() {
        let ws = Request::get("/voice_stream")
            .header("connection", "keep-alive, Upgrade")
            .header("upgrade", "websocket")
            .body(())
            .unwrap();
        assert!(is_upgrade(&ws));
        let plain = Request::get("/v1/messages")
            .header("connection", "keep-alive")
            .body(())
            .unwrap();
        assert!(!is_upgrade(&plain));
        let no_upgrade_header = Request::get("/")
            .header("connection", "upgrade")
            .body(())
            .unwrap();
        assert!(!is_upgrade(&no_upgrade_header));
    }

    /// A tunnel to a site on a port of its own: https is decrypted and passed on by the
    /// site's name, anything else goes straight through.
    #[tokio::test]
    async fn a_site_tunnel_takes_https_and_plain_http() {
        use tokio_rustls::rustls;
        let dir = tempfile::tempdir().unwrap();
        let ca = Arc::new(Ca::load_or_create(dir.path()).unwrap());
        let echo_host = service_fn(|req: Request<Incoming>| async move {
            Ok::<_, Infallible>(Response::new(Body::from(
                req.headers()["host"].to_str().unwrap().to_string(),
            )))
        });
        let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = server.local_addr().unwrap().port();
        let tls = tokio_rustls::TlsAcceptor::from(ca.server_config("shop.test").unwrap());
        tokio::spawn(async move {
            // The first connection is https, the second plain.
            let (s, _) = server.accept().await.unwrap();
            let s = tls.accept(s).await.unwrap();
            let http = hyper::server::conn::http1::Builder::new();
            let _ = http.serve_connection(TokioIo::new(s), echo_host).await;
            let (s, _) = server.accept().await.unwrap();
            let _ = http.serve_connection(TokioIo::new(s), echo_host).await;
        });
        let ask = format!("GET / HTTP/1.1\r\nHost: shop.test:{port}\r\nConnection: close\r\n\r\n");
        let host = format!("shop.test:{port}");

        let (mut client, proxy) = tokio::io::duplex(64 * 1024);
        let tunnel = tokio::spawn(site_tunnel(ca.clone(), proxy, "shop.test".into(), port));
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca.cert_der.clone()).unwrap();
        let config = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut https = tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect("shop.test".try_into().unwrap(), &mut client)
            .await
            .unwrap();
        https.write_all(ask.as_bytes()).await.unwrap();
        let mut got = vec![];
        let _ = https.read_to_end(&mut got).await;
        let got = String::from_utf8_lossy(&got);
        assert!(got.contains(&host), "{got}");
        drop(https);
        drop(client);
        let _ = tunnel.await;

        let (mut client, proxy) = tokio::io::duplex(64 * 1024);
        tokio::spawn(site_tunnel(ca, proxy, "shop.test".into(), port));
        client.write_all(ask.as_bytes()).await.unwrap();
        let mut got = vec![];
        let _ = client.read_to_end(&mut got).await;
        let got = String::from_utf8_lossy(&got);
        assert!(got.contains(&host), "{got}");
    }

    #[tokio::test]
    async fn response_head_is_read_without_what_follows() {
        let raw = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: abc=\r\n\r\nFRAME";
        let mut r = &raw[..];
        let (status, headers) = read_response_head(&mut r).await.unwrap();
        assert_eq!(status, StatusCode::SWITCHING_PROTOCOLS);
        assert_eq!(headers["upgrade"], "websocket");
        assert_eq!(headers["sec-websocket-accept"], "abc=");
        assert_eq!(r, b"FRAME");
        let mut short = &b"HTTP/1.1 426 Upgrade Required\r\n"[..];
        assert!(read_response_head(&mut short).await.is_err());
    }

    #[test]
    fn base64_round_trips() {
        for s in ["", "a", "ab", "abc", "promptscope:secret"] {
            assert_eq!(
                base64_decode(&base64_encode(s.as_bytes())).unwrap(),
                s.as_bytes()
            );
        }
        assert_eq!(base64_encode(b"ab"), "YWI=");
    }

    #[test]
    fn splits_authorities() {
        assert_eq!(
            split_authority("api.anthropic.com:443", 443),
            ("api.anthropic.com".into(), 443)
        );
        assert_eq!(
            split_authority("example.com", 80),
            ("example.com".into(), 80)
        );
        assert_eq!(split_authority("[::1]:8080", 80), ("::1".into(), 8080));
    }

    #[test]
    fn passthrough_matches_subdomains() {
        let list = vec!["example.com".to_string()];
        assert!(is_passthrough(&list, "example.com"));
        assert!(is_passthrough(&list, "a.Example.com"));
        assert!(!is_passthrough(&list, "notexample.com"));
    }

    #[test]
    fn ca_signs_leaf_certificates_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let ca = Ca::load_or_create(dir.path()).unwrap();
        assert!(ca.cert_pem.contains("BEGIN CERTIFICATE"));
        ca.server_config("api.anthropic.com").unwrap();
        let again = Ca::load_or_create(dir.path()).unwrap();
        assert_eq!(again.cert_pem, ca.cert_pem);
    }

    #[test]
    fn every_leaf_certificate_has_its_own_serial() {
        let dir = tempfile::tempdir().unwrap();
        let ca = Ca::load_or_create(dir.path()).unwrap();
        let serial = |host: &str| {
            let cert = ca.leaf_cert(host).unwrap();
            let (_, x) = x509_parser::parse_x509_certificate(cert.der()).unwrap();
            x.tbs_certificate.raw_serial().to_vec()
        };
        let a = serial("claude.com");
        assert_ne!(a, serial("api.anthropic.com"));
        assert_ne!(a, serial("claude.com"));
        assert!(a[0] & 0x80 == 0, "serial must be positive");
    }
}
