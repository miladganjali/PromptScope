use serde_json::Value;

use super::{
    Message, Normalised, Part, Reply, Tool, arr, json_or_string, omit, parse_json, parse_sse,
    str_of, text_of,
};

fn content(c: Option<&Value>) -> Vec<Part> {
    match c {
        None | Some(Value::Null) => vec![],
        Some(Value::String(s)) => vec![Part::Text(s.clone())],
        Some(Value::Array(items)) => items
            .iter()
            .map(|p| match p.get("type").and_then(Value::as_str) {
                Some("text") => Part::Text(str_of(p, "text").unwrap_or_default()),
                t => Part::Other {
                    label: t.unwrap_or("part").into(),
                    value: p.clone(),
                },
            })
            .collect(),
        Some(other) => vec![Part::Other {
            label: "content".into(),
            value: other.clone(),
        }],
    }
}

fn tool_calls(v: &Value) -> Vec<Part> {
    arr(v, "tool_calls")
        .iter()
        .map(|tc| Part::ToolCall {
            name: tc
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .into(),
            id: str_of(tc, "id"),
            input: json_or_string(tc.pointer("/function/arguments")),
        })
        .collect()
}

pub(super) fn normalise(body: &Value, response_text: &str) -> Normalised {
    let mut system = vec![];
    let mut messages = vec![];
    for m in arr(body, "messages") {
        let role = str_of(m, "role").unwrap_or_default();
        match role.as_str() {
            "system" | "developer" => {
                system.push(text_of(m.get("content").unwrap_or(&Value::Null)))
            }
            "tool" => messages.push(Message {
                role,
                parts: vec![Part::ToolResult {
                    id: str_of(m, "tool_call_id"),
                    name: None,
                    output: text_of(m.get("content").unwrap_or(&Value::Null)),
                    is_error: false,
                }],
            }),
            _ => {
                let mut parts = content(m.get("content"));
                if let Some(r) = str_of(m, "reasoning_content") {
                    parts.insert(0, Part::Thinking(r));
                }
                parts.extend(tool_calls(m));
                messages.push(Message { role, parts });
            }
        }
    }
    let tools = arr(body, "tools")
        .iter()
        .map(|t| match t.get("function") {
            Some(f) => Tool {
                name: str_of(f, "name").unwrap_or_default(),
                kind: None,
                description: str_of(f, "description"),
                schema: f.get("parameters").cloned(),
            },
            None => Tool {
                name: str_of(t, "type").unwrap_or_default(),
                kind: str_of(t, "type"),
                description: None,
                schema: Some(t.clone()),
            },
        })
        .collect();

    let mut response = Reply::default();
    let events = parse_sse(response_text);
    if !events.is_empty() {
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut calls: Vec<(Option<String>, String, String)> = vec![];
        for (_, data) in &events {
            if let Some(e) = data.get("error") {
                response.error = Some(e.clone());
            }
            if let Some(u) = data.get("usage").filter(|u| !u.is_null()) {
                response.usage = Some(u.clone());
            }
            let Some(choice) = data.pointer("/choices/0") else {
                continue;
            };
            if let Some(f) = str_of(choice, "finish_reason") {
                response.stop_reason = Some(f);
            }
            let d = &choice["delta"];
            text.push_str(d.get("content").and_then(Value::as_str).unwrap_or(""));
            reasoning.push_str(
                d.get("reasoning_content")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            for tc in arr(d, "tool_calls") {
                let i = tc
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|i| i as usize)
                    .unwrap_or(calls.len());
                if calls.len() <= i {
                    calls.resize(i + 1, (None, String::new(), String::new()));
                }
                let c = &mut calls[i];
                if let Some(id) = str_of(tc, "id") {
                    c.0 = Some(id);
                }
                c.1.push_str(
                    tc.pointer("/function/name")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                );
                c.2.push_str(
                    tc.pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                );
            }
        }
        if !reasoning.is_empty() {
            response.parts.push(Part::Thinking(reasoning));
        }
        if !text.is_empty() {
            response.parts.push(Part::Text(text));
        }
        for (id, name, args) in calls
            .into_iter()
            .filter(|c| !c.1.is_empty() || !c.2.is_empty())
        {
            response.parts.push(Part::ToolCall {
                name,
                id,
                input: json_or_string(Some(&Value::String(args))),
            });
        }
    } else if let Some(r) = parse_json(response_text) {
        response.error = r.get("error").cloned();
        if let Some(msg) = r.pointer("/choices/0/message") {
            response.parts = content(msg.get("content"));
            response.parts.extend(tool_calls(msg));
        }
        response.stop_reason = r
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        response.usage = r.get("usage").cloned();
    }

    Normalised {
        model: str_of(body, "model"),
        system: (!system.is_empty()).then(|| system.join("\n\n")),
        tools,
        messages,
        params: omit(body, &["messages", "tools"]),
        response,
    }
}
