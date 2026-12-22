//! "The agent is done" and "the agent is waiting for you", from agents in the sandbox.
//!
//! The sandbox has no way to reach the user's desktop, so the agents' own hooks (Claude
//! Code's `Stop` and `Notification` hooks, Codex's `notify`) run `promptscope-notify`
//! (written by `sandbox::configure_agents`), which posts a small JSON to
//! `http://127.0.0.1:3128/notify`. The relay passes it to the intercept proxy, which hands it
//! here: a desktop notification on this computer and a line in the window.
//!
//! What arrives comes from inside the sandbox, so it is read with limits: a small body, known
//! fields only, short texts.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::projects::{self, SandboxProject};
use crate::proxy::{EventSink, ProxyEvent};

/// The largest body read. The hooks send a few hundred bytes; Codex adds the last reply.
const MAX_BODY: usize = 64 * 1024;
/// The same agent saying the same thing again within this time is one notification.
const REPEAT: Duration = Duration::from_secs(5);

/// Whether the agent finished its turn or needs the user (a permission, a question).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Done,
    Waiting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub at: DateTime<Utc>,
    pub kind: Kind,
    /// "Claude Code", "Codex".
    pub agent: String,
    /// What the agent said, for `Waiting` (e.g. "Claude needs your permission to use Bash").
    pub message: Option<String>,
    /// The project the agent works in, or else its folder's last name.
    pub project: Option<String>,
    /// The named account the agent runs with.
    pub account: Option<String>,
    /// The agent's session, or its tmux pane: which agent this is when several run.
    pub session: Option<String>,
}

impl Notice {
    pub fn title(&self) -> String {
        match self.kind {
            Kind::Done => format!("{} finished", self.agent),
            Kind::Waiting => format!("{} is waiting for you", self.agent),
        }
    }

    /// Where it runs, and what it said.
    pub fn body(&self) -> String {
        let mut parts: Vec<&str> = vec![];
        if let Some(m) = &self.message {
            parts.push(m);
        }
        let place: Vec<&str> = [self.project.as_deref(), self.account.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        let place = place.join(" · ");
        if !place.is_empty() {
            parts.push(&place);
        }
        let mut s = parts.join("\n");
        if s.is_empty() {
            s = "In the sandbox".into();
        }
        s
    }

    /// One line for the window and the command line.
    pub fn text(&self) -> String {
        format!("{}: {}", self.title(), self.body().replace('\n', " · "))
    }
}

/// Read what `promptscope-notify` sent. `None` when it is not one of its messages.
pub fn parse(body: &[u8]) -> Option<Notice> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let agent = match v["agent"].as_str()? {
        "claude" => "Claude Code",
        "codex" => "Codex",
        _ => return None,
    };
    let kind = match v["kind"].as_str()? {
        "done" => Kind::Done,
        "waiting" => Kind::Waiting,
        _ => return None,
    };
    let text = |key: &str, max: usize| {
        v[key]
            .as_str()
            .map(|s| clean(s, max))
            .filter(|s| !s.is_empty())
    };
    Some(Notice {
        at: Utc::now(),
        kind,
        agent: agent.into(),
        message: text("message", 200),
        project: text("cwd", 400).and_then(|c| {
            c.trim_end_matches('/')
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .map(|s| clean(s, 60))
        }),
        account: text("account", 40),
        session: text("session", 80).or_else(|| text("pane", 20)),
    })
}

/// The folder the agent works in, as it sent it.
fn folder(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    v["cwd"].as_str().map(str::to_string)
}

/// One line of at most `max` characters, without control characters.
fn clean(s: &str, max: usize) -> String {
    let one: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one = one.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > max {
        let mut t: String = one.chars().take(max - 1).collect();
        t.push('…');
        t
    } else {
        one
    }
}

/// Claude Code's own reminder a minute after it stopped: already said by the `Done` notice.
fn is_idle_reminder(n: &Notice) -> bool {
    n.kind == Kind::Waiting
        && n.message
            .as_deref()
            .is_some_and(|m| m.to_ascii_lowercase().contains("waiting for your input"))
}

/// Decides which notices are shown: no repeats, and no idle reminder after "finished".
#[derive(Default)]
pub struct Filter {
    last: HashMap<String, (Kind, Option<String>, Instant)>,
}

impl Filter {
    pub fn keep(&mut self, n: &Notice, now: Instant) -> bool {
        let key = format!("{}|{}", n.agent, n.session.as_deref().unwrap_or(""));
        let keep = match self.last.get(&key) {
            Some((Kind::Done, _, _)) if is_idle_reminder(n) => false,
            Some((kind, message, at)) => {
                !(*kind == n.kind && *message == n.message && now.duration_since(*at) < REPEAT)
            }
            None => true,
        };
        if keep || !is_idle_reminder(n) {
            self.last.insert(key, (n.kind, n.message.clone(), now));
        }
        self.last
            .retain(|_, (_, _, at)| now.duration_since(*at) < Duration::from_secs(24 * 3600));
        keep
    }
}

/// The terminal of the agent that last reported, in the sandbox's tmux: where PromptScope
/// types a message for it (`browser.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPane {
    /// tmux's pane id, e.g. `%3`.
    pub pane: String,
    /// The named account, whose terminals have their own tmux server.
    pub account: Option<String>,
    /// The agent finished its turn and waits at its prompt. Not while it asks for a
    /// permission or an answer: a key typed then could answer for the user.
    pub idle: bool,
}

/// The agents that reported, the last one first. A few are enough: closed ones drop out.
static LAST_PANES: Mutex<Vec<AgentPane>> = Mutex::new(vec![]);

/// The terminals of the agents that reported, if their hooks said which: the last one first.
pub fn last_agent_panes() -> Vec<AgentPane> {
    LAST_PANES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn keep_pane(list: &mut Vec<AgentPane>, p: AgentPane) {
    list.retain(|x| x.pane != p.pane || x.account != p.account);
    list.insert(0, p);
    list.truncate(20);
}

/// The pane in what `promptscope-notify` sent, checked: tmux ids only.
fn agent_pane(body: &[u8], n: &Notice) -> Option<AgentPane> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let pane = v["pane"].as_str()?;
    let digits = pane.strip_prefix('%')?;
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(AgentPane {
        pane: pane.to_string(),
        account: v["account"]
            .as_str()
            .filter(|a| crate::accounts::valid_slug(a))
            .map(str::to_string),
        idle: n.kind == Kind::Done || is_idle_reminder(n),
    })
}

/// Whether a request that reached the intercept proxy is for this module.
pub fn is_notify_request<B>(req: &Request<B>) -> bool {
    req.uri().path() == "/notify" && crate::mcp::addressed_to_relay(req)
}

pub struct Notifier {
    sink: EventSink,
    /// The projects in the sandbox, to say which one an agent works in.
    projects: Vec<SandboxProject>,
    filter: Mutex<Filter>,
}

impl Notifier {
    pub fn new(sink: EventSink, projects: Vec<SandboxProject>) -> Self {
        Self {
            sink,
            projects,
            filter: Mutex::new(Filter::default()),
        }
    }

    pub async fn handle(&self, req: Request<hyper::body::Incoming>) -> Response<Body> {
        if req.method() != Method::POST {
            return status(StatusCode::METHOD_NOT_ALLOWED);
        }
        let Ok(bytes) = axum::body::to_bytes(Body::new(req.into_body()), MAX_BODY).await else {
            return status(StatusCode::PAYLOAD_TOO_LARGE);
        };
        let Some(mut notice) = parse(&bytes) else {
            return status(StatusCode::BAD_REQUEST);
        };
        // By its name on this computer: in the sandbox the first one is just "workspace".
        if let Some(p) = folder(&bytes).and_then(|f| projects::at_path(&self.projects, &f)) {
            notice.project = Some(p.name());
        }
        if let Some(p) = agent_pane(&bytes, &notice) {
            keep_pane(&mut LAST_PANES.lock().unwrap_or_else(|e| e.into_inner()), p);
        }
        let keep = self
            .filter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keep(&notice, Instant::now());
        if keep {
            let (title, body) = (notice.title(), notice.body());
            // Showing it may wait on the desktop (D-Bus, WinRT): not on the proxy's threads.
            tokio::task::spawn_blocking(move || show_desktop(&title, &body));
            (self.sink)(ProxyEvent::AgentNotice(notice));
        }
        status(StatusCode::NO_CONTENT)
    }
}

fn status(code: StatusCode) -> Response<Body> {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = code;
    r
}

/// A notification on this computer's desktop. Failing to show one is not an error worth
/// stopping for: the window and the command line show the notice too.
pub fn show_desktop(title: &str, body: &str) {
    let mut n = notify_rust::Notification::new();
    n.summary(title).body(body);
    #[cfg(windows)]
    {
        register_app();
        n.app_id(APP_ID);
    }
    #[cfg(target_os = "linux")]
    n.appname("PromptScope");
    if let Err(e) = n.show() {
        eprintln!("PromptScope: could not show a notification: {e}");
    }
}

/// The app id PromptScope's notifications carry on Windows.
#[cfg(windows)]
pub const APP_ID: &str = "PromptScope.PromptScope";
/// Where Windows looks up an app id it has no Start menu shortcut or package for. Without
/// it, Windows keeps the notification in the notification centre but never shows it.
#[cfg(windows)]
const APP_ID_KEY: &str = r"Software\Classes\AppUserModelId\PromptScope.PromptScope";

/// Make Windows know PromptScope's app id, for the installer, the .zip and a build alike.
/// Written once per run, under the user's own registry (no administrator rights).
#[cfg(windows)]
fn register_app() {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (key, name, value) = (wide(APP_ID_KEY), wide("DisplayName"), wide("PromptScope"));
        // SAFETY: NUL-terminated UTF-16 strings that outlive the call; the size is in bytes.
        let err = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        };
        if err != 0 {
            eprintln!("PromptScope: could not register for notifications (error {err})");
        }
    });
}

/// Take the registration away again (`promptscope cleanup`, uninstall). Returns a problem to
/// report, if any.
pub fn unregister_app() -> Option<String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteTreeW};
        let key: Vec<u16> = APP_ID_KEY.encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated UTF-16 string that outlives the call.
        let err = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
        // 2: ERROR_FILE_NOT_FOUND, nothing to remove.
        if err != 0 && err != 2 {
            return Some(format!(
                r"HKEY_CURRENT_USER\{APP_ID_KEY}: could not remove it (error {err})"
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agents_pane_is_kept_only_when_it_is_a_tmux_pane() {
        let pane = |json: &str| agent_pane(json.as_bytes(), &notice(json));
        assert_eq!(
            pane(r#"{"agent":"claude","kind":"done","pane":"%3","account":"work"}"#),
            Some(AgentPane {
                pane: "%3".into(),
                account: Some("work".into()),
                idle: true
            })
        );
        let asking = pane(r#"{"agent":"claude","kind":"waiting","message":"Claude needs your permission to use Bash","pane":"%3"}"#).unwrap();
        assert!(!asking.idle, "a permission prompt is not idle");
        let reminder = pane(r#"{"agent":"claude","kind":"waiting","message":"Claude is waiting for your input","pane":"%3"}"#).unwrap();
        assert!(reminder.idle);
        assert_eq!(
            pane(r#"{"agent":"claude","kind":"done","pane":"%3; rm -rf /"}"#),
            None
        );
        assert_eq!(
            pane(r#"{"agent":"claude","kind":"done","pane":"main"}"#),
            None
        );
        assert_eq!(
            pane(r#"{"agent":"claude","kind":"done","pane":"%1","account":"../x"}"#)
                .unwrap()
                .account,
            None
        );
    }

    fn notice(json: &str) -> Notice {
        parse(json.as_bytes()).unwrap()
    }

    #[test]
    fn reads_known_fields_only() {
        let n = notice(
            r#"{"agent":"claude","kind":"waiting","message":"Claude needs your permission to use Bash",
                "cwd":"/workspace/shop","account":"work","session":"abc","extra":"x"}"#,
        );
        assert_eq!(n.title(), "Claude Code is waiting for you");
        assert_eq!(
            n.body(),
            "Claude needs your permission to use Bash\nshop · work"
        );
        assert_eq!(n.session.as_deref(), Some("abc"));
        assert!(parse(br#"{"agent":"evil","kind":"done"}"#).is_none());
        assert!(parse(br#"{"agent":"codex","kind":"shutdown"}"#).is_none());
        assert!(parse(b"not json").is_none());
    }

    #[test]
    fn texts_are_short_single_lines() {
        let long = "a".repeat(1000);
        let n = notice(&format!(
            r#"{{"agent":"codex","kind":"done","message":"line1\nline2\u0007 {long}","pane":"%3"}}"#
        ));
        let m = n.message.unwrap();
        assert!(m.starts_with("line1 line2 a"));
        assert_eq!(m.chars().count(), 200);
        assert_eq!(n.session.as_deref(), Some("%3"));
        assert_eq!(
            notice(r#"{"agent":"codex","kind":"done"}"#).body(),
            "In the sandbox"
        );
    }

    #[test]
    fn filter_drops_repeats_and_idle_reminders() {
        let mut f = Filter::default();
        let t = Instant::now();
        let done = notice(r#"{"agent":"claude","kind":"done","session":"s"}"#);
        let idle = notice(
            r#"{"agent":"claude","kind":"waiting","message":"Claude is waiting for your input","session":"s"}"#,
        );
        let perm = notice(
            r#"{"agent":"claude","kind":"waiting","message":"Claude needs your permission","session":"s"}"#,
        );
        assert!(f.keep(&done, t));
        assert!(!f.keep(&done, t + Duration::from_secs(1)));
        assert!(!f.keep(&idle, t + Duration::from_secs(60)));
        assert!(f.keep(&perm, t + Duration::from_secs(61)));
        assert!(f.keep(&done, t + Duration::from_secs(62)));
        // Another session is another agent.
        let other = notice(r#"{"agent":"claude","kind":"done","session":"t"}"#);
        assert!(f.keep(&other, t + Duration::from_secs(62)));
    }

    /// Shows a real notification: `cargo test -- --ignored shows_a_desktop_notification`.
    #[test]
    #[ignore = "shows a notification on this computer's desktop"]
    fn shows_a_desktop_notification() {
        show_desktop("Claude Code finished", "PromptScope test · RequestLogger");
    }

    #[test]
    fn route_only_for_the_relay() {
        let ok = Request::post("/notify").body(()).unwrap();
        assert!(is_notify_request(&ok));
        let relay = Request::post("http://127.0.0.1:3128/notify")
            .body(())
            .unwrap();
        assert!(is_notify_request(&relay));
        let elsewhere = Request::post("http://example.com/notify").body(()).unwrap();
        assert!(!is_notify_request(&elsewhere));
    }
}
