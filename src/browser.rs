//! A Chrome on this computer for agents in the sandbox, that opens only the user's local
//! sites (`local.rs`).
//!
//! The user points at a part of their site ("fix the header on /requests"); the agent opens
//! the page in this Chrome, looks at it (screenshots, the page's structure) and changes the
//! files in /workspace. The Chrome runs here because the site does, and it must not become
//! a way to the rest of the internet or to this computer's files:
//!
//! - **Network:** Chrome is started with a proxy of its own (`start_proxy`), for every
//!   address including localhost, that reaches only the listed sites on this computer and
//!   refuses everything else. WebRTC may not go around it.
//! - **Profile:** a temporary one, with none of the user's sign-ins, cookies or extensions.
//! - **Tool calls:** chrome-devtools-mcp is told to refuse `file:` navigations and keep its
//!   file tools to the temp folder; PromptScope also checks every call (`check_call`): URLs
//!   must be a listed site, scripts may not name `file:` or Chrome's own pages, and tools
//!   that read or write files on this computer are refused. That check is best effort (a
//!   script can build a URL out of pieces); the network is closed by the proxy regardless.
//!
//! Agents reach it like a plugin server (`plugins.rs`), as the reserved plugin `browser`.

use std::convert::Infallible;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::net::TcpListener;

use crate::compose::ProjectContainers;
use crate::local::{site_listed, sites_text};

/// The reserved plugin name, and its server's name: agents see the tools as `browser`.
pub const NAME: &str = "browser";
/// The MCP server that drives Chrome, run with npx.
const PACKAGE: &str = "chrome-devtools-mcp@latest";
/// Chrome features that upgrade or block plain http:// pages (names as in Chrome 159).
const HTTP_FEATURES: &[&str] = &[
    "HttpsUpgrades",
    "HttpsFirstBalancedMode",
    "HttpsFirstBalancedModeAutoEnable",
    "HttpsFirstModeV2ForTypicallySecureUsers",
    "HttpsFirstModeV2ForEngagedSites",
    "HttpsFirstModeForEngagedSites",
    "HttpsFirstModeIncognito",
    "HttpsFirstModeDefaultSettingPairsWithEsb",
    "HttpsFirstModeWithEsbPairing",
    "HttpsFirstModeWithEngagementHeuristic",
];
/// Tools that read or write files on this computer.
const FILE_TOOLS: &[&str] = &["upload_file"];
/// Schemes a call may not name anywhere: this computer's files and Chrome's own pages.
const BLOCKED_SCHEMES: &[&str] = &[
    "file:",
    "filesystem:",
    "chrome:",
    "chrome-extension:",
    "chrome-untrusted:",
    "devtools:",
    "view-source:",
];

/// Whether agents get the browser for this project.
pub fn offered(pc: &ProjectContainers) -> bool {
    pc.browser && !pc.host_sites.is_empty()
}

// ---------------------------------------------------------------------------------------
// The proxy Chrome must use

/// The sites-only proxy, on 127.0.0.1. Stops when dropped.
pub struct SitesProxy {
    pub port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for SitesProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Start the proxy. It reads the sites on every request, so a change in PromptScope
/// applies at once. It needs no password: all it reaches is the listed sites on this
/// computer's own loopback.
pub async fn start_proxy(
    load: Arc<dyn Fn() -> ProjectContainers + Send + Sync>,
) -> std::io::Result<SitesProxy> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let load = load.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |req| {
                    let load = load.clone();
                    async move { Ok::<_, Infallible>(proxy_request(load, req).await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .with_upgrades()
                    .await;
            });
        }
    });
    Ok(SitesProxy { port, task })
}

async fn proxy_request(
    load: Arc<dyn Fn() -> ProjectContainers + Send + Sync>,
    req: Request<Incoming>,
) -> Response<Body> {
    let sites = tokio::task::spawn_blocking(move || load().host_sites)
        .await
        .unwrap_or_default();
    let connect = req.method() == Method::CONNECT;
    let Some(authority) = req.uri().authority().map(|a| a.to_string()) else {
        return text(
            StatusCode::BAD_REQUEST,
            "PromptScope: a proxy request needs a host",
        );
    };
    let (host, port) = crate::mitm::split_authority(&authority, if connect { 443 } else { 80 });
    if !site_listed(&sites, &host, port) {
        return text(StatusCode::FORBIDDEN, &refused(&sites, &authority));
    }
    if !connect {
        return match crate::local::site_client(&host, port) {
            Ok(client) => crate::local::to_site(&client, req, &host, port).await,
            Err(e) => text(StatusCode::BAD_GATEWAY, &format!("PromptScope: {e}")),
        };
    }
    // https: Chrome checks the site's own certificate (`--acceptInsecureCerts` lets it take
    // a self-signed one), so the tunnel goes straight to this computer's web server.
    tokio::spawn(async move {
        let Ok(upgraded) = hyper::upgrade::on(req).await else {
            return;
        };
        if let Ok(mut server) = crate::local::connect_local(port).await {
            let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(upgraded), &mut server).await;
        }
    });
    Response::new(Body::empty())
}

fn text(status: StatusCode, t: &str) -> Response<Body> {
    let mut r = Response::new(Body::from(t.to_string()));
    *r.status_mut() = status;
    r
}

fn refused(sites: &[String], what: &str) -> String {
    format!(
        "PromptScope: this browser may open only the user's local sites ({}), on http:// and https://. Refused: {what}",
        if sites.is_empty() {
            "none listed".to_string()
        } else {
            sites_text(sites)
        }
    )
}

// ---------------------------------------------------------------------------------------
// Starting it

/// How to start chrome-devtools-mcp, with Chrome on the proxy at `proxy_port`.
pub(crate) fn launch(
    proxy_port: u16,
    company_proxy: Option<&str>,
) -> Result<crate::plugins::Launch, String> {
    let npx = crate::host::find("npx").ok_or(
        "`npx` is not installed on the user's computer: the browser needs Node.js (which brings npx) and Chrome",
    )?;
    let args = [
        "-y".to_string(),
        PACKAGE.to_string(),
        "--isolated".into(),
        format!("--proxyServer=http://127.0.0.1:{proxy_port}"),
        // Chrome sends localhost and 127.0.0.1 around a proxy unless told otherwise.
        "--chromeArg=--proxy-bypass-list=<-loopback>".into(),
        "--chromeArg=--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
        // Open http:// sites as typed. Chrome otherwise tries https:// first (a local port
        // 443 that takes the connection but speaks no TLS for the site, as WSL and Docker
        // do, ends in ERR_CONNECTION_CLOSED), and from Chrome 15x "always use secure
        // connections" stops every http:// page at a warning, which automation sees as
        // ERR_BLOCKED_BY_CLIENT. The proxy still decides what is reached.
        format!("--chromeArg=--disable-features={}", HTTP_FEATURES.join(",")),
        "--acceptInsecureCerts".into(),
        "--no-file-navigations".into(),
        // Both send page URLs to Google from the server itself, outside the proxy.
        "--no-usage-statistics".into(),
        "--no-performance-crux".into(),
    ]
    .to_vec();
    let env = vec![(
        "CHROME_DEVTOOLS_MCP_NO_USAGE_STATISTICS".to_string(),
        "1".to_string(),
    )];
    // npx downloads the server through the company proxy; Chrome uses only its own proxy.
    Ok(crate::plugins::Launch::new(
        npx,
        args,
        env,
        std::env::temp_dir(),
        company_proxy,
    ))
}

// ---------------------------------------------------------------------------------------
// Checking the agent's calls

/// Leave out of `tools/list` the tools every call of which is refused.
pub fn filter_tools(result: &mut Value) {
    if let Some(tools) = result.get_mut("tools").and_then(Value::as_array_mut) {
        tools.retain(|t| !FILE_TOOLS.contains(&t["name"].as_str().unwrap_or("")));
    }
}

/// Why a `tools/call` may not run, or `Ok` when it may.
pub fn check_call(params: &Value, sites: &[String]) -> Result<(), String> {
    let tool = params["name"].as_str().unwrap_or("");
    if FILE_TOOLS.contains(&tool) {
        return Err(format!(
            "PromptScope: `{tool}` reads files on the user's computer, which this browser may not do."
        ));
    }
    check_value(params.get("arguments").unwrap_or(&Value::Null), "", sites)
}

fn check_value(v: &Value, key: &str, sites: &[String]) -> Result<(), String> {
    match v {
        Value::String(s) => check_string(key, s, sites),
        Value::Array(items) => items.iter().try_for_each(|i| check_value(i, key, sites)),
        Value::Object(map) => map.iter().try_for_each(|(k, v)| check_value(v, k, sites)),
        _ => Ok(()),
    }
}

fn check_string(key: &str, s: &str, sites: &[String]) -> Result<(), String> {
    let key = key.to_ascii_lowercase();
    if key.contains("path") || matches!(key.as_str(), "file" | "dir" | "directory" | "folder") {
        return Err(format!(
            "PromptScope: this browser may not read or write files on the user's computer (`{key}`). Screenshots come back in the answer; leave out the file path."
        ));
    }
    if (key.contains("url") || looks_like_url(s)) && !url_allowed(s, sites) {
        return Err(refused(sites, s.trim()));
    }
    if let Some(scheme) = blocked_scheme(s) {
        return Err(format!(
            "PromptScope: this browser may not open `{scheme}` pages: only the user's local sites ({}).",
            sites_text(sites)
        ));
    }
    Ok(())
}

/// A string that starts like a URL with a scheme.
fn looks_like_url(s: &str) -> bool {
    let t = s.trim_start().to_ascii_lowercase();
    t.contains("://")
        && t.split("://").next().is_some_and(|scheme| {
            !scheme.is_empty()
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        })
        || ["data:", "blob:", "javascript:", "about:", "vbscript:"]
            .iter()
            .any(|p| {
                t.strip_prefix(p)
                    .is_some_and(|rest| !rest.starts_with(char::is_whitespace))
            })
}

/// An http(s) URL of a listed site (on 80 or 443), or a blank page.
fn url_allowed(s: &str, sites: &[String]) -> bool {
    let t = s.trim();
    if t.eq_ignore_ascii_case("about:blank") {
        return true;
    }
    let Ok(url) = reqwest::Url::parse(t) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|h| {
            site_listed(
                sites,
                h.trim_matches(['[', ']']),
                url.port_or_known_default().unwrap_or(0),
            )
        })
}

/// A blocked scheme that `s` names as a scheme: at the start or after a character that
/// can't be part of one (so `profile:` is not `file:`), followed by something other than
/// a space (so "Chrome: …" in typed text is not a URL).
fn blocked_scheme(s: &str) -> Option<&'static str> {
    let lower = s.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    BLOCKED_SCHEMES.iter().copied().find(|scheme| {
        lower.match_indices(scheme).any(|(i, _)| {
            let before_ok = i == 0 || {
                let b = bytes[i - 1];
                !(b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
            };
            let after = bytes.get(i + scheme.len());
            before_ok && after.is_some_and(|a| !a.is_ascii_whitespace())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sites() -> Vec<String> {
        vec!["example.com".to_string()]
    }

    fn call(tool: &str, args: Value) -> Result<(), String> {
        check_call(&json!({"name": tool, "arguments": args}), &sites())
    }

    #[test]
    fn listed_sites_may_be_opened() {
        assert!(
            call(
                "navigate_page",
                json!({"url": "http://example.com/requests"})
            )
            .is_ok()
        );
        assert!(call("new_page", json!({"url": "https://EXAMPLE.com:443/a?b=1"})).is_ok());
        assert!(call("navigate_page", json!({"type": "back"})).is_ok());
        assert!(call("new_page", json!({"url": "about:blank"})).is_ok());
        assert!(call("take_screenshot", json!({"fullPage": true})).is_ok());
        assert!(call("click", json!({"uid": "1_4"})).is_ok());
        assert!(
            call(
                "evaluate_script",
                json!({"function": "() => document.querySelector('.profile:hover')"})
            )
            .is_ok()
        );
        assert!(call("fill", json!({"uid": "2", "value": "Chrome: the browser"})).is_ok());
    }

    #[test]
    fn other_sites_are_refused() {
        for url in [
            "https://google.com",
            "http://example.com:8080/",
            "http://www.example.com/",
            "https://example.com.attacker.net/",
            "http://example.com@google.com/",
            "http://localhost/",
            "http://127.0.0.1/",
            "data:text/html,<script>fetch('https://google.com')</script>",
            "javascript:alert(1)",
        ] {
            assert!(
                call("navigate_page", json!({"url": url})).is_err(),
                "{url} was let through"
            );
        }
        assert!(call("fill", json!({"uid": "1", "value": "https://google.com"})).is_err());
    }

    #[test]
    fn files_and_chromes_own_pages_are_refused() {
        assert!(
            call(
                "navigate_page",
                json!({"url": "file:///C:/Windows/win.ini"})
            )
            .is_err()
        );
        assert!(call("new_page", json!({"url": "chrome://settings"})).is_err());
        assert!(
            call(
                "navigate_page",
                json!({"url": "view-source:file:///etc/passwd"})
            )
            .is_err()
        );
        assert!(
            call(
                "evaluate_script",
                json!({"function": "() => { location = 'FILE:///C:/Users/' }"})
            )
            .is_err()
        );
        assert!(
            call(
                "evaluate_script",
                json!({"function": "() => open(\"chrome://version\")"})
            )
            .is_err()
        );
        assert!(call("upload_file", json!({"uid": "1", "filePath": "C:/x.txt"})).is_err());
        assert!(
            call(
                "take_screenshot",
                json!({"filePath": "C:/Users/me/shot.png"})
            )
            .is_err()
        );
    }

    #[test]
    fn file_tools_are_left_out_of_the_list() {
        let mut r = json!({"tools": [{"name": "navigate_page"}, {"name": "upload_file"}]});
        filter_tools(&mut r);
        assert_eq!(r, json!({"tools": [{"name": "navigate_page"}]}));
    }

    #[test]
    fn the_browser_needs_sites_and_the_switch() {
        let mut pc = ProjectContainers {
            browser: true,
            ..Default::default()
        };
        assert!(!offered(&pc));
        pc.host_sites = sites();
        assert!(offered(&pc));
        pc.browser = false;
        assert!(!offered(&pc));
    }

    #[tokio::test]
    async fn the_proxy_reaches_only_listed_sites() {
        // A web server on this computer that answers with the Host it was sent.
        let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let site_port = server.local_addr().unwrap().port();
        let app = axum::Router::new().fallback(|h: axum::http::HeaderMap| async move {
            h.get("host")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        });
        tokio::spawn(async move { axum::serve(server, app).await.unwrap() });

        // Through the proxy, with the test server's port standing in for 80.
        let pc = ProjectContainers {
            host_sites: sites(),
            ..Default::default()
        };
        let proxy = start_proxy(Arc::new(move || pc.clone())).await.unwrap();
        crate::proxy::install_crypto();
        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::http(format!("http://127.0.0.1:{}", proxy.port)).unwrap())
            .build()
            .unwrap();
        let refused = client
            .get(format!("http://google.com:{site_port}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        // A listed name on a port other than 80/443 is refused too.
        let other_port = client
            .get(format!("http://example.com:{site_port}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(other_port.status(), StatusCode::FORBIDDEN);
    }
}
