//! Servers on this computer that the sandbox may reach.
//!
//! Two kinds, both chosen by the user per project (`compose::ProjectContainers`):
//! - **ports**, reached as `host.docker.internal:<port>` and sent to this computer's
//!   `localhost:<port>`, which dev servers accept;
//! - **local sites**: names such as `example.com` that the user's hosts file points at this
//!   computer, where a web server picks the site by its name. A request for one goes to this
//!   computer's loopback, on a port the user allows for it (80 and 443 unless they say
//!   otherwise), with its name kept (`Host`, and SNI for https).
//!
//! Every other way to this computer stays closed (`egress.rs`).

use std::net::SocketAddr;

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use hyper::body::Incoming;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;

/// How the sandbox names this computer.
pub const HOST_ALIAS: &str = "host.docker.internal";
/// This computer, as a site for the Chrome that runs on it. In the sandbox the name means the
/// sandbox, so there its ports are opened as `HOST_ALIAS` (`ProjectContainers::open_ports`).
pub const LOCALHOST: &str = "localhost";
/// The ports a local site is reached on unless the user says otherwise.
pub const SITE_PORTS: [u16; 2] = [80, 443];

// ---------------------------------------------------------------------------------------
// Local sites: the names the user lists

/// One site: its name, and the ports of this computer it may be opened on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Saved", into = "Saved")]
pub struct Site {
    pub name: String,
    pub ports: Vec<u16>,
}

/// How a site is saved: only its name when it has the usual ports, as PromptScope did before
/// sites had ports (so old settings load, and an older PromptScope reads new ones).
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Saved {
    Name(String),
    WithPorts { name: String, ports: Vec<u16> },
}

impl From<Saved> for Site {
    fn from(s: Saved) -> Self {
        match s {
            Saved::Name(name) => name.as_str().into(),
            Saved::WithPorts { name, ports } => Self { name, ports },
        }
    }
}

impl From<Site> for Saved {
    fn from(s: Site) -> Self {
        if s.ports == SITE_PORTS {
            Self::Name(s.name)
        } else {
            Self::WithPorts {
                name: s.name,
                ports: s.ports,
            }
        }
    }
}

/// A site on the usual ports.
impl From<&str> for Site {
    fn from(name: &str) -> Self {
        Self {
            name: name.to_string(),
            ports: SITE_PORTS.to_vec(),
        }
    }
}

/// A site as the user may type or paste it (`https://Example.com:5199/requests`): its name
/// as it is kept (`example.com`) and the port, if it names one; or why it can't be a site.
pub fn parse_site(input: &str) -> Result<(String, Option<u16>), String> {
    let input = input.trim();
    let mut s = input.to_ascii_lowercase();
    for scheme in ["http://", "https://"] {
        if let Some(rest) = s.strip_prefix(scheme) {
            s = rest.to_string();
        }
    }
    if let Some(i) = s.find(['/', '?', '#']) {
        s.truncate(i);
    }
    let mut port = None;
    if let Some((name, p)) = s.rsplit_once(':') {
        port = match p.parse() {
            Ok(p) if p > 0 => Some(p),
            _ => return Err(format!("{input} is not a site name")),
        };
        s = name.to_string();
    }
    let s = s.trim_end_matches('.').to_string();
    if s.is_empty() {
        return Err("Give the site's domain, e.g. example.com".into());
    }
    if s.parse::<std::net::IpAddr>().is_ok() {
        return Err(format!(
            "{input}: give a name, not an address (for a server on this computer, localhost)"
        ));
    }
    if s.ends_with(".localhost") || s == HOST_ALIAS {
        return Err(format!(
            "{input}: that is this computer itself; add it as localhost"
        ));
    }
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    if s.len() > 253 || !s.split('.').all(label_ok) {
        return Err(format!("{input} is not a site name"));
    }
    Ok((s, port))
}

/// The listed site with this name, whatever its ports.
fn site_named<'a>(sites: &'a [Site], host: &str) -> Option<&'a Site> {
    let host = host.trim_end_matches('.');
    sites.iter().find(|s| s.name.eq_ignore_ascii_case(host))
}

/// Whether `host:port` is one of the listed sites, on a port the user allows for it.
pub fn site_listed(sites: &[Site], host: &str, port: u16) -> bool {
    site_named(sites, host).is_some_and(|s| s.ports.contains(&port))
}

/// Add a site to a list; one that is there gets the ports it lacks.
pub fn add_site(sites: &mut Vec<Site>, site: Site) {
    match sites.iter_mut().find(|s| s.name == site.name) {
        Some(s) => {
            s.ports.extend(site.ports);
            s.ports.sort_unstable();
            s.ports.dedup();
        }
        None => sites.push(site),
    }
}

/// Where the user changes the sites, for messages.
const WHERE: &str = "PromptScope → Sandbox → Programs on this computer → Local sites";
/// Agents otherwise ask for a restart, or never try the site again.
const LIVE: &str = "That works at once: then try again, with no restart or new session.";

/// Why `host:port` may not be opened, and what the user can change.
pub fn site_refusal(sites: &[Site], host: &str, port: u16) -> String {
    match site_named(sites, host) {
        Some(s) => format!(
            "port {port} is not allowed for {} (allowed: {}). The user can allow it in {WHERE}. {LIVE}",
            s.name,
            ports_text(&s.ports)
        ),
        None => format!(
            "{host} is not in the project's local sites ({}). If it is a site on the user's computer, they can add it in {WHERE}. {LIVE}",
            if sites.is_empty() {
                "none listed".to_string()
            } else {
                sites_text(sites)
            }
        ),
    }
}

/// The sites as agents and messages show them; ports only when they are not the usual ones.
pub fn sites_text(sites: &[Site]) -> String {
    sites
        .iter()
        .map(|s| {
            if s.ports == SITE_PORTS {
                s.name.clone()
            } else {
                format!("{} (ports {})", s.name, ports_text(&s.ports))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn ports_text(ports: &[u16]) -> String {
    ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The names this computer's hosts file points at the computer itself.
pub fn hosts_file_sites() -> Vec<String> {
    let path = if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        std::path::Path::new(&root).join("System32/drivers/etc/hosts")
    } else {
        "/etc/hosts".into()
    };
    std::fs::read(path)
        .map(|b| loopback_names(&String::from_utf8_lossy(&b)))
        .unwrap_or_default()
}

/// The names a hosts file gives a loopback address, without Docker's own and those that
/// can't be sites.
fn loopback_names(hosts: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for line in hosts.lines() {
        let mut words = line.split('#').next().unwrap_or("").split_whitespace();
        let loopback = words
            .next()
            .and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        if !loopback {
            continue;
        }
        for (name, _) in words.filter_map(|w| parse_site(w).ok()) {
            if name != LOCALHOST && !name.ends_with(".docker.internal") && !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// A client that reaches `host` on this computer's loopback (IPv4, then IPv6), never
/// through a proxy, keeping the name for `Host` and SNI. It accepts the site's certificate
/// whatever it is: local sites use self-signed ones (mkcert, Laragon, Valet), and only
/// listed names on this computer's own loopback are reached this way.
pub fn site_client(host: &str, port: u16) -> reqwest::Result<reqwest::Client> {
    crate::proxy::install_crypto();
    let addrs = [
        SocketAddr::from(([127, 0, 0, 1], port)),
        SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port)),
    ];
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .tls_danger_accept_invalid_certs(true)
        .resolve_to_addrs(host, &addrs)
        .build()
}

/// Send a request for a listed site to this computer.
pub async fn to_site(
    client: &reqwest::Client,
    req: Request<Incoming>,
    host: &str,
    port: u16,
    https: bool,
) -> Response<Body> {
    let (method, path, headers, bytes) = match read_request(req).await {
        Ok(r) => r,
        Err(e) => return e,
    };
    // The scheme's usual port is left out of the URL, and so of `Host`, when it is parsed.
    let scheme = if https { "https" } else { "http" };
    let url = format!("{scheme}://{host}:{port}{path}");
    match client
        .request(method, url)
        .headers(headers)
        .body(bytes)
        .send()
        .await
    {
        Ok(r) => reply(r, |l| l.to_string()),
        Err(e) if e.is_connect() => simple(
            StatusCode::BAD_GATEWAY,
            &format!(
                "PromptScope: nothing answers for {host} on port {port} on the user's computer ({e}). Is the site's web server running?"
            ),
        ),
        Err(e) => simple(
            StatusCode::BAD_GATEWAY,
            &format!("PromptScope: {host} on the user's computer: {e}"),
        ),
    }
}

// ---------------------------------------------------------------------------------------
// Ports, as host.docker.internal:<port>

/// A port on this computer's loopback: IPv4, or IPv6 for servers that listen on `::1` only
/// (Node resolves `localhost` to it).
pub async fn connect_local(port: u16) -> std::io::Result<TcpStream> {
    match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(s) => Ok(s),
        Err(e) => TcpStream::connect(("::1", port)).await.map_err(|_| e),
    }
}

/// Send a plain HTTP request to a port on this computer, as `localhost`, which dev servers
/// accept; redirects to `localhost` come back as `host.docker.internal`.
pub async fn to_host_port(
    client: &reqwest::Client,
    req: Request<Incoming>,
    port: u16,
) -> Response<Body> {
    let (method, path, mut headers, bytes) = match read_request(req).await {
        Ok(r) => r,
        Err(e) => return e,
    };
    if let Ok(h) = header::HeaderValue::from_str(&format!("localhost:{port}")) {
        headers.insert(header::HOST, h);
    }
    let mut last = String::new();
    for ip in ["127.0.0.1", "[::1]"] {
        let sent = client
            .request(method.clone(), format!("http://{ip}:{port}{path}"))
            .headers(headers.clone())
            .body(bytes.clone())
            .send()
            .await;
        return match sent {
            Ok(r) => reply(r, |l| {
                l.replace(
                    &format!("//localhost:{port}"),
                    &format!("//{HOST_ALIAS}:{port}"),
                )
                .replace(
                    &format!("//127.0.0.1:{port}"),
                    &format!("//{HOST_ALIAS}:{port}"),
                )
            }),
            Err(e) if e.is_connect() => {
                last = e.to_string();
                continue;
            }
            Err(e) => simple(
                StatusCode::BAD_GATEWAY,
                &format!("PromptScope: port {port} on the user's computer: {e}"),
            ),
        };
    }
    simple(
        StatusCode::BAD_GATEWAY,
        &format!(
            "PromptScope: nothing answers on port {port} on the user's computer ({last}). Is the server running?"
        ),
    )
}

// ---------------------------------------------------------------------------------------

/// A message of PromptScope's own, as a page. It names its encoding: Chrome else reads the
/// arrows and dashes in it as another one.
pub(crate) fn simple(status: StatusCode, text: &str) -> Response<Body> {
    let mut r = Response::new(Body::from(text.to_string()));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    r
}

type Parts = (
    Method,
    String,
    reqwest::header::HeaderMap,
    axum::body::Bytes,
);

/// The request's method, path, the headers to pass on (not hop-by-hop, proxy or `Host`
/// ones) and its body.
async fn read_request(req: Request<Incoming>) -> Result<Parts, Response<Body>> {
    let (parts, body) = req.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/")
        .to_string();
    let Ok(bytes) = axum::body::to_bytes(Body::new(body), 256 * 1024 * 1024).await else {
        return Err(simple(
            StatusCode::BAD_REQUEST,
            "PromptScope: could not read the request",
        ));
    };
    let mut headers = reqwest::header::HeaderMap::new();
    for (k, v) in &parts.headers {
        let n = k.as_str();
        if n.starts_with("proxy-")
            || matches!(
                n,
                "host"
                    | "connection"
                    | "keep-alive"
                    | "content-length"
                    | "transfer-encoding"
                    | "te"
                    | "trailer"
                    | "upgrade"
            )
        {
            continue;
        }
        headers.append(k.clone(), v.clone());
    }
    Ok((parts.method, path, headers, bytes))
}

/// The server's answer, streamed back, with `Location` passed through `location`.
fn reply(r: reqwest::Response, location: impl Fn(&str) -> String) -> Response<Body> {
    let mut out = Response::builder().status(r.status());
    for (k, v) in r.headers() {
        if matches!(
            k.as_str(),
            "connection" | "keep-alive" | "transfer-encoding" | "content-length"
        ) {
            continue;
        }
        if k == header::LOCATION
            && let Ok(l) = v.to_str()
        {
            if let Ok(v) = header::HeaderValue::from_str(&location(l)) {
                out = out.header(k, v);
            }
            continue;
        }
        out = out.header(k, v);
    }
    out.body(Body::from_stream(r.bytes_stream()))
        .unwrap_or_else(|_| simple(StatusCode::BAD_GATEWAY, "PromptScope: bad reply"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_names_are_normalized() {
        let parse = |s: &str| parse_site(s).unwrap();
        assert_eq!(parse(" Example.COM "), ("example.com".into(), None));
        assert_eq!(
            parse("https://example.com/requests?a=1:2"),
            ("example.com".into(), None)
        );
        assert_eq!(
            parse("http://example.com:5199/x"),
            ("example.com".into(), Some(5199))
        );
        assert_eq!(parse("myapp.test."), ("myapp.test".into(), None));
        assert_eq!(parse("intranet"), ("intranet".into(), None));
    }

    #[test]
    fn site_names_that_are_not_sites_are_refused() {
        for bad in [
            "",
            "example.com:0",
            "example.com:99999",
            "example.com:",
            "127.0.0.1",
            "127.0.0.1:80",
            "[::1]",
            "[::1]:80",
            "app.localhost",
            "127.0.0.1:3000",
            "host.docker.internal",
            "exa mple.com",
            "-bad.com",
            "a..b",
            "under_score.com",
        ] {
            assert!(parse_site(bad).is_err(), "{bad:?} was accepted");
        }
    }

    fn vite() -> Site {
        Site {
            name: "vite.test".into(),
            ports: vec![80, 5199],
        }
    }

    #[test]
    fn sites_from_before_ports_load_and_are_saved_the_same() {
        let old = r#"["example.com"]"#;
        let sites: Vec<Site> = serde_json::from_str(old).unwrap();
        assert_eq!(sites, [Site::from("example.com")]);
        assert_eq!(serde_json::to_string(&sites).unwrap(), old);
        let json = serde_json::to_string(&vite()).unwrap();
        assert_eq!(json, r#"{"name":"vite.test","ports":[80,5199]}"#);
        assert_eq!(serde_json::from_str::<Site>(&json).unwrap(), vite());
    }

    #[test]
    fn only_listed_names_on_their_own_ports_are_sites() {
        let sites = vec!["example.com".into(), vite()];
        assert!(site_listed(&sites, "example.com", 80));
        assert!(site_listed(&sites, "EXAMPLE.com.", 443));
        assert!(!site_listed(&sites, "example.com", 5199));
        assert!(site_listed(&sites, "vite.test", 5199));
        assert!(!site_listed(&sites, "vite.test", 443));
        assert!(!site_listed(&sites, "www.example.com", 443));
        assert!(!site_listed(&sites, "example.com.attacker.net", 443));
        assert!(!site_listed(&sites, "google.com", 443));
        assert!(!site_listed(&[], "example.com", 80));
    }

    #[test]
    fn a_refusal_says_what_to_change() {
        let sites = vec!["example.com".into(), vite()];
        let port = site_refusal(&sites, "example.com", 5199);
        assert!(
            port.contains("port 5199 is not allowed for example.com (allowed: 80, 443)"),
            "{port}"
        );
        let name = site_refusal(&sites, "cas.test", 80);
        assert!(
            name.contains("cas.test is not in the project's local sites (example.com, vite.test (ports 80, 5199))"),
            "{name}"
        );
        assert!(port.contains(WHERE) && name.contains(WHERE));
    }

    #[test]
    fn a_site_added_twice_gets_the_ports_of_both() {
        let mut sites = vec![vite()];
        add_site(&mut sites, "vite.test".into());
        add_site(&mut sites, "example.com".into());
        assert_eq!(sites[0].ports, [80, 443, 5199]);
        assert_eq!(sites.len(), 2);
    }

    #[test]
    fn the_hosts_file_names_this_computers_sites() {
        let hosts = "# 127.0.0.1 off.test\n127.0.0.1 localhost\n127.0.0.1\tcas.test shop.test # mine\n::1 cas.test\n10.0.0.5 far.test\n127.0.0.1 kubernetes.docker.internal\n";
        assert_eq!(loopback_names(hosts), ["cas.test", "shop.test"]);
    }

    #[tokio::test]
    async fn a_site_is_reached_on_this_computer_by_its_name() {
        // A web server on this computer that answers with the Host it was sent; its port
        // stands in for 80.
        let server = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = server.local_addr().unwrap().port();
        let app = axum::Router::new().fallback(|h: axum::http::HeaderMap| async move {
            h.get("host")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        });
        tokio::spawn(async move { axum::serve(server, app).await.unwrap() });
        // The name does not exist anywhere: only the site client knows where it is.
        let client = site_client("example.invalid", port).unwrap();
        let got = client
            .get(format!("http://example.invalid:{port}/requests"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(got, format!("example.invalid:{port}"));
    }
}
