use std::io::Write;

use chrono::TimeZone;
use promptscope::render::{
    Capture, WireFormat, detect_format, fence, parse_sse, redact_url, render_markdown,
};
use serde_json::{Value, json};

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|e| format!("data: {e}\n\n"))
        .collect::<String>()
        + "data: [DONE]\n\n"
}

fn capture(url: &str, request: &Value, response: &str) -> Capture {
    Capture {
        agent: "test-agent".into(),
        method: "POST".into(),
        url: url.into(),
        started_at: chrono::Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
        duration_ms: 42,
        status: 200,
        request_headers: vec![
            ("content-type".into(), "application/json".into()),
            ("x-api-key".into(), "sk-secret-123".into()),
            ("authorization".into(), "Bearer sk-secret-456".into()),
        ],
        response_headers: vec![],
        request_body: request.to_string().into_bytes(),
        response_body: response.as_bytes().to_vec(),
        account: None,
    }
}

fn render(c: &Capture) -> String {
    let body: Value = serde_json::from_slice(&c.request_body).unwrap();
    render_markdown(
        c,
        detect_format(&c.method, &c.url, Some(&body)).expect("format detected"),
    )
}

#[test]
fn detects_formats_and_skips_housekeeping() {
    let e = json!({});
    assert_eq!(
        detect_format("POST", "/v1/messages?beta=true", Some(&e)),
        Some(WireFormat::Anthropic)
    );
    assert_eq!(
        detect_format("POST", "/v1/messages/count_tokens", Some(&e)),
        None
    );
    assert_eq!(
        detect_format(
            "POST",
            "/v1/projects/p/locations/us/publishers/anthropic/models/claude:streamRawPredict",
            Some(&e)
        ),
        Some(WireFormat::Anthropic)
    );
    assert_eq!(
        detect_format(
            "POST",
            "/v1/projects/p/locations/us/publishers/anthropic/models/count-tokens:rawPredict",
            Some(&e)
        ),
        None
    );
    assert_eq!(
        detect_format("POST", "/chat/completions", Some(&e)),
        Some(WireFormat::OpenaiChat)
    );
    assert_eq!(
        detect_format("POST", "/backend-api/codex/responses", Some(&e)),
        Some(WireFormat::OpenaiResponses)
    );
    assert_eq!(
        detect_format(
            "POST",
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
            Some(&e)
        ),
        Some(WireFormat::Gemini)
    );
    assert_eq!(
        detect_format("POST", "/v1internal:countTokens", Some(&e)),
        None
    );
    assert_eq!(
        detect_format("POST", "/v1internal:loadCodeAssist", Some(&e)),
        None
    );
    assert_eq!(detect_format("GET", "/v1/models", None), None);
    assert_eq!(
        detect_format(
            "POST",
            "/anything",
            Some(&json!({"anthropic_version": "x"}))
        ),
        Some(WireFormat::Anthropic)
    );
}

#[test]
fn helpers() {
    assert_eq!(fence("a ``` b", "text"), "````text\na ``` b\n````");
    assert_eq!(
        redact_url("/v1/models/x:generateContent?key=AIza123&alt=sse"),
        "/v1/models/x:generateContent?key=[redacted]&alt=sse"
    );
    let events = parse_sse("event: a\r\ndata: {\"x\":1}\r\n\r\ndata: [DONE]\r\n\r\n");
    assert_eq!(events, vec![(Some("a".to_string()), json!({"x": 1}))]);
}

fn anthropic_request() -> Value {
    json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 1024,
        "system": [{ "type": "text", "text": "You are Claude Code." }],
        "tools": [{ "name": "Read", "description": "Read a file", "input_schema": { "type": "object", "properties": { "path": { "type": "string" } } } }],
        "messages": [
            { "role": "user", "content": "What is in package.json?" },
            { "role": "assistant", "content": [{ "type": "tool_use", "id": "tu_1", "name": "Read", "input": { "path": "package.json" } }] },
            { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "tu_1", "content": "{\"name\":\"shopper\"}" }] }
        ],
        "stream": true
    })
}

fn anthropic_response() -> String {
    sse(&[
        json!({ "type": "message_start", "message": { "usage": { "input_tokens": 100, "output_tokens": 1 } } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "It is called " } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "shopper." } }),
        json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "tool_use", "id": "tu_2", "name": "Read", "input": {} } }),
        json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "input_json_delta", "partial_json": "{\"path\":" } }),
        json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "input_json_delta", "partial_json": "\"README.md\"}" } }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" }, "usage": { "output_tokens": 20 } }),
    ])
}

#[test]
fn anthropic_renders_everything() {
    let md = render(&capture(
        "/v1/messages?beta=true",
        &anthropic_request(),
        &anthropic_response(),
    ));
    for needle in [
        "You are Claude Code.",
        "### 1. Read",
        "What is in package.json?",
        "**Tool call** `Read` (id `tu_1`)",
        "**Tool result** (for `tu_1`)",
        "It is called shopper.",
        "\"path\": \"README.md\"",
        "**Stop reason:** `tool_use`",
        "\"output_tokens\": 20",
        "\"max_tokens\": 1024",
        "`claude-sonnet-4-5`",
    ] {
        assert!(md.contains(needle), "missing {needle:?}\n{md}");
    }
}

#[test]
fn never_shows_secrets() {
    let md = render(&capture(
        "/v1/messages",
        &anthropic_request(),
        &anthropic_response(),
    ));
    assert!(!md.contains("sk-secret"));
    assert!(md.contains("[redacted]"));
}

#[test]
fn reads_gzip_request_bodies() {
    let mut c = capture("/v1/messages", &anthropic_request(), &anthropic_response());
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&c.request_body).unwrap();
    c.request_body = enc.finish().unwrap();
    c.request_headers
        .push(("content-encoding".into(), "gzip".into()));
    assert!(render_markdown(&c, WireFormat::Anthropic).contains("You are Claude Code."));
}

#[test]
fn openai_chat() {
    let request = json!({
        "model": "gpt-4.1",
        "messages": [
            { "role": "system", "content": "You are Copilot." },
            { "role": "user", "content": [{ "type": "text", "text": "List files" }] },
            { "role": "assistant", "content": null, "tool_calls": [{ "id": "c1", "type": "function", "function": { "name": "ls", "arguments": "{\"dir\":\".\"}" } }] },
            { "role": "tool", "tool_call_id": "c1", "content": "app\nlib" }
        ],
        "tools": [{ "type": "function", "function": { "name": "ls", "description": "List a directory", "parameters": { "type": "object" } } }]
    });
    let response = sse(&[
        json!({ "choices": [{ "index": 0, "delta": { "content": "Two " } }] }),
        json!({ "choices": [{ "index": 0, "delta": { "content": "folders." } }] }),
        json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [{ "index": 0, "id": "c2", "function": { "name": "read", "arguments": "{\"f\":" } }] } }] }),
        json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [{ "index": 0, "function": { "arguments": "\"a\"}" } }] }, "finish_reason": "tool_calls" }] }),
        json!({ "choices": [], "usage": { "prompt_tokens": 50, "completion_tokens": 5 } }),
    ]);
    let md = render(&capture("/chat/completions", &request, &response));
    for needle in [
        "You are Copilot.",
        "### 1. ls",
        "**Tool call** `ls` (id `c1`)",
        "app\nlib",
        "Two folders.",
        "**Tool call** `read` (id `c2`)",
        "\"f\": \"a\"",
        "\"prompt_tokens\": 50",
    ] {
        assert!(md.contains(needle), "missing {needle:?}\n{md}");
    }
}

#[test]
fn openai_responses() {
    let request = json!({
        "model": "gpt-5-codex",
        "instructions": "You are Codex.",
        "input": [
            { "type": "message", "role": "developer", "content": [{ "type": "input_text", "text": "<permissions>sandboxed</permissions>" }] },
            { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Run the tests" }] },
            { "type": "function_call", "name": "shell", "arguments": "{\"command\":[\"npm\",\"test\"]}", "call_id": "call_1" },
            { "type": "function_call_output", "call_id": "call_1", "output": "all passed" }
        ],
        "tools": [{ "type": "function", "name": "shell", "description": "Run a command", "parameters": { "type": "object" } }, { "type": "web_search" }],
        "stream": true
    });
    let response = sse(&[
        json!({ "type": "response.output_text.delta", "delta": "Tests " }),
        json!({ "type": "response.completed", "response": {
            "status": "completed",
            "output": [
                { "type": "reasoning", "summary": [{ "type": "summary_text", "text": "Tests passed." }] },
                { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "All tests pass." }] }
            ],
            "usage": { "input_tokens": 900, "output_tokens": 12 }
        } }),
    ]);
    let md = render(&capture(
        "/backend-api/codex/responses",
        &request,
        &response,
    ));
    for needle in [
        "You are Codex.",
        "### 1. developer",
        "<permissions>sandboxed</permissions>",
        "**Tool call** `shell` (id `call_1`)",
        "all passed",
        "### 2. web_search (web_search)",
        "**Thinking**",
        "All tests pass.",
        "\"input_tokens\": 900",
    ] {
        assert!(md.contains(needle), "missing {needle:?}\n{md}");
    }
}

#[test]
fn gemini_code_assist() {
    let request = json!({
        "model": "gemini-2.5-pro",
        "project": "p1",
        "request": {
            "systemInstruction": { "parts": [{ "text": "You are Gemini CLI." }] },
            "contents": [
                { "role": "user", "parts": [{ "text": "Hi" }] },
                { "role": "model", "parts": [{ "functionCall": { "name": "read_file", "args": { "path": "a" } } }] },
                { "role": "user", "parts": [{ "functionResponse": { "name": "read_file", "response": { "output": "file body" } } }] }
            ],
            "tools": [{ "functionDeclarations": [{ "name": "read_file", "description": "Reads a file", "parametersJsonSchema": { "type": "object" } }] }],
            "generationConfig": { "temperature": 0 }
        }
    });
    let response = sse(&[
        json!({ "response": { "candidates": [{ "content": { "role": "model", "parts": [{ "text": "Hello " }] } }] } }),
        json!({ "response": { "candidates": [{ "content": { "role": "model", "parts": [{ "text": "there!" }] }, "finishReason": "STOP" }], "usageMetadata": { "totalTokenCount": 77 } } }),
    ]);
    let md = render(&capture(
        "/v1internal:streamGenerateContent?alt=sse",
        &request,
        &response,
    ));
    for needle in [
        "`gemini-2.5-pro`",
        "You are Gemini CLI.",
        "### 1. read_file",
        "**Tool result** `read_file`",
        "file body",
        "Hello there!",
        "**Stop reason:** `STOP`",
        "\"totalTokenCount\": 77",
        "\"temperature\": 0",
    ] {
        assert!(md.contains(needle), "missing {needle:?}\n{md}");
    }
}
