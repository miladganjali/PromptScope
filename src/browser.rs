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
use crate::local::{Site, simple, site_listed, site_refusal, sites_text};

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
    refused: LastRefusal,
}

type LastRefusal = Arc<std::sync::Mutex<Option<String>>>;

impl SitesProxy {
    /// Why it last refused a site of the user's, once. Chrome shows no text for a refused https page
    /// (a redirect to a site that is not listed, say), only ERR_TUNNEL_CONNECTION_FAILED.
    pub fn take_refusal(&self) -> Option<String> {
        self.refused
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }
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
    let refused = LastRefusal::default();
    let last = refused.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let (load, last) = (load.clone(), last.clone());
            tokio::spawn(async move {
                let svc = service_fn(move |req| {
                    let (load, last) = (load.clone(), last.clone());
                    async move { Ok::<_, Infallible>(proxy_request(load, last, req).await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .with_upgrades()
                    .await;
            });
        }
    });
    Ok(SitesProxy {
        port,
        task,
        refused,
    })
}

async fn proxy_request(
    load: Arc<dyn Fn() -> ProjectContainers + Send + Sync>,
    last: LastRefusal,
    req: Request<Incoming>,
) -> Response<Body> {
    let sites = tokio::task::spawn_blocking(move || load().host_sites)
        .await
        .unwrap_or_default();
    let connect = req.method() == Method::CONNECT;
    let Some(authority) = req.uri().authority().map(|a| a.to_string()) else {
        return simple(
            StatusCode::BAD_REQUEST,
            "PromptScope: a proxy request needs a host",
        );
    };
    let (host, port) = crate::mitm::split_authority(&authority, if connect { 443 } else { 80 });
    if !site_listed(&sites, &host, port) {
        let why = refused(&site_refusal(&sites, &host, port));
        // Only a site of the user's: Chrome itself asks for Google's servers now and then.
        if sites.iter().any(|s| s.name == host) || crate::local::hosts_file_sites().contains(&host)
        {
            *last.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.clone());
        }
        return simple(StatusCode::FORBIDDEN, &why);
    }
    if !connect {
        return match crate::local::site_client(&host, port) {
            Ok(client) => crate::local::to_site(&client, req, &host, port, false).await,
            Err(e) => simple(StatusCode::BAD_GATEWAY, &format!("PromptScope: {e}")),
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

fn refused(why: &str) -> String {
    format!("PromptScope: this browser may open only the user's local sites: {why}")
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
// The user's DevTools comments, passed to the agent
//
// The user points at a part of the page by leaving a comment on it in DevTools. An agent
// gets comments only when it asks (`get_devtools_comments`), and an agent that finished its
// turn asks nothing. So PromptScope looks for new comments itself (`plugins.rs`) and types a
// line about them into the agent's terminal, as the user would, which starts its next turn.

/// How often PromptScope looks for new comments.
pub const COMMENT_POLL: std::time::Duration = std::time::Duration::from_secs(2);
/// How long the user must stop commenting before the comments go to the agent: a burst of
/// comments arrives as one message.
pub const COMMENT_QUIET: std::time::Duration = std::time::Duration::from_secs(10);

/// One comment thread, as `get_devtools_comments` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub thread: String,
    pub text: String,
    pub element: Option<String>,
    pub request: Option<String>,
}

/// The page ids and addresses in a `list_pages` answer ("2: Title (http://…) [selected]").
pub fn pages(text: &str) -> Vec<(u64, String)> {
    text.lines()
        .filter_map(|l| {
            let (id, rest) = l.split_once(": ")?;
            let id = id.trim().parse().ok()?;
            let rest = rest.trim_end().trim_end_matches("[selected]").trim_end();
            let url = rest
                .strip_suffix(')')
                .and_then(|r| r.rsplit_once('('))
                .map(|(_, u)| u.to_string())
                .unwrap_or_else(|| rest.to_string());
            Some((id, url))
        })
        .collect()
}

/// The threads in a `get_devtools_comments` answer.
pub fn comments(text: &str) -> Vec<Comment> {
    let mut out: Vec<Comment> = vec![];
    for line in text.lines() {
        let line = line.trim();
        if let Some(id) = line.strip_prefix("### Thread: ") {
            out.push(Comment {
                thread: id.trim().to_string(),
                text: String::new(),
                element: None,
                request: None,
            });
        } else if let Some(c) = out.last_mut() {
            if let Some(t) = line.strip_prefix("- Comment: ") {
                c.text = t.trim().to_string();
            } else if let Some(u) = line.strip_prefix("- Related element uid: ") {
                c.element = Some(u.trim().to_string());
            } else if let Some(r) = line.strip_prefix("- Related network reqid: ") {
                c.request = Some(r.trim().to_string());
            }
        }
    }
    out
}

/// The line typed into the agent's terminal for new comments on a page.
pub fn comments_message(page_id: u64, url: &str, comments: &[Comment]) -> String {
    let short = |s: &str, max: usize| -> String {
        let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if one.chars().count() > max {
            format!("{}…", one.chars().take(max - 1).collect::<String>())
        } else {
            one
        }
    };
    let listed: Vec<String> = comments
        .iter()
        .take(5)
        .map(|c| {
            let on = match (&c.element, &c.request) {
                (Some(e), _) => format!(" (on element uid {})", short(e, 40)),
                (None, Some(r)) => format!(" (on network request {})", short(r, 40)),
                _ => String::new(),
            };
            format!("\"{}\"{on}", short(&c.text, 300))
        })
        .collect();
    let more = comments.len().saturating_sub(listed.len());
    format!(
        "[PromptScope] I left {} in DevTools on {}: {}{}. Call get_devtools_comments with pageId {page_id} and includeTransmitted: true to get them with their elements, look at each part in the page, fix it in /workspace, check the page again, then resolve_devtools_comment with a one-line reply.",
        if comments.len() == 1 {
            "a comment".to_string()
        } else {
            format!("{} comments", comments.len())
        },
        short(url, 200),
        listed.join("; "),
        if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        },
    )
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
pub fn check_call(params: &Value, sites: &[Site]) -> Result<(), String> {
    let tool = params["name"].as_str().unwrap_or("");
    if FILE_TOOLS.contains(&tool) {
        return Err(format!(
            "PromptScope: `{tool}` reads files on the user's computer, which this browser may not do."
        ));
    }
    check_value(params.get("arguments").unwrap_or(&Value::Null), "", sites)
}

fn check_value(v: &Value, key: &str, sites: &[Site]) -> Result<(), String> {
    match v {
        Value::String(s) => check_string(key, s, sites),
        Value::Array(items) => items.iter().try_for_each(|i| check_value(i, key, sites)),
        Value::Object(map) => map.iter().try_for_each(|(k, v)| check_value(v, k, sites)),
        _ => Ok(()),
    }
}

fn check_string(key: &str, s: &str, sites: &[Site]) -> Result<(), String> {
    let key = key.to_ascii_lowercase();
    if key.contains("path") || matches!(key.as_str(), "file" | "dir" | "directory" | "folder") {
        return Err(format!(
            "PromptScope: this browser may not read or write files on the user's computer (`{key}`). Screenshots come back in the answer; leave out the file path."
        ));
    }
    if (key.contains("url") || looks_like_url(s)) && !url_allowed(s, sites) {
        return Err(refused(&url_refusal(s.trim(), sites)));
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

/// Why a URL is refused: for a web page, what the user can change.
fn url_refusal(url: &str, sites: &[Site]) -> String {
    let parsed = reqwest::Url::parse(url)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"));
    match parsed.as_ref().and_then(|u| u.host_str()) {
        Some(host) => {
            let port = parsed.as_ref().and_then(|u| u.port_or_known_default());
            site_refusal(sites, host, port.unwrap_or(0))
        }
        None => format!("{url} is not one of them ({}).", sites_text(sites)),
    }
}

/// An http(s) URL of a listed site on a port allowed for it, or a blank page.
fn url_allowed(s: &str, sites: &[Site]) -> bool {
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

    fn sites() -> Vec<Site> {
        vec!["example.com".into()]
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
    fn pages_and_comments_are_read_from_the_answers() {
        let list = "## Pages\n1: about:blank\n2: Login (x) (http://example.com/login) [selected]\n";
        assert_eq!(
            pages(list),
            vec![
                (1, "about:blank".to_string()),
                (2, "http://example.com/login".to_string())
            ]
        );
        let found = "Found 2 DevTools comment thread(s):\n\n### Thread: comment-1\n- Comment: can u see this\n- Related element uid: 1_23\n\n### Thread: comment-2\n- Comment: slow\n- Related network reqid: 7\n";
        let c = comments(found);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].text, "can u see this");
        assert_eq!(c[0].element.as_deref(), Some("1_23"));
        assert_eq!(c[1].request.as_deref(), Some("7"));
        assert!(comments("No open DevTools comments found.").is_empty());
        let m = comments_message(2, "http://example.com/requests", &c);
        assert!(
            m.contains("\"can u see this\" (on element uid 1_23)"),
            "{m}"
        );
        assert!(
            m.contains("pageId 2") && m.contains("includeTransmitted: true"),
            "{m}"
        );
        assert!(!m.contains('\n'));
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

        let site = Site {
            name: "example.com".into(),
            ports: vec![site_port],
        };
        let pc = ProjectContainers {
            host_sites: vec![site],
            ..Default::default()
        };
        let proxy = start_proxy(Arc::new(move || pc.clone())).await.unwrap();
        crate::proxy::install_crypto();
        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::http(format!("http://127.0.0.1:{}", proxy.port)).unwrap())
            .build()
            .unwrap();
        let get = |url: String| {
            let client = client.clone();
            async move {
                let r = client.get(url).send().await.unwrap();
                (r.status(), r.text().await.unwrap())
            }
        };
        // The site answers on the port allowed for it, by its name.
        let (status, body) = get(format!("http://example.com:{site_port}/")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, format!("example.com:{site_port}"));
        assert!(proxy.take_refusal().is_none());
        // Another site, and the site on another port, are refused with what to change.
        let (status, body) = get(format!("http://google.com:{site_port}/")).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(
            body.contains("google.com is not in the project's local sites"),
            "{body}"
        );
        assert!(proxy.take_refusal().is_none(), "not a site of the user's");
        let page = client.get("http://example.com/").send().await.unwrap();
        assert_eq!(page.headers()["content-type"], "text/plain; charset=utf-8");
        proxy.take_refusal();
        let (status, body) = get("http://example.com/".into()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(
            body.contains("port 80 is not allowed for example.com"),
            "{body}"
        );
        assert_eq!(proxy.take_refusal(), Some(body));
        assert!(proxy.take_refusal().is_none());
    }
}
