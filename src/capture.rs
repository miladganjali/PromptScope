//! Writing captures to the log folder and reading them back (for the GUI and `promptscope render`).
//!
//! Each model call writes four files with the same base name:
//!   <base>.md            readable Markdown
//!   <base>.request.txt   request body as sent (decoded)
//!   <base>.response.txt  raw response stream (decoded)
//!   <base>.meta.json     small summary used by the GUI list — headers redacted, no secrets

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::render::{
    self, Capture, Normalised, WireFormat, decode, header, redact_headers, redact_url, token_counts,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meta {
    pub base: String,
    pub agent: String,
    pub method: String,
    /// Redacted.
    pub url: String,
    pub status: u16,
    pub duration_ms: u64,
    pub started_at: DateTime<Utc>,
    pub format: WireFormat,
    pub model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub request_bytes: usize,
    /// Redacted.
    pub request_headers: Vec<(String, String)>,
    /// The project folder the run was started with (none in captures made before it was
    /// recorded).
    #[serde(default)]
    pub project: Option<String>,
    /// The response's usage object as the provider sent it: token counts only.
    #[serde(default)]
    pub usage: Option<serde_json::Value>,
    /// The named account the call was made with; `None` is the usual sign-in (and every
    /// capture made before accounts existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

impl Meta {
    pub fn md_path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.md", self.base))
    }
}

/// Claim a unique `<time>_<agent>[_n].md` in `dir`. `create_new` makes the check atomic, so
/// two calls in the same millisecond never overwrite each other.
fn claim_base(dir: &Path, agent: &str, at: DateTime<Utc>) -> Result<(String, std::fs::File)> {
    let stem = format!("{}_{agent}", at.format("%Y-%m-%dT%H-%M-%S-%3f"));
    for n in 0..1000 {
        let base = if n == 0 {
            stem.clone()
        } else {
            format!("{stem}_{n}")
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(format!("{base}.md")))
        {
            Ok(f) => return Ok((base, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("writing to {}", dir.display())),
        }
    }
    anyhow::bail!("too many captures with the same timestamp")
}

/// Write the four files for one call. Headers (and so API keys) never go into the .txt files.
pub fn write_capture(
    dir: &Path,
    c: &Capture,
    format: WireFormat,
    project: Option<&Path>,
) -> Result<Meta> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let n = render::normalise_capture(c, format);
    let md = render::markdown::render_normalised(c, format, &n);
    let (base, mut file) = claim_base(dir, &c.agent, c.started_at)?;
    file.write_all(md.as_bytes())?;
    drop(file);
    std::fs::write(
        dir.join(format!("{base}.request.txt")),
        decode(
            &c.request_body,
            header(&c.request_headers, "content-encoding"),
        ),
    )?;
    std::fs::write(
        dir.join(format!("{base}.response.txt")),
        decode(
            &c.response_body,
            header(&c.response_headers, "content-encoding"),
        ),
    )?;
    let (input_tokens, output_tokens) = token_counts(n.response.usage.as_ref());
    let meta = Meta {
        base: base.clone(),
        agent: c.agent.clone(),
        method: c.method.clone(),
        url: redact_url(&c.url),
        status: c.status,
        duration_ms: c.duration_ms,
        started_at: c.started_at,
        format,
        model: n.model.clone(),
        input_tokens,
        output_tokens,
        request_bytes: c.request_body.len(),
        request_headers: redact_headers(&c.request_headers)
            .into_iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("content-encoding"))
            .collect(),
        project: project.map(|p| p.display().to_string()),
        usage: n.response.usage.clone(),
        account: c.account.clone(),
    };
    std::fs::write(
        dir.join(format!("{base}.meta.json")),
        serde_json::to_string_pretty(&meta)?,
    )?;
    // The usage index. If it is busy or broken the capture still counts: the next usage
    // read adds it from the files.
    let tokens = meta
        .usage
        .as_ref()
        .map(crate::usage::tokens)
        .unwrap_or_default();
    let _ = crate::usage_index::record(dir, &crate::usage::Call::with_tokens(&meta, tokens));
    Ok(meta)
}

/// All captures in a folder, oldest first.
pub fn list_captures(dir: &Path) -> Vec<Meta> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut metas: Vec<Meta> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".meta.json"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|s| serde_json::from_str(&s).ok())
        .collect();
    metas.sort_by_key(|m| m.started_at);
    metas
}

/// Rebuild a Capture from its files (bodies are stored decoded; headers are the redacted ones).
pub fn load_capture(dir: &Path, meta: &Meta) -> Result<Capture> {
    let read = |ext: &str| {
        std::fs::read(dir.join(format!("{}.{ext}", meta.base)))
            .with_context(|| format!("reading {}.{ext}", meta.base))
    };
    Ok(Capture {
        agent: meta.agent.clone(),
        method: meta.method.clone(),
        url: meta.url.clone(),
        started_at: meta.started_at,
        duration_ms: meta.duration_ms,
        status: meta.status,
        request_headers: meta.request_headers.clone(),
        response_headers: vec![],
        request_body: read("request.txt")?,
        response_body: read("response.txt")?,
        account: meta.account.clone(),
    })
}

pub fn load_normalised(dir: &Path, meta: &Meta) -> Result<Normalised> {
    Ok(render::normalise_capture(
        &load_capture(dir, meta)?,
        meta.format,
    ))
}

/// Find a capture's meta from any of its files (`.md`, `.request.txt`, `.meta.json`, or the base).
pub fn meta_for_file(file: &Path) -> Result<(PathBuf, Meta)> {
    let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = file
        .file_name()
        .context("not a file")?
        .to_string_lossy()
        .to_string();
    let base = [".meta.json", ".request.txt", ".response.txt", ".md"]
        .iter()
        .find_map(|s| name.strip_suffix(s))
        .unwrap_or(&name)
        .to_string();
    let text = std::fs::read_to_string(dir.join(format!("{base}.meta.json")))
        .with_context(|| format!("no {base}.meta.json next to that file"))?;
    Ok((dir, serde_json::from_str(&text)?))
}

#[cfg(test)]
mod tests {
    #[test]
    fn captures_from_before_accounts_still_load() {
        let old = r#"{"base":"b","agent":"claude-code","method":"POST","url":"/v1/messages","status":200,
            "duration_ms":1,"started_at":"2026-01-01T00:00:00Z","format":"anthropic","model":null,
            "input_tokens":null,"output_tokens":null,"request_bytes":0,"request_headers":[]}"#;
        let m: super::Meta = serde_json::from_str(old).unwrap();
        assert_eq!(m.account, None);
        // And the usual sign-in writes no account field at all.
        assert!(!serde_json::to_string(&m).unwrap().contains("account"));
    }
}
