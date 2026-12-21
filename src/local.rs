//! Servers on this computer that the sandbox may reach.
//!
//! Two kinds, both chosen by the user per project (`compose::ProjectContainers`):
//! - **ports**, reached as `host.docker.internal:<port>` and sent to this computer's
//!   `localhost:<port>`, which dev servers accept;
//! - **local sites**: names such as `example.com` that the user's hosts file points at this
//!   computer, where a web server picks the site by its name. A request for one goes to this
//!   computer's loopback on port 80 or 443 with its name kept (`Host`, and SNI for https).
//!
//! Every other way to this computer stays closed (`egress.rs`).

use std::net::SocketAddr;

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use hyper::body::Incoming;
use tokio::net::TcpStream;

/// How the sandbox names this computer.
pub const HOST_ALIAS: &str = "host.docker.internal";
/// The ports a local site is reached on.
const SITE_PORTS: [u16; 2] = [80, 443];

// ---------------------------------------------------------------------------------------
// Local sites: the names the user lists

/// A site name as the user may type it (`https://Example.com/requests`), as it is kept
/// (`example.com`), or why it can't be one.
pub fn normalize_site(input: &str) -> Result<String, String> {
    let mut s = input.trim().to_ascii_lowercase();
    for scheme in ["http://", "https://"] {
        if let Some(rest) = s.strip_prefix(scheme) {
            s = rest.to_string();
        }
    }
    if let Some(i) = s.find(['/', '?', '#']) {
        s.truncate(i);
    }
    let s = s.trim_end_matches('.').to_string();
    if s.is_empty() {
        return Err("a site needs a name, e.g. example.com".into());
    }
    if s.contains(':') {
        return Err(format!(
            "{input}: give the name only; local sites are reached on ports 80 and 443 (for other ports, use Other ports)"
        ));
    }
    if s.parse::<std::net::IpAddr>().is_ok() {
        return Err(format!(
            "{input}: give a name, not an address (for ports on this computer, use Other ports)"
        ));
    }
    if s == "localhost" || s.ends_with(".localhost") || s == HOST_ALIAS {
        return Err(format!(
            "{input}: that is this computer itself; open its ports under Other ports instead"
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
    Ok(s)
}

/// The sites in a comma- or space-separated list, without repeats.
pub fn parse_sites(text: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = vec![];
    for part in text
        .split([',', ' ', ';', '\n'])
        .filter(|p| !p.trim().is_empty())
    {
        let s = normalize_site(part)?;
        if !out.contains(&s) {
            out.push(s);
        }
    }
    Ok(out)
}

/// Whether `host:port` is one of the listed sites on port 80 or 443.
pub fn site_listed(sites: &[String], host: &str, port: u16) -> bool {
    let host = host.trim_end_matches('.');
    SITE_PORTS.contains(&port) && sites.iter().any(|s| s.eq_ignore_ascii_case(host))
}

/// The sites as agents and messages show them.
pub fn sites_text(sites: &[String]) -> String {
    sites.join(", ")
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

/// Send a request for a listed site to this computer: https on 443, else http.
pub async fn to_site(
    client: &reqwest::Client,
    req: Request<Incoming>,
    host: &str,
    port: u16,
) -> Response<Body> {
    let (method, path, headers, bytes) = match read_request(req).await {
        Ok(r) => r,
        Err(e) => return e,
    };
    let url = if port == 443 {
        format!("https://{host}{path}")
    } else {
        format!("http://{host}{path}")
    };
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

fn simple(status: StatusCode, text: &str) -> Response<Body> {
    let mut r = Response::new(Body::from(text.to_string()));
    *r.status_mut() = status;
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
        assert_eq!(normalize_site(" Example.COM ").unwrap(), "example.com");
        assert_eq!(
            normalize_site("https://example.com/requests?a=1").unwrap(),
            "example.com"
        );
        assert_eq!(normalize_site("myapp.test.").unwrap(), "myapp.test");
        assert_eq!(normalize_site("intranet").unwrap(), "intranet");
    }

    #[test]
    fn site_names_that_are_not_sites_are_refused() {
        for bad in [
            "",
            "example.com:8080",
            "127.0.0.1",
            "[::1]",
            "localhost",
            "app.localhost",
            "host.docker.internal",
            "exa mple.com",
            "-bad.com",
            "a..b",
            "under_score.com",
        ] {
            assert!(normalize_site(bad).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn site_lists_are_parsed_without_repeats() {
        assert_eq!(
            parse_sites("example.com, http://Example.com/x  shop.test").unwrap(),
            vec!["example.com".to_string(), "shop.test".to_string()]
        );
        assert!(parse_sites("example.com, 10.0.0.1").is_err());
        assert!(parse_sites("").unwrap().is_empty());
    }

    #[test]
    fn only_listed_names_on_80_and_443_are_sites() {
        let sites = vec!["example.com".to_string()];
        assert!(site_listed(&sites, "example.com", 80));
        assert!(site_listed(&sites, "EXAMPLE.com.", 443));
        assert!(!site_listed(&sites, "example.com", 8080));
        assert!(!site_listed(&sites, "www.example.com", 443));
        assert!(!site_listed(&sites, "example.com.attacker.net", 443));
        assert!(!site_listed(&sites, "google.com", 443));
        assert!(!site_listed(&[], "example.com", 80));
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
