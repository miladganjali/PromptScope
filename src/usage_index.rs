//! `usage.db`, a SQLite index of every call's tokens in a log folder, so usage totals don't
//! read every capture file again. The capture files stay the truth: a call is added when it
//! is captured, `sync` adds captures the index is missing (written by another PromptScope,
//! copied in, or older than the index) and drops the ones whose files are gone, and a
//! deleted `usage.db` is rebuilt from the files.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use crate::capture::Meta;
use crate::usage::{Call, Tokens};

pub const FILE: &str = "usage.db";
const VERSION: i64 = 2;

fn open(dir: &Path) -> Result<Connection> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(FILE);
    let db = Connection::open(&path).with_context(|| format!("opening {}", path.display()))?;
    // The window, the proxy and the command line may use it at the same time.
    db.busy_timeout(Duration::from_secs(5))?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != VERSION {
        // An index from another version: rebuild it from the files.
        db.execute_batch("DROP TABLE IF EXISTS calls;")?;
    }
    db.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS calls (
            base        TEXT PRIMARY KEY,
            started_at  INTEGER NOT NULL,
            agent       TEXT NOT NULL,
            project     TEXT,
            model       TEXT,
            session_id  TEXT,
            input       INTEGER NOT NULL,
            cache_write INTEGER NOT NULL,
            cache_read  INTEGER NOT NULL,
            output      INTEGER NOT NULL,
            account     TEXT
        );
        CREATE INDEX IF NOT EXISTS calls_started_at ON calls (started_at);
        PRAGMA user_version = {VERSION};"
    ))?;
    Ok(db)
}

fn insert(db: &Connection, c: &Call) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO calls
         (base, started_at, agent, project, model, session_id, input, cache_write, cache_read, output, account)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            c.base,
            c.started_at.timestamp_millis(),
            c.agent,
            c.project,
            c.model,
            c.session_id,
            c.tokens.input as i64,
            c.tokens.cache_write as i64,
            c.tokens.cache_read as i64,
            c.tokens.output as i64,
            c.account,
        ],
    )?;
    Ok(())
}

/// Add one call (as it is captured).
pub fn record(dir: &Path, c: &Call) -> Result<()> {
    insert(&open(dir)?, c)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Synced {
    pub added: usize,
    pub removed: usize,
}

/// Make the index match the captures in `dir`. Only file names are listed; a capture's files
/// are read only when the index does not have it yet.
pub fn sync(dir: &Path) -> Result<Synced> {
    let on_disk: HashSet<String> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|e| {
                e.file_name()
                    .to_string_lossy()
                    .strip_suffix(".meta.json")
                    .map(str::to_string)
            })
            .collect(),
        Err(_) => HashSet::new(),
    };
    let mut db = open(dir)?;
    let known: HashSet<String> = {
        let mut st = db.prepare("SELECT base FROM calls")?;
        st.query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let tx = db.transaction()?;
    let mut out = Synced::default();
    for base in on_disk.difference(&known) {
        let Ok(text) = std::fs::read_to_string(dir.join(format!("{base}.meta.json"))) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<Meta>(&text) else {
            continue;
        };
        insert(&tx, &Call::from_meta(dir, &meta))?;
        out.added += 1;
    }
    for base in known.difference(&on_disk) {
        tx.execute("DELETE FROM calls WHERE base = ?1", [base])?;
        out.removed += 1;
    }
    tx.commit()?;
    Ok(out)
}

/// The calls since `since` (all when None), oldest first.
pub fn load(dir: &Path, since: Option<DateTime<Utc>>) -> Result<Vec<Call>> {
    let db = open(dir)?;
    let mut st = db.prepare(
        "SELECT base, started_at, agent, project, model, session_id,
                input, cache_write, cache_read, output, account
         FROM calls WHERE started_at >= ?1 ORDER BY started_at",
    )?;
    let from = since.map_or(i64::MIN, |s| s.timestamp_millis());
    let rows = st.query_map([from], |r| {
        let n = |i| r.get::<_, i64>(i).map(|v| v.max(0) as u64);
        Ok(Call {
            base: r.get(0)?,
            started_at: DateTime::from_timestamp_millis(r.get(1)?).unwrap_or_default(),
            agent: r.get(2)?,
            project: r.get(3)?,
            model: r.get(4)?,
            session_id: r.get(5)?,
            tokens: Tokens {
                input: n(6)?,
                cache_write: n(7)?,
                cache_read: n(8)?,
                output: n(9)?,
            },
            account: r.get(10)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Sync, then load: what the Usage tab and `promptscope usage` read.
pub fn calls(dir: &Path, since: Option<DateTime<Utc>>) -> Result<Vec<Call>> {
    sync(dir)?;
    load(dir, since)
}

/// How many calls the index holds (for tests and diagnostics).
pub fn count(dir: &Path) -> Result<usize> {
    let db = open(dir)?;
    Ok(db
        .query_row("SELECT COUNT(*) FROM calls", [], |r| r.get::<_, i64>(0))
        .optional()?
        .unwrap_or(0) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::WireFormat;

    fn write_meta(dir: &Path, base: &str, at: &str, session: &str) {
        let meta = Meta {
            base: base.into(),
            agent: "sandbox".into(),
            method: "POST".into(),
            url: "/v1/messages".into(),
            status: 200,
            duration_ms: 1,
            started_at: at.parse().unwrap(),
            format: WireFormat::Anthropic,
            model: Some("claude-opus-5-5".into()),
            input_tokens: None,
            output_tokens: None,
            request_bytes: 0,
            request_headers: vec![("x-claude-code-session-id".into(), session.into())],
            project: Some("D:\\p".into()),
            usage: Some(
                serde_json::json!({"input_tokens": 10, "cache_creation_input_tokens": 20,
                "cache_read_input_tokens": 30, "output_tokens": 40}),
            ),
            account: None,
        };
        std::fs::write(
            dir.join(format!("{base}.meta.json")),
            serde_json::to_string(&meta).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn sync_adds_missing_and_drops_deleted_captures() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        write_meta(dir, "a", "2026-12-09T10:00:00Z", "s1");
        write_meta(dir, "b", "2026-12-10T10:00:00Z", "s1");
        assert_eq!(
            sync(dir).unwrap(),
            Synced {
                added: 2,
                removed: 0
            }
        );
        assert_eq!(
            sync(dir).unwrap(),
            Synced::default(),
            "nothing to do the second time"
        );

        let all = load(dir, None).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].base, "a");
        assert_eq!(all[0].session_id.as_deref(), Some("s1"));
        assert_eq!(all[0].project.as_deref(), Some("D:\\p"));
        assert_eq!(
            all[0].tokens,
            Tokens {
                input: 10,
                cache_write: 20,
                cache_read: 30,
                output: 40
            }
        );
        let since = load(dir, Some("2026-12-10T00:00:00Z".parse().unwrap())).unwrap();
        assert_eq!(since.len(), 1);

        std::fs::remove_file(dir.join("a.meta.json")).unwrap();
        assert_eq!(
            sync(dir).unwrap(),
            Synced {
                added: 0,
                removed: 1
            }
        );
        assert_eq!(count(dir).unwrap(), 1);
    }

    #[test]
    fn a_deleted_index_is_rebuilt() {
        let d = tempfile::tempdir().unwrap();
        write_meta(d.path(), "a", "2026-12-09T10:00:00Z", "s1");
        assert_eq!(calls(d.path(), None).unwrap().len(), 1);
        std::fs::remove_file(d.path().join(FILE)).unwrap();
        assert_eq!(calls(d.path(), None).unwrap().len(), 1);
    }

    #[test]
    fn record_adds_one_call() {
        let d = tempfile::tempdir().unwrap();
        write_meta(d.path(), "a", "2026-12-09T10:00:00Z", "s1");
        let meta: Meta =
            serde_json::from_str(&std::fs::read_to_string(d.path().join("a.meta.json")).unwrap())
                .unwrap();
        record(d.path(), &Call::from_meta(d.path(), &meta)).unwrap();
        assert_eq!(count(d.path()).unwrap(), 1);
        // Already indexed, so sync has nothing to add.
        assert_eq!(sync(d.path()).unwrap(), Synced::default());
    }
}
