use serde_json::{Value, json};

use super::{
    Message, Normalised, Part, Reply, Tool, arr, json_or_string, omit, parse_json, parse_sse,
    str_of, text_of,
};

pub(super) fn block(b: &Value) -> Part {
    match b.get("type").and_then(Value::as_str).unwrap_or("") {
        "text" => Part::Text(str_of(b, "text").unwrap_or_default()),
        "thinking" => Part::Thinking(str_of(b, "thinking").unwrap_or_default()),
        "redacted_thinking" => Part::Other {
            label: "redacted thinking".into(),
            value: json!("[encrypted]"),
        },
        "tool_use" | "server_tool_use" => Part::ToolCall {
            name: str_of(b, "name").unwrap_or_default(),
            id: str_of(b, "id"),
            input: b.get("input").cloned().unwrap_or(Value::Null),
        },
        "tool_result" => Part::ToolResult {
            id: str_of(b, "tool_use_id"),
            name: None,
            output: text_of(b.get("content").unwrap_or(&Value::Null)),
            is_error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
        },
        "image" => {
            let mut v = b.clone();
            if let Some(len) = b
                .pointer("/source/data")
                .and_then(Value::as_str)
                .map(str::len)
            {
                v["source"]["data"] = json!(format!("[{len} chars of base64]"));
            }
            Part::Other {
                label: "image".into(),
                value: v,
            }
        }
        other => Part::Other {
            label: if other.is_empty() {
                "block".into()
            } else {
                other.into()
            },
            value: b.clone(),
        },
    }
}

fn content(c: Option<&Value>) -> Vec<Part> {
    match c {
        Some(Value::String(s)) => vec![Part::Text(s.clone())],
        Some(Value::Array(items)) => items.iter().map(block).collect(),
        _ => vec![],
    }
}

pub(super) fn normalise(body: &Value, response_text: &str) -> Normalised {
    let system = match body.get("system") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(items)) => {
            Some(items.iter().map(text_of).collect::<Vec<_>>().join("\n\n"))
        }
        _ => None,
    };
    let tools = arr(body, "tools")
        .iter()
        .map(|t| Tool {
            name: str_of(t, "name").unwrap_or_default(),
            kind: str_of(t, "type"),
            description: str_of(t, "description"),
            schema: t.get("input_schema").cloned(),
        })
        .collect();
    let messages = arr(body, "messages")
        .iter()
        .map(|m| Message {
            role: str_of(m, "role").unwrap_or_default(),
            parts: content(m.get("content")),
        })
        .collect();

    let mut response = Reply::default();
    let events = parse_sse(response_text);
    if !events.is_empty() {
        let mut blocks: Vec<Option<(Value, String)>> = vec![];
        let mut usage = serde_json::Map::new();
        for (_, data) in &events {
            match data.get("type").and_then(Value::as_str).unwrap_or("") {
                "message_start" => {
                    if let Some(u) = data.pointer("/message/usage").and_then(Value::as_object) {
                        usage = u.clone();
                    }
                }
                "content_block_start" => {
                    let i = data.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if blocks.len() <= i {
                        blocks.resize(i + 1, None);
                    }
                    blocks[i] = Some((
                        data.get("content_block").cloned().unwrap_or(Value::Null),
                        String::new(),
                    ));
                }
                "content_block_delta" => {
                    let i = data.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let Some(Some((b, json_buf))) = blocks.get_mut(i) else {
                        continue;
                    };
                    let d = &data["delta"];
                    match d.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text_delta" => append(b, "text", d.get("text")),
                        "thinking_delta" => append(b, "thinking", d.get("thinking")),
                        "input_json_delta" => json_buf
                            .push_str(d.get("partial_json").and_then(Value::as_str).unwrap_or("")),
                        _ => {}
                    }
                }
                "message_delta" => {
                    response.stop_reason = data
                        .pointer("/delta/stop_reason")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if let Some(u) = data.get("usage").and_then(Value::as_object) {
                        usage.extend(u.clone());
                    }
                }
                "error" => response.error = data.get("error").cloned(),
                _ => {}
            }
        }
        for (mut b, json_buf) in blocks.into_iter().flatten() {
            if !json_buf.is_empty() {
                b["input"] = json_or_string(Some(&Value::String(json_buf)));
            }
            response.parts.push(block(&b));
        }
        response.usage = Some(Value::Object(usage));
    } else if let Some(r) = parse_json(response_text) {
        if r.get("type").and_then(Value::as_str) == Some("error") || r.get("error").is_some() {
            response.error = Some(r.get("error").cloned().unwrap_or_else(|| r.clone()));
        }
        response.parts = content(r.get("content"));
        response.stop_reason = str_of(&r, "stop_reason");
        response.usage = r.get("usage").cloned();
    }

    Normalised {
        model: str_of(body, "model"),
        system,
        tools,
        messages,
        params: omit(body, &["system", "tools", "messages"]),
        response,
    }
}

fn append(b: &mut Value, key: &str, add: Option<&Value>) {
    let add = add.and_then(Value::as_str).unwrap_or("");
    let cur = b.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    b[key] = Value::String(cur + add);
}
