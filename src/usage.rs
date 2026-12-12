//! Usage and cost per session and per project, from the captures in a log folder.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use crate::capture::{Meta, load_normalised};
use crate::prices::Prices;

/// Calls further apart than this start a new session, for agents that send no session id.
pub const SESSION_GAP: Duration = Duration::minutes(30);

/// Headers agents use for their session id, in the order they are tried.
const SESSION_HEADERS: &[&str] = &[
    "x-claude-code-session-id",
    "session_id",
    "session-id",
    "x-session-id",
    "conversation_id",
    "conversation-id",
];

/// Tokens of one or more calls, split the way providers price them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    /// Input that was not read from the cache.
    pub input: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl Tokens {
    pub fn add(&mut self, o: Tokens) {
        self.input += o.input;
        self.cache_write += o.cache_write;
        self.cache_read += o.cache_read;
        self.output += o.output;
    }

    pub fn total(&self) -> u64 {
        self.input + self.cache_write + self.cache_read + self.output
    }

    /// The prompt: everything that went in.
    pub fn prompt(&self) -> u64 {
        self.input + self.cache_write + self.cache_read
    }
}

/// The tokens in a provider's usage object (Anthropic, OpenAI chat or responses, Gemini).
pub fn tokens(u: &Value) -> Tokens {
    let n = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    if u.get("promptTokenCount").is_some() {
        let cached = n(u, "cachedContentTokenCount");
        return Tokens {
            input: n(u, "promptTokenCount").saturating_sub(cached),
            cache_write: 0,
            cache_read: cached,
            output: n(u, "candidatesTokenCount") + n(u, "thoughtsTokenCount"),
        };
    }
    if u.get("prompt_tokens").is_some() {
        let cached = u
            .get("prompt_tokens_details")
            .map(|d| n(d, "cached_tokens"))
            .unwrap_or(0);
        return Tokens {
            input: n(u, "prompt_tokens").saturating_sub(cached),
            cache_write: 0,
            cache_read: cached,
            output: n(u, "completion_tokens"),
        };
    }
    if let Some(d) = u.get("input_tokens_details") {
        let cached = n(d, "cached_tokens");
        return Tokens {
            input: n(u, "input_tokens").saturating_sub(cached),
            cache_write: 0,
            cache_read: cached,
            output: n(u, "output_tokens"),
        };
    }
    Tokens {
        input: n(u, "input_tokens"),
        cache_write: n(u, "cache_creation_input_tokens"),
        cache_read: n(u, "cache_read_input_tokens"),
        output: n(u, "output_tokens"),
    }
}

/// A capture's tokens: from its meta, else read back from its response (captures made
/// before the usage was recorded), else the plain counts.
pub fn capture_tokens(dir: &Path, m: &Meta) -> Tokens {
    if let Some(u) = &m.usage {
        return tokens(u);
    }
    if let Some(u) = load_normalised(dir, m).ok().and_then(|n| n.response.usage) {
        return tokens(&u);
    }
    Tokens {
        input: m.input_tokens.unwrap_or(0),
        output: m.output_tokens.unwrap_or(0),
        ..Default::default()
    }
}

/// The session id the agent sent with the call, if any.
pub fn session_id(m: &Meta) -> Option<String> {
    SESSION_HEADERS.iter().find_map(|h| {
        m.request_headers
            .iter()
            .find(|(k, v)| k.eq_ignore_ascii_case(h) && !v.trim().is_empty() && !v.contains('*'))
            .map(|(_, v)| v.trim().to_string())
    })
}

/// One call, as the usage index keeps it.
#[derive(Debug, Clone)]
pub struct Call {
    pub base: String,
    pub started_at: DateTime<Utc>,
    pub agent: String,
    pub project: Option<String>,
    pub model: Option<String>,
    /// The session id the agent sent, if any.
    pub session_id: Option<String>,
    pub tokens: Tokens,
    /// The named account the call was made with; `None` is the usual sign-in.
    pub account: Option<String>,
}

impl Call {
    /// From a capture's meta; reads its response only for captures older than the usage field.
    pub fn from_meta(dir: &Path, m: &Meta) -> Self {
        Self::with_tokens(m, capture_tokens(dir, m))
    }

    pub fn with_tokens(m: &Meta, tokens: Tokens) -> Self {
        Self {
            base: m.base.clone(),
            started_at: m.started_at,
            agent: m.agent.clone(),
            project: m.project.clone(),
            model: m.model.clone(),
            session_id: session_id(m),
            tokens,
            account: m.account.clone(),
        }
    }
}

/// One account's share of the calls.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccountUsage {
    /// `None` is the usual sign-in.
    pub account: Option<String>,
    pub calls: usize,
    pub tokens: Tokens,
    pub cost: f64,
}

/// Calls, tokens and cost per account, the most expensive first.
pub fn by_account(calls: &[Call], prices: &Prices) -> Vec<AccountUsage> {
    let mut map: BTreeMap<Option<String>, AccountUsage> = BTreeMap::new();
    for c in calls {
        let a = map
            .entry(c.account.clone())
            .or_insert_with(|| AccountUsage {
                account: c.account.clone(),
                ..Default::default()
            });
        a.calls += 1;
        a.tokens.add(c.tokens);
        a.cost += call_cost(prices, c.model.as_deref(), c.tokens).unwrap_or(0.0);
    }
    let mut out: Vec<AccountUsage> = map.into_values().collect();
    out.sort_by(|a, b| {
        b.cost
            .total_cmp(&a.cost)
            .then(b.tokens.total().cmp(&a.tokens.total()))
    });
    out
}

/// The session key of each call, in the same order: the agent's session id, or, without
/// one, the agent, project and start of a run of calls less than `SESSION_GAP` apart.
pub fn session_keys(calls: &[Call]) -> Vec<String> {
    let mut order: Vec<usize> = (0..calls.len()).collect();
    order.sort_by_key(|&i| calls[i].started_at);
    let mut keys = vec![String::new(); calls.len()];
    // (agent, project) → (key, last call) of the current run without an id.
    let mut runs: BTreeMap<(String, Option<String>), (String, DateTime<Utc>)> = BTreeMap::new();
    for i in order {
        let m = &calls[i];
        if let Some(id) = &m.session_id {
            keys[i] = id.clone();
            continue;
        }
        let group = (m.agent.clone(), m.project.clone());
        let key = match runs.get(&group) {
            Some((key, last)) if m.started_at - *last <= SESSION_GAP => key.clone(),
            _ => format!("{}·{}", m.agent, m.started_at.format("%Y-%m-%dT%H:%M:%S")),
        };
        runs.insert(group, (key.clone(), m.started_at));
        keys[i] = key;
    }
    keys
}

#[derive(Debug, Clone, Default)]
pub struct SessionUsage {
    pub key: String,
    /// True when the key is the agent's own session id.
    pub agent_id: bool,
    pub agent: String,
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    pub calls: usize,
    pub models: Vec<String>,
    pub tokens: Tokens,
    /// Cost of the calls with a known price.
    pub cost: f64,
    /// Models with no price; their calls are not in `cost`.
    pub unpriced: Vec<String>,
    /// The captures (`Meta::base`) in the session.
    pub bases: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ProjectUsage {
    /// None for captures made before the project was recorded.
    pub project: Option<String>,
    /// Newest first.
    pub sessions: Vec<SessionUsage>,
    pub calls: usize,
    pub tokens: Tokens,
    pub cost: f64,
    pub unpriced: Vec<String>,
}

/// What one call would cost on the API, or None when its model has no price.
pub fn call_cost(prices: &Prices, model: Option<&str>, t: Tokens) -> Option<f64> {
    let price = prices.find(model?)?;
    let r = price.rate_for(t.prompt());
    Some(
        (t.input as f64 * r.input
            + t.cache_write as f64 * r.cache_write
            + t.cache_read as f64 * r.cache_read
            + t.output as f64 * r.output)
            / 1_000_000.0,
    )
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

/// Usage per project (the most expensive first, "not recorded" last) and per session, for
/// calls since `since` (all when None).
pub fn summarize(
    calls: &[Call],
    since: Option<DateTime<Utc>>,
    prices: &Prices,
) -> Vec<ProjectUsage> {
    let keys = session_keys(calls);
    let mut projects: BTreeMap<Option<String>, BTreeMap<String, SessionUsage>> = BTreeMap::new();
    let mut model_calls: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (c, key) in calls.iter().zip(keys) {
        let m = c;
        if since.is_some_and(|s| m.started_at < s) {
            continue;
        }
        let s = projects
            .entry(m.project.clone())
            .or_default()
            .entry(key.clone())
            .or_insert_with(|| SessionUsage {
                agent_id: m.session_id.is_some(),
                key,
                agent: m.agent.clone(),
                ..Default::default()
            });
        s.start = Some(s.start.map_or(m.started_at, |t| t.min(m.started_at)));
        s.end = Some(s.end.map_or(m.started_at, |t| t.max(m.started_at)));
        s.calls += 1;
        s.bases.push(m.base.clone());
        s.tokens.add(c.tokens);
        let model = m.model.as_deref().unwrap_or("?");
        push_unique(&mut s.models, model);
        *model_calls
            .entry((s.key.clone(), model.to_string()))
            .or_default() += 1;
        match call_cost(prices, m.model.as_deref(), c.tokens) {
            Some(cost) => s.cost += cost,
            None => push_unique(&mut s.unpriced, model),
        }
    }
    let mut out: Vec<ProjectUsage> = projects
        .into_iter()
        .map(|(project, sessions)| {
            let mut sessions: Vec<SessionUsage> = sessions.into_values().collect();
            for s in &mut sessions {
                // The model with the most calls first: the one doing the work.
                let n = |m: &String| {
                    model_calls
                        .get(&(s.key.clone(), m.clone()))
                        .copied()
                        .unwrap_or(0)
                };
                s.models.sort_by_key(|m| std::cmp::Reverse(n(m)));
            }
            sessions.sort_by_key(|s| std::cmp::Reverse(s.start));
            let mut p = ProjectUsage {
                project,
                ..Default::default()
            };
            for s in &sessions {
                p.calls += s.calls;
                p.tokens.add(s.tokens);
                p.cost += s.cost;
                for u in &s.unpriced {
                    push_unique(&mut p.unpriced, u);
                }
            }
            p.sessions = sessions;
            p
        })
        .collect();
    out.sort_by(|a, b| {
        a.project
            .is_none()
            .cmp(&b.project.is_none())
            .then(b.cost.total_cmp(&a.cost))
    });
    out
}

/// How many projects get their own colour in the chart; the rest are "Other".
pub const CHART_SERIES: usize = 4;

/// The width of one bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Hour,
    Day,
    Week,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bucket {
    /// Local time the bar starts.
    pub start: chrono::NaiveDateTime,
    /// Per series, in `Chart::series` order.
    pub cost: Vec<f64>,
    pub tokens: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelUsage {
    pub model: String,
    pub calls: usize,
    pub tokens: u64,
    /// None when the model has no price.
    pub cost: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chart {
    pub step: Step,
    /// The projects with their own colour (None: project not recorded), then "Other" when
    /// there are more.
    pub series: Vec<Option<String>>,
    pub other: bool,
    pub buckets: Vec<Bucket>,
    /// Most expensive first.
    pub models: Vec<ModelUsage>,
}

/// Bars over time per project, and totals per model, for calls since `since` up to `now`
/// (local time). `projects` is the order of `summarize`'s result, so colours follow it.
pub fn chart(
    calls: &[Call],
    since: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    projects: &[Option<String>],
    prices: &Prices,
) -> Chart {
    use chrono::{Datelike, Duration, Local, NaiveDateTime, Timelike};
    let local = |t: DateTime<Utc>| t.with_timezone(&Local).naive_local();
    let calls: Vec<&Call> = calls
        .iter()
        .filter(|c| since.is_none_or(|s| c.started_at >= s))
        .collect();
    let first = since
        .or_else(|| calls.iter().map(|c| c.started_at).min())
        .unwrap_or(now);
    let (from, to) = (local(first), local(now.max(first)));
    let days = (to.date() - from.date()).num_days();
    let step = if days < 1 && since.is_some() {
        Step::Hour
    } else if days <= 92 {
        Step::Day
    } else {
        Step::Week
    };
    let floor = |t: NaiveDateTime| -> NaiveDateTime {
        match step {
            Step::Hour => t.date().and_hms_opt(t.hour(), 0, 0).unwrap_or(t),
            Step::Day => t.date().and_hms_opt(0, 0, 0).unwrap_or(t),
            Step::Week => {
                let d = t.date() - Duration::days(t.date().weekday().num_days_from_monday() as i64);
                d.and_hms_opt(0, 0, 0).unwrap_or(t)
            }
        }
    };
    let width = match step {
        Step::Hour => Duration::hours(1),
        Step::Day => Duration::days(1),
        Step::Week => Duration::days(7),
    };
    let start = floor(from);
    let n = (((floor(to) - start).num_minutes() / width.num_minutes()) + 1).clamp(1, 2000) as usize;

    let series: Vec<Option<String>> = projects.iter().take(CHART_SERIES).cloned().collect();
    let other = projects.len() > CHART_SERIES;
    let lanes = series.len() + other as usize;
    let mut buckets: Vec<Bucket> = (0..n)
        .map(|i| Bucket {
            start: start + width * i as i32,
            cost: vec![0.0; lanes],
            tokens: vec![0; lanes],
        })
        .collect();
    let mut models: BTreeMap<String, ModelUsage> = BTreeMap::new();
    for c in calls {
        let i = ((floor(local(c.started_at)) - start).num_minutes() / width.num_minutes())
            .clamp(0, n as i64 - 1) as usize;
        let lane = series
            .iter()
            .position(|p| *p == c.project)
            .unwrap_or(lanes.saturating_sub(1));
        let cost = call_cost(prices, c.model.as_deref(), c.tokens);
        if lanes > 0 {
            buckets[i].cost[lane] += cost.unwrap_or(0.0);
            buckets[i].tokens[lane] += c.tokens.total();
        }
        let name = c.model.clone().unwrap_or_else(|| "?".into());
        let m = models.entry(name.clone()).or_insert(ModelUsage {
            model: name,
            calls: 0,
            tokens: 0,
            cost: Some(0.0),
        });
        m.calls += 1;
        m.tokens += c.tokens.total();
        m.cost = match (m.cost, cost) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };
    }
    let mut models: Vec<ModelUsage> = models.into_values().collect();
    models.sort_by(|a, b| {
        b.cost
            .unwrap_or(-1.0)
            .total_cmp(&a.cost.unwrap_or(-1.0))
            .then(b.tokens.cmp(&a.tokens))
    });
    Chart {
        step,
        series,
        other,
        buckets,
        models,
    }
}

/// `$0.0123`, `$1.23`, `$123`.
pub fn money(v: f64) -> String {
    if v == 0.0 {
        "$0".into()
    } else if v < 0.0001 {
        "< $0.0001".into()
    } else if v < 0.01 {
        format!("${v:.4}")
    } else if v < 100.0 {
        format!("${v:.2}")
    } else {
        format!("${v:.0}")
    }
}

/// `950`, `12.3K`, `4.56M`.
pub fn count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}K", n as f64 / 1e3),
        _ => format!("{:.2}M", n as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::WireFormat;
    use serde_json::json;

    #[test]
    fn tokens_are_split_for_each_format() {
        let a = json!({"input_tokens": 10, "cache_creation_input_tokens": 200, "cache_read_input_tokens": 3000, "output_tokens": 40});
        assert_eq!(
            tokens(&a),
            Tokens {
                input: 10,
                cache_write: 200,
                cache_read: 3000,
                output: 40
            }
        );
        let chat = json!({"prompt_tokens": 1000, "completion_tokens": 50, "prompt_tokens_details": {"cached_tokens": 800}});
        assert_eq!(
            tokens(&chat),
            Tokens {
                input: 200,
                cache_write: 0,
                cache_read: 800,
                output: 50
            }
        );
        let resp = json!({"input_tokens": 1000, "input_tokens_details": {"cached_tokens": 600}, "output_tokens": 70, "total_tokens": 1070});
        assert_eq!(
            tokens(&resp),
            Tokens {
                input: 400,
                cache_write: 0,
                cache_read: 600,
                output: 70
            }
        );
        let gem = json!({"promptTokenCount": 500, "cachedContentTokenCount": 100, "candidatesTokenCount": 30, "thoughtsTokenCount": 20});
        assert_eq!(
            tokens(&gem),
            Tokens {
                input: 400,
                cache_write: 0,
                cache_read: 100,
                output: 50
            }
        );
    }

    fn meta(
        at: &str,
        agent: &str,
        session: Option<&str>,
        project: Option<&str>,
        model: &str,
    ) -> Meta {
        let mut headers = vec![("user-agent".to_string(), "x".to_string())];
        if let Some(s) = session {
            headers.push(("x-claude-code-session-id".into(), s.into()));
        }
        Meta {
            base: at.into(),
            agent: agent.into(),
            method: "POST".into(),
            url: "/v1/messages".into(),
            status: 200,
            duration_ms: 1,
            started_at: at.parse().unwrap(),
            format: WireFormat::Anthropic,
            model: Some(model.into()),
            input_tokens: None,
            output_tokens: None,
            request_bytes: 0,
            request_headers: headers,
            project: project.map(String::from),
            usage: None,
            account: None,
        }
    }

    fn call(m: Meta, t: Tokens) -> Call {
        Call::with_tokens(&m, t)
    }

    #[test]
    fn sessions_come_from_the_header_or_the_time_gap() {
        let t = Tokens {
            input: 1,
            ..Default::default()
        };
        let calls = vec![
            call(
                meta(
                    "2026-12-10T10:00:00Z",
                    "sandbox",
                    Some("s1"),
                    Some("p"),
                    "m",
                ),
                t,
            ),
            call(
                meta(
                    "2026-12-10T10:05:00Z",
                    "sandbox",
                    Some("s2"),
                    Some("p"),
                    "m",
                ),
                t,
            ),
            call(
                meta(
                    "2026-12-10T12:00:00Z",
                    "sandbox",
                    Some("s1"),
                    Some("p"),
                    "m",
                ),
                t,
            ),
            call(
                meta("2026-12-10T10:00:00Z", "codex", None, Some("p"), "m"),
                t,
            ),
            call(
                meta("2026-12-10T10:20:00Z", "codex", None, Some("p"), "m"),
                t,
            ),
            call(
                meta("2026-12-10T11:30:00Z", "codex", None, Some("p"), "m"),
                t,
            ),
        ];
        let k = session_keys(&calls);
        assert_eq!(k[0], "s1");
        assert_eq!(k[1], "s2");
        assert_eq!(
            k[2], "s1",
            "the same id stays one session, however long the pause"
        );
        assert_eq!(k[3], k[4], "20 minutes apart: the same session");
        assert_ne!(k[4], k[5], "70 minutes apart: a new session");
    }

    #[test]
    fn projects_and_sessions_add_up_with_their_cost() {
        let t = Tokens {
            input: 1_000_000,
            cache_write: 0,
            cache_read: 1_000_000,
            output: 100_000,
        };
        let calls = vec![
            call(
                meta(
                    "2026-12-10T10:00:00Z",
                    "sandbox",
                    Some("s1"),
                    Some("D:\\a"),
                    "claude-opus-5-5",
                ),
                t,
            ),
            call(
                meta(
                    "2026-12-10T10:01:00Z",
                    "sandbox",
                    Some("s1"),
                    Some("D:\\a"),
                    "claude-opus-5-5",
                ),
                t,
            ),
            call(
                meta(
                    "2026-12-10T10:02:00Z",
                    "sandbox",
                    Some("s3"),
                    Some("D:\\a"),
                    "mystery-1",
                ),
                t,
            ),
            call(
                meta(
                    "2026-12-09T10:00:00Z",
                    "sandbox",
                    Some("old"),
                    None,
                    "claude-opus-5-5",
                ),
                t,
            ),
        ];
        let all = summarize(&calls, None, &Prices::default());
        assert_eq!(all.len(), 2);
        let a = &all[0];
        assert_eq!(a.project.as_deref(), Some("D:\\a"));
        assert_eq!(a.calls, 3);
        assert_eq!(a.sessions.len(), 2);
        // Opus 5.5: $4 input + $0.20 cache read + $20 × 0.1 output = $6.20 per call.
        assert!((a.cost - 12.40).abs() < 1e-9, "{}", a.cost);
        assert_eq!(a.unpriced, vec!["mystery-1"]);
        assert_eq!(
            a.sessions.iter().find(|s| s.key == "s1").unwrap().models,
            ["claude-opus-5-5"]
        );
        assert_eq!(all[1].project, None, "not recorded comes last");

        let today = summarize(
            &calls,
            Some("2026-12-10T00:00:00Z".parse().unwrap()),
            &Prices::default(),
        );
        assert_eq!(today.len(), 1);
    }

    #[test]
    fn chart_puts_calls_in_days_and_projects() {
        let t = Tokens {
            input: 1_000_000,
            ..Default::default()
        };
        let calls = vec![
            call(
                meta(
                    "2026-12-08T12:00:00Z",
                    "sandbox",
                    Some("s1"),
                    Some("a"),
                    "claude-opus-5-5",
                ),
                t,
            ),
            call(
                meta(
                    "2026-12-10T12:00:00Z",
                    "sandbox",
                    Some("s2"),
                    Some("b"),
                    "claude-opus-5-5",
                ),
                t,
            ),
            call(
                meta(
                    "2026-12-10T13:00:00Z",
                    "sandbox",
                    Some("s2"),
                    Some("b"),
                    "mystery-1",
                ),
                t,
            ),
        ];
        let now: DateTime<Utc> = "2026-12-10T18:00:00Z".parse().unwrap();
        let projects = [Some("a".to_string()), Some("b".to_string())];
        let c = chart(&calls, None, now, &projects, &Prices::default());
        assert_eq!(c.step, Step::Day);
        assert_eq!(
            c.buckets.len(),
            3,
            "Dec 8, 9 and 10, the empty day included"
        );
        assert_eq!(c.buckets[0].cost, vec![4.0, 0.0]);
        assert_eq!(c.buckets[1].cost, vec![0.0, 0.0]);
        assert_eq!(c.buckets[2].cost, vec![0.0, 4.0]);
        assert_eq!(c.buckets[2].tokens, vec![0, 2_000_000]);
        assert_eq!(c.models[0].model, "claude-opus-5-5");
        assert_eq!(c.models[0].cost, Some(8.0));
        assert_eq!(c.models[1].cost, None, "no price");

        let today = chart(
            &calls,
            Some("2026-12-10T00:00:00Z".parse().unwrap()),
            now,
            &projects,
            &Prices::default(),
        );
        assert_eq!(today.step, Step::Hour);
        assert_eq!(
            today
                .buckets
                .iter()
                .map(|b| b.tokens.iter().sum::<u64>())
                .sum::<u64>(),
            2_000_000
        );
    }

    #[test]
    fn chart_folds_extra_projects_into_other() {
        let t = Tokens {
            output: 10,
            ..Default::default()
        };
        let names = ["p1", "p2", "p3", "p4", "p5", "p6"];
        let calls: Vec<Call> = names
            .iter()
            .map(|p| {
                call(
                    meta("2026-12-10T12:00:00Z", "sandbox", Some(p), Some(p), "m"),
                    t,
                )
            })
            .collect();
        let projects: Vec<Option<String>> = names.iter().map(|p| Some(p.to_string())).collect();
        let c = chart(
            &calls,
            None,
            "2026-12-10T18:00:00Z".parse().unwrap(),
            &projects,
            &Prices::default(),
        );
        assert_eq!(c.series.len(), CHART_SERIES);
        assert!(c.other);
        assert_eq!(c.buckets[0].tokens, vec![10, 10, 10, 10, 20]);
    }

    #[test]
    fn old_meta_files_still_load() {
        let old = r#"{"base":"b","agent":"sandbox","method":"POST","url":"/v1/messages","status":200,
            "duration_ms":5,"started_at":"2026-12-09T20:24:53Z","format":"anthropic","model":"m",
            "input_tokens":5,"output_tokens":6,"request_bytes":1,"request_headers":[]}"#;
        let m: Meta = serde_json::from_str(old).unwrap();
        assert_eq!(m.project, None);
        assert_eq!(m.usage, None);
        // Without a response file, the plain counts are used.
        let t = capture_tokens(Path::new("does-not-exist"), &m);
        assert_eq!((t.input, t.output), (5, 6));
    }

    #[test]
    fn numbers_read_well() {
        assert_eq!(money(0.004), "$0.0040");
        assert_eq!(money(0.00004), "< $0.0001");
        assert_eq!(money(6.2), "$6.20");
        assert_eq!(money(1234.0), "$1234");
        assert_eq!(count(950), "950");
        assert_eq!(count(12_345), "12.3K");
        assert_eq!(count(4_560_000), "4.56M");
    }

    #[test]
    fn usage_is_split_by_account() {
        let prices = Prices::new(&[]);
        let t = Tokens {
            input: 1000,
            cache_write: 0,
            cache_read: 0,
            output: 1000,
        };
        let mut a = call(
            meta(
                "2026-01-01T10:00:00Z",
                "claude-code",
                None,
                None,
                "claude-opus-5-5",
            ),
            t,
        );
        a.account = Some("work".into());
        let mut b = a.clone();
        b.base = "b".into();
        let mut c = a.clone();
        c.base = "c".into();
        c.account = None;
        let rows = by_account(&[a, b, c], &prices);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].account.as_deref(), Some("work"));
        assert_eq!(rows[0].calls, 2);
        assert_eq!(rows[0].tokens.total(), 4000);
        assert!(rows[0].cost > rows[1].cost);
        assert_eq!(rows[1].account, None);
    }
}
