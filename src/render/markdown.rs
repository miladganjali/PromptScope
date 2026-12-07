use serde_json::Value;

use super::{
    Capture, Normalised, Part, WireFormat, fence, normalise_capture, redact_headers, redact_url,
};

fn json(v: &Value) -> String {
    fence(&serde_json::to_string_pretty(v).unwrap_or_default(), "json")
}

pub fn render_part(part: &Part) -> String {
    match part {
        Part::Text(t) => fence(t, "text"),
        Part::Thinking(t) => format!("**Thinking**\n\n{}", fence(t, "text")),
        Part::ToolCall { name, id, input } => {
            let id = id
                .as_ref()
                .map(|i| format!(" (id `{i}`)"))
                .unwrap_or_default();
            let body = match input {
                Value::String(s) => fence(s, "text"),
                other => json(other),
            };
            format!("**Tool call** `{name}`{id}\n\n{body}")
        }
        Part::ToolResult {
            id,
            name,
            output,
            is_error,
        } => {
            let name = name.as_ref().map(|n| format!(" `{n}`")).unwrap_or_default();
            let id = id
                .as_ref()
                .map(|i| format!(" (for `{i}`)"))
                .unwrap_or_default();
            let err = if *is_error { " — error" } else { "" };
            format!(
                "**Tool result**{name}{id}{err}\n\n{}",
                fence(output, "text")
            )
        }
        Part::Other { label, value } => format!("**{label}**\n\n{}", json(value)),
    }
}

pub fn render_markdown(capture: &Capture, format: WireFormat) -> String {
    let n = normalise_capture(capture, format);
    render_normalised(capture, format, &n)
}

pub fn render_normalised(c: &Capture, format: WireFormat, n: &Normalised) -> String {
    let mut out: Vec<String> = vec![];
    let mut push = |s: String| out.push(s);

    push(format!(
        "# {}: {} {}\n",
        c.agent,
        c.method,
        redact_url(&c.url)
    ));
    push("| | |\n|---|---|".into());
    push(format!(
        "| Time | {} |",
        c.started_at
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    ));
    push(format!(
        "| Model | {} |",
        n.model
            .as_ref()
            .map(|m| format!("`{m}`"))
            .unwrap_or_else(|| "unknown".into())
    ));
    push(format!("| Wire format | {} |", format.as_str()));
    push(format!("| Status | {} |", c.status));
    push(format!("| Duration | {} ms |", c.duration_ms));
    push(format!(
        "| Request size | {} bytes |\n",
        c.request_body.len()
    ));
    push("**Contents:** [System prompt](#system-prompt) · [Tools](#tools) · [Messages](#messages) · [Response](#response) · [Other parameters](#other-request-parameters) · [Headers](#request-headers)\n".into());

    push("## System prompt\n".into());
    push(match &n.system {
        Some(s) => format!(
            "{} characters.\n\n{}\n",
            s.chars().count(),
            fence(s, "text")
        ),
        None => "_No separate system prompt in this request._\n".into(),
    });

    push("## Tools\n".into());
    if n.tools.is_empty() {
        push("_No tools in this request._\n".into());
    } else {
        let names: Vec<String> = n.tools.iter().map(|t| format!("`{}`", t.name)).collect();
        push(format!("{} tools: {}\n", n.tools.len(), names.join(", ")));
        for (i, t) in n.tools.iter().enumerate() {
            let kind = t
                .kind
                .as_ref()
                .filter(|k| *k != "function")
                .map(|k| format!(" ({k})"))
                .unwrap_or_default();
            push(format!("### {}. {}{kind}\n", i + 1, t.name));
            if let Some(d) = &t.description {
                push(format!("{}\n", fence(d, "text")));
            }
            if let Some(s) = &t.schema {
                push(format!(
                    "<details><summary>Input schema</summary>\n\n{}\n\n</details>\n",
                    json(s)
                ));
            }
        }
    }

    push("## Messages\n".into());
    push(format!(
        "{} messages. The agent re-sends the whole conversation on every call.\n",
        n.messages.len()
    ));
    for (i, m) in n.messages.iter().enumerate() {
        push(format!("### {}. {}\n", i + 1, m.role));
        for p in &m.parts {
            push(format!("{}\n", render_part(p)));
        }
    }

    push("## Response\n".into());
    let r = &n.response;
    if let Some(e) = &r.error {
        push(format!("**Error**\n\n{}\n", json(e)));
    }
    if r.parts.is_empty() {
        if r.error.is_none() {
            push(
                "_Could not read a model reply from the response; see the `.response.txt` file._\n"
                    .into(),
            );
        }
    } else {
        for p in &r.parts {
            push(format!("{}\n", render_part(p)));
        }
    }
    if let Some(s) = &r.stop_reason {
        push(format!("**Stop reason:** `{s}`\n"));
    }
    if let Some(u) = &r.usage {
        push(format!("**Usage**\n\n{}\n", json(u)));
    }

    push(format!(
        "## Other request parameters\n\n{}\n",
        json(&n.params)
    ));

    push(
        "## Request headers\n\nSecrets are shown as `[redacted]`.\n\n| Header | Value |\n|---|---|"
            .into(),
    );
    for (k, v) in redact_headers(&c.request_headers) {
        push(format!(
            "| {k} | `{}` |",
            v.replace('|', "\\|").replace('`', "'")
        ));
    }
    push(String::new());

    out.join("\n")
}
