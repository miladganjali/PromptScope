use serde_json::{Map, Value};

use super::{
    Message, Normalised, Part, Reply, Tool, arr, merge_text, omit, parse_json, parse_sse, str_of,
    text_of,
};

fn parts(list: &[Value]) -> Vec<Part> {
    list.iter()
        .map(|p| {
            if let Some(t) = p.get("text").and_then(Value::as_str) {
                if p.get("thought").and_then(Value::as_bool).unwrap_or(false) {
                    Part::Thinking(t.into())
                } else {
                    Part::Text(t.into())
                }
            } else if let Some(fc) = p.get("functionCall") {
                Part::ToolCall {
                    name: str_of(fc, "name").unwrap_or_default(),
                    id: str_of(fc, "id"),
                    input: fc.get("args").cloned().unwrap_or(Value::Null),
                }
            } else if let Some(fr) = p.get("functionResponse") {
                let resp = fr.get("response").unwrap_or(&Value::Null);
                Part::ToolResult {
                    id: str_of(fr, "id"),
                    name: str_of(fr, "name"),
                    output: text_of(resp.get("output").unwrap_or(resp)),
                    is_error: false,
                }
            } else {
                let label = p
                    .as_object()
                    .and_then(|o| o.keys().next().cloned())
                    .unwrap_or_else(|| "part".into());
                Part::Other {
                    label,
                    value: p.clone(),
                }
            }
        })
        .collect()
}

fn model_from_url(url: &str) -> Option<String> {
    let i = url.find("models/")? + "models/".len();
    let rest = &url[i..];
    let end = rest.find([':', '/', '?']).unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

pub(super) fn normalise(raw: &Value, response_text: &str, url: &str) -> Normalised {
    // Gemini CLI's "Login with Google" route wraps the request: { model, project, request: {...} }.
    let wrapped = raw.get("request").filter(|r| r.get("contents").is_some());
    let body = wrapped.unwrap_or(raw);
    let model = str_of(raw, "model").or_else(|| model_from_url(url));
    let sys = body
        .get("systemInstruction")
        .or_else(|| body.get("system_instruction"));
    let mut tools = vec![];
    for t in arr(body, "tools") {
        let decls = t
            .get("functionDeclarations")
            .or_else(|| t.get("function_declarations"))
            .and_then(Value::as_array);
        for f in decls.into_iter().flatten() {
            tools.push(Tool {
                name: str_of(f, "name").unwrap_or_default(),
                kind: None,
                description: str_of(f, "description"),
                schema: f
                    .get("parametersJsonSchema")
                    .or_else(|| f.get("parameters"))
                    .cloned(),
            });
        }
        for (k, v) in t.as_object().into_iter().flatten().filter(|(k, _)| {
            !k.to_ascii_lowercase()
                .replace('_', "")
                .contains("functiondeclarations")
        }) {
            tools.push(Tool {
                name: k.clone(),
                kind: Some(k.clone()),
                description: None,
                schema: Some(v.clone()),
            });
        }
    }
    let messages = arr(body, "contents")
        .iter()
        .map(|c| Message {
            role: str_of(c, "role").unwrap_or_else(|| "user".into()),
            parts: parts(arr(c, "parts")),
        })
        .collect();

    let mut response = Reply::default();
    let mut chunks: Vec<Value> = parse_sse(response_text)
        .into_iter()
        .map(|(_, d)| d)
        .collect();
    if chunks.is_empty() {
        chunks = match parse_json(response_text) {
            Some(Value::Array(a)) => a,
            Some(v) => vec![v],
            None => vec![],
        };
    }
    for rawc in &chunks {
        let c = rawc.get("response").unwrap_or(rawc);
        if let Some(e) = c.get("error") {
            response.error = Some(e.clone());
        }
        if let Some(cand) = c.pointer("/candidates/0") {
            response.parts.extend(parts(arr(&cand["content"], "parts")));
            if let Some(f) = str_of(cand, "finishReason") {
                response.stop_reason = Some(f);
            }
        }
        if let Some(u) = c.get("usageMetadata") {
            response.usage = Some(u.clone());
        }
    }
    response.parts = merge_text(std::mem::take(&mut response.parts));

    const BODY_KEYS: &[&str] = &[
        "contents",
        "tools",
        "systemInstruction",
        "system_instruction",
    ];
    let mut params: Map<String, Value> = omit(
        raw,
        &[
            "request",
            "contents",
            "tools",
            "systemInstruction",
            "system_instruction",
        ],
    )
    .as_object()
    .cloned()
    .unwrap_or_default();
    if let Some(w) = wrapped {
        params.extend(omit(w, BODY_KEYS).as_object().cloned().unwrap_or_default());
    }

    Normalised {
        model,
        system: sys.map(|s| text_of(s.get("parts").unwrap_or(s))),
        tools,
        messages,
        params: Value::Object(params),
        response,
    }
}
