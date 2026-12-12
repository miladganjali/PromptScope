//! Turns one captured model call (request + response) into a normalised structure that the
//! Markdown writer and the GUI viewer both use.
//!
//! Supported wire formats, detected per request from the path and body:
//!   anthropic         POST .../v1/messages, Vertex :streamRawPredict (Claude Code, OpenCode)
//!   openai-chat       POST .../chat/completions (Copilot, Mistral Vibe, OpenCode, others)
//!   openai-responses  POST .../responses (Codex)
//!   gemini            POST ...:generateContent / :streamGenerateContent (Gemini CLI)

mod anthropic;
mod gemini;
pub mod markdown;
mod openai_chat;
mod openai_responses;

use std::io::Read;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use markdown::render_markdown;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireFormat {
    Anthropic,
    OpenaiChat,
    OpenaiResponses,
    Gemini,
}

impl WireFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenaiChat => "openai-chat",
            Self::OpenaiResponses => "openai-responses",
            Self::Gemini => "gemini",
        }
    }
}

/// One forwarded call, as the proxy saw it.
#[derive(Debug, Clone)]
pub struct Capture {
    pub agent: String,
    pub method: String,
    pub url: String,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub status: u16,
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
    pub request_body: Vec<u8>,
    pub response_body: Vec<u8>,
    /// The named account the call was made with (see `accounts`); `None` is the usual sign-in.
    pub account: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    Thinking(String),
    ToolCall {
        name: String,
        id: Option<String>,
        input: Value,
    },
    ToolResult {
        id: Option<String>,
        name: Option<String>,
        output: String,
        is_error: bool,
    },
    Other {
        label: String,
        value: Value,
    },
}

#[derive(Debug, Clone)]
pub struct Message {
    pub role: String,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone)]
pub struct Tool {
    pub name: String,
    pub kind: Option<String>,
    pub description: Option<String>,
    pub schema: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct Reply {
    pub parts: Vec<Part>,
    pub stop_reason: Option<String>,
    pub usage: Option<Value>,
    pub error: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct Normalised {
    pub model: Option<String>,
    pub system: Option<String>,
    pub tools: Vec<Tool>,
    pub messages: Vec<Message>,
    pub params: Value,
    pub response: Reply,
}

// ---------------------------------------------------------------- helpers

const SECRET_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "api-key",
    "x-goog-api-key",
    "cookie",
    "set-cookie",
    "chatgpt-account-id",
];

/// Housekeeping calls that are forwarded but not logged.
pub fn is_housekeeping_path(url: &str) -> bool {
    let l = url.to_ascii_lowercase();
    l.contains("count_tokens") || l.contains("count-tokens") || l.contains("counttokens")
}

pub fn detect_format(method: &str, url: &str, body: Option<&Value>) -> Option<WireFormat> {
    if method != "POST" || is_housekeeping_path(url) {
        return None;
    }
    let path = url.split('?').next().unwrap_or("");
    let lower = path.to_ascii_lowercase();
    if path.ends_with("/messages")
        || lower.ends_with(":streamrawpredict")
        || lower.ends_with(":rawpredict")
    {
        return Some(WireFormat::Anthropic);
    }
    if path.ends_with("/chat/completions") {
        return Some(WireFormat::OpenaiChat);
    }
    if path.ends_with("/responses") {
        return Some(WireFormat::OpenaiResponses);
    }
    if lower.ends_with(":generatecontent") || lower.ends_with(":streamgeneratecontent") {
        return Some(WireFormat::Gemini);
    }
    if body.and_then(|b| b.get("anthropic_version")).is_some() {
        return Some(WireFormat::Anthropic);
    }
    None
}

/// Hide API keys passed in the query string.
pub fn redact_url(url: &str) -> String {
    let Some((path, query)) = url.split_once('?') else {
        return url.to_string();
    };
    let q: Vec<String> = query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((k, _))
                if ["key", "api_key", "access_token"]
                    .contains(&k.to_ascii_lowercase().as_str()) =>
            {
                format!("{k}=[redacted]")
            }
            _ => pair.to_string(),
        })
        .collect();
    format!("{path}?{}", q.join("&"))
}

pub fn redact_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(k, v)| {
            if SECRET_HEADERS.contains(&k.to_ascii_lowercase().as_str()) {
                (k.clone(), "[redacted]".to_string())
            } else {
                (k.clone(), v.clone())
            }
        })
        .collect()
}

pub fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Undo content-encoding so the body is readable. Returns the input if it can't.
pub fn decode(body: &[u8], encoding: Option<&str>) -> Vec<u8> {
    let enc = encoding.unwrap_or("").trim().to_ascii_lowercase();
    let mut out = Vec::new();
    let ok = match enc.as_str() {
        "gzip" | "x-gzip" => flate2::read::GzDecoder::new(body)
            .read_to_end(&mut out)
            .is_ok(),
        "deflate" => {
            flate2::read::ZlibDecoder::new(body)
                .read_to_end(&mut out)
                .is_ok()
                || {
                    out.clear();
                    flate2::read::DeflateDecoder::new(body)
                        .read_to_end(&mut out)
                        .is_ok()
                }
        }
        "br" => brotli::Decompressor::new(body, 4096)
            .read_to_end(&mut out)
            .is_ok(),
        "zstd" => ruzstd::decoding::StreamingDecoder::new(body)
            .map(|mut d| d.read_to_end(&mut out).is_ok())
            .unwrap_or(false),
        _ => false,
    };
    if ok { out } else { body.to_vec() }
}

pub fn parse_json(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

/// Parse a Server-Sent Events stream into its JSON `data:` payloads. Empty if it isn't SSE.
pub fn parse_sse(text: &str) -> Vec<(Option<String>, Value)> {
    let normalised = text.replace("\r\n", "\n");
    let mut out = vec![];
    for block in normalised.split("\n\n") {
        let mut event = None;
        let mut data: Vec<&str> = vec![];
        for line in block.lines() {
            if let Some(e) = line.strip_prefix("event:") {
                event = Some(e.trim().to_string());
            } else if let Some(d) = line.strip_prefix("data:") {
                data.push(d.trim_start());
            }
        }
        if data.is_empty() {
            continue;
        }
        let joined = data.join("\n");
        if joined == "[DONE]" {
            continue;
        }
        if let Some(v) = parse_json(&joined) {
            out.push((event, v));
        }
    }
    out
}

/// A fenced code block that can't be broken by backticks inside the text.
pub fn fence(text: &str, lang: &str) -> String {
    let mut longest = 2;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let ticks = "`".repeat(longest + 1);
    format!(
        "{ticks}{lang}\n{}\n{ticks}",
        text.strip_suffix('\n').unwrap_or(text)
    )
}

pub(crate) fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

pub(crate) fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// Best-effort plain text from a string, array of blocks, or object with text/content.
pub(crate) fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(text_of).collect::<Vec<_>>().join("\n"),
        Value::Object(o) => {
            if let Some(t) = o.get("text").and_then(Value::as_str) {
                t.to_string()
            } else if let Some(c) = o.get("content") {
                text_of(c)
            } else {
                serde_json::to_string_pretty(v).unwrap_or_default()
            }
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Parse JSON arguments if they are JSON, else keep the raw string.
pub(crate) fn json_or_string(v: Option<&Value>) -> Value {
    match v {
        Some(Value::String(s)) => parse_json(s).unwrap_or_else(|| Value::String(s.clone())),
        Some(other) => other.clone(),
        None => Value::Null,
    }
}

pub(crate) fn omit(v: &Value, keys: &[&str]) -> Value {
    match v.as_object() {
        Some(o) => Value::Object(
            o.iter()
                .filter(|(k, _)| !keys.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<Map<_, _>>(),
        ),
        None => Value::Object(Map::new()),
    }
}

pub(crate) fn merge_text(parts: Vec<Part>) -> Vec<Part> {
    let mut out: Vec<Part> = vec![];
    for part in parts {
        match (out.last_mut(), part) {
            (Some(Part::Text(a)), Part::Text(b)) => a.push_str(&b),
            (Some(Part::Thinking(a)), Part::Thinking(b)) => a.push_str(&b),
            (_, p) => out.push(p),
        }
    }
    out
}

pub fn normalise(format: WireFormat, body: &Value, response_text: &str, url: &str) -> Normalised {
    match format {
        WireFormat::Anthropic => anthropic::normalise(body, response_text),
        WireFormat::OpenaiChat => openai_chat::normalise(body, response_text),
        WireFormat::OpenaiResponses => openai_responses::normalise(body, response_text),
        WireFormat::Gemini => gemini::normalise(body, response_text, url),
    }
}

/// Decode both bodies and normalise them.
pub fn normalise_capture(c: &Capture, format: WireFormat) -> Normalised {
    let req = decode(
        &c.request_body,
        header(&c.request_headers, "content-encoding"),
    );
    let res = decode(
        &c.response_body,
        header(&c.response_headers, "content-encoding"),
    );
    let body = parse_json(&String::from_utf8_lossy(&req)).unwrap_or(Value::Object(Map::new()));
    normalise(format, &body, &String::from_utf8_lossy(&res), &c.url)
}

/// (input, output) token counts from any provider's usage object.
pub fn token_counts(usage: Option<&Value>) -> (Option<u64>, Option<u64>) {
    let Some(u) = usage else { return (None, None) };
    let n = |k: &str| u.get(k).and_then(Value::as_u64);
    let input = n("input_tokens")
        .map(|i| {
            i + n("cache_read_input_tokens").unwrap_or(0)
                + n("cache_creation_input_tokens").unwrap_or(0)
        })
        .or_else(|| n("prompt_tokens"))
        .or_else(|| n("promptTokenCount"));
    let output = n("output_tokens")
        .or_else(|| n("completion_tokens"))
        .or_else(|| n("candidatesTokenCount"));
    (input, output)
}
