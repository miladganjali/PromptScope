use serde_json::{Value, json};

use super::{
    Message, Normalised, Part, Reply, Tool, arr, json_or_string, omit, parse_json, parse_sse,
    str_of, text_of,
};

fn item(item: &Value) -> (Option<String>, Vec<Part>) {
    let kind = item.get("type").and_then(Value::as_str);
    match kind {
        Some("message") | None => {
            let content: Vec<Value> = match item.get("content") {
                Some(Value::String(s)) => vec![json!({ "type": "input_text", "text": s })],
                Some(Value::Array(a)) => a.clone(),
                _ => vec![],
            };
            let parts = content
                .iter()
                .map(|c| match c.get("type").and_then(Value::as_str) {
                    Some("input_text" | "output_text" | "text") => {
                        Part::Text(str_of(c, "text").unwrap_or_default())
                    }
                    t => Part::Other {
                        label: t.unwrap_or("part").into(),
                        value: c.clone(),
                    },
                })
                .collect();
            (str_of(item, "role"), parts)
        }
        Some("function_call" | "custom_tool_call") => (
            Some("assistant".into()),
            vec![Part::ToolCall {
                name: str_of(item, "name").unwrap_or_default(),
                id: str_of(item, "call_id"),
                input: json_or_string(item.get("arguments").or_else(|| item.get("input"))),
            }],
        ),
        Some("function_call_output" | "custom_tool_call_output") => (
            Some("tool".into()),
            vec![Part::ToolResult {
                id: str_of(item, "call_id"),
                name: None,
                output: text_of(item.get("output").unwrap_or(&Value::Null)),
                is_error: false,
            }],
        ),
        Some("reasoning") => {
            let summary: Vec<String> = arr(item, "summary")
                .iter()
                .filter_map(|s| str_of(s, "text"))
                .collect();
            let part = if summary.is_empty() {
                Part::Other {
                    label: "reasoning".into(),
                    value: json!("[encrypted]"),
                }
            } else {
                Part::Thinking(summary.join("\n\n"))
            };
            (Some("assistant".into()), vec![part])
        }
        Some(other) => (
            Some(str_of(item, "role").unwrap_or_else(|| "assistant".into())),
            vec![Part::Other {
                label: other.into(),
                value: item.clone(),
            }],
        ),
    }
}

pub(super) fn normalise(body: &Value, response_text: &str) -> Normalised {
    let mut messages: Vec<Message> = vec![];
    let input: Vec<Value> = match body.get("input") {
        Some(Value::String(s)) => vec![json!({ "type": "message", "role": "user", "content": s })],
        Some(Value::Array(a)) => a.clone(),
        _ => vec![],
    };
    for it in &input {
        // Developer/system items stay in the message list so their position stays visible.
        let (role, parts) = item(it);
        let role = role.unwrap_or_else(|| "user".into());
        let groups = matches!(
            it.get("type").and_then(Value::as_str),
            Some("function_call" | "reasoning")
        );
        match messages.last_mut() {
            Some(last) if groups && last.role == role => last.parts.extend(parts),
            _ => messages.push(Message { role, parts }),
        }
    }
    let tools = arr(body, "tools")
        .iter()
        .map(|t| {
            if t.get("type").and_then(Value::as_str) == Some("function") {
                Tool {
                    name: str_of(t, "name").unwrap_or_default(),
                    kind: None,
                    description: str_of(t, "description"),
                    schema: t.get("parameters").cloned(),
                }
            } else {
                Tool {
                    name: str_of(t, "name")
                        .or_else(|| str_of(t, "type"))
                        .unwrap_or_default(),
                    kind: str_of(t, "type"),
                    description: str_of(t, "description"),
                    schema: Some(omit(t, &["name", "description"])),
                }
            }
        })
        .collect();

    let mut response = Reply::default();
    let mut done_items = vec![];
    let mut final_response: Option<Value> = None;
    let events = parse_sse(response_text);
    if events.is_empty() {
        final_response = parse_json(response_text);
    }
    for (_, data) in &events {
        match data.get("type").and_then(Value::as_str).unwrap_or("") {
            "response.output_item.done" => done_items.extend(data.get("item").cloned()),
            "response.completed" | "response.incomplete" | "response.failed" => {
                final_response = data.get("response").cloned()
            }
            "error" => response.error = Some(data.clone()),
            _ => {}
        }
    }
    let items = final_response
        .as_ref()
        .map(|f| arr(f, "output").to_vec())
        .filter(|o| !o.is_empty())
        .unwrap_or(done_items);
    for it in &items {
        response.parts.extend(item(it).1);
    }
    if let Some(f) = &final_response {
        if let Some(e) = f.get("error").filter(|e| !e.is_null()) {
            response.error = Some(e.clone());
        }
        response.stop_reason = str_of(f, "status").or_else(|| {
            f.pointer("/incomplete_details/reason")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        response.usage = f.get("usage").cloned();
    }

    Normalised {
        model: str_of(body, "model"),
        system: str_of(body, "instructions"),
        tools,
        messages,
        params: omit(body, &["instructions", "input", "tools"]),
        response,
    }
}
