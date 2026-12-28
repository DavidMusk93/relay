//! Zero-dependency SQLite3 execution-flow audit ledger for `relay-loop`.
//!
//! Records every agent turn (task_id, root_id, agent, session_key, model,
//! status, duration, token/cost usage, prompt/outcome previews, worktree) into
//! a WAL-mode SQLite3 database so post-hoc auditing and context extraction work
//! without adding any native link dependencies to `relay-loop`.

use std::io::Write;
use std::process::{Command, Stdio};
use std::thread;

use crate::Config;

pub(crate) struct AuditRecord {
    pub ts_ms: i64,
    pub agent: String,
    pub task_id: i64,
    pub root_id: i64,
    pub session_key: String,
    pub model: String,
    pub status: String,
    pub duration_ms: i64,
    pub tokens_in: u64,
    pub tokens_cached_in: u64,
    pub tokens_out: u64,
    pub cost_usd: f64,
    pub prompt_preview: String,
    pub outcome_preview: String,
    pub worktree: String,
}

pub(crate) fn default_audit_db_path(cfg: &Config) -> Option<String> {
    let dir = cfg.session_dir.trim();
    if dir.is_empty() {
        return None;
    }
    Some(format!("{}/audit.db", dir.trim_end_matches('/')))
}

pub(crate) fn parse_root_id(session_key: &str, task_id: i64) -> i64 {
    if let Some(rest) = session_key.strip_prefix('t') {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(v) = digits.parse::<i64>() {
            if v > 0 {
                return v;
            }
        }
    }
    task_id
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    trimmed.chars().take(max_chars).collect()
}

fn record_to_json(rec: &AuditRecord) -> String {
    format!(
        "{{\"ts_ms\":{},\"agent\":{},\"task_id\":{},\"root_id\":{},\"session_key\":{},\"model\":{},\"status\":{},\"duration_ms\":{},\"tokens_in\":{},\"tokens_cached_in\":{},\"tokens_out\":{},\"cost_usd\":{:.6},\"prompt_preview\":{},\"outcome_preview\":{},\"worktree\":{}}}",
        rec.ts_ms,
        json_escape(&rec.agent),
        rec.task_id,
        rec.root_id,
        json_escape(&rec.session_key),
        json_escape(&rec.model),
        json_escape(&rec.status),
        rec.duration_ms,
        rec.tokens_in,
        rec.tokens_cached_in,
        rec.tokens_out,
        rec.cost_usd,
        json_escape(&truncate_chars(&rec.prompt_preview, 400)),
        json_escape(&truncate_chars(&rec.outcome_preview, 400)),
        json_escape(&rec.worktree),
    )
}

const PY_SQLITE_WRITER: &str = r#"
import json, os, sqlite3, sys
db_path = sys.argv[1]
os.makedirs(os.path.dirname(db_path) or ".", exist_ok=True)
rec = json.loads(sys.stdin.read())
conn = sqlite3.connect(db_path, timeout=5.0)
conn.execute("PRAGMA journal_mode=WAL")
conn.execute("PRAGMA busy_timeout=5000")
conn.execute("""
CREATE TABLE IF NOT EXISTS executions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_ms INTEGER NOT NULL,
    agent TEXT NOT NULL,
    task_id INTEGER NOT NULL,
    root_id INTEGER NOT NULL,
    session_key TEXT NOT NULL,
    model TEXT NOT NULL,
    status TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    tokens_in INTEGER NOT NULL,
    tokens_cached_in INTEGER NOT NULL,
    tokens_out INTEGER NOT NULL,
    cost_usd REAL NOT NULL,
    prompt_preview TEXT NOT NULL,
    outcome_preview TEXT NOT NULL,
    worktree TEXT NOT NULL
)
""")
conn.execute("CREATE INDEX IF NOT EXISTS idx_exec_root_ts ON executions(root_id, ts_ms)")
conn.execute("CREATE INDEX IF NOT EXISTS idx_exec_agent_ts ON executions(agent, ts_ms)")
conn.execute(
    """INSERT INTO executions (
        ts_ms, agent, task_id, root_id, session_key, model, status,
        duration_ms, tokens_in, tokens_cached_in, tokens_out, cost_usd,
        prompt_preview, outcome_preview, worktree
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
    (
        rec["ts_ms"], rec["agent"], rec["task_id"], rec["root_id"],
        rec["session_key"], rec["model"], rec["status"], rec["duration_ms"],
        rec["tokens_in"], rec["tokens_cached_in"], rec["tokens_out"], rec["cost_usd"],
        rec["prompt_preview"], rec["outcome_preview"], rec["worktree"],
    ),
)
conn.commit()
conn.close()
"#;

pub(crate) fn record_execution(db_path: &str, rec: &AuditRecord) -> Result<(), String> {
    let payload = record_to_json(rec);
    let mut child = Command::new("python3")
        .arg("-c")
        .arg(PY_SQLITE_WRITER)
        .arg(db_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn python3 sqlite3 writer failed: {}", e))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(payload.as_bytes())
            .map_err(|e| format!("write audit payload failed: {}", e))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("wait audit writer failed: {}", e))?;
    if !out.status.success() {
        return Err(format!(
            "audit writer exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// Best-effort background write so SQLite I/O never delays report delivery.
pub(crate) fn record_execution_async(db_path: String, rec: AuditRecord) {
    let _ = thread::Builder::new()
        .name("relay-audit".into())
        .spawn(move || {
            let _ = record_execution(&db_path, &rec);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parse_root_id_extracts_thread_root_or_falls_back() {
        assert_eq!(parse_root_id("t96500", 97123), 96500);
        assert_eq!(parse_root_id("t42-sub", 99), 42);
        assert_eq!(parse_root_id("default", 99), 99);
    }

    #[test]
    fn record_execution_persists_queryable_sqlite3_rows() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("relay-audit-test-{}", nanos));
        let db = dir.join("audit.db");
        let db_str = db.to_string_lossy().to_string();

        let rec = AuditRecord {
            ts_ms: 1_798_460_000_000,
            agent: "gw".into(),
            task_id: 98501,
            root_id: 98500,
            session_key: "t98500".into(),
            model: "default".into(),
            status: "ok".into(),
            duration_ms: 12340,
            tokens_in: 4200,
            tokens_cached_in: 3000,
            tokens_out: 650,
            cost_usd: 0.0125,
            prompt_preview: "@gw verify frontier cube auto-routing".into(),
            outcome_preview: "Cube auto-routing verified on seed node.".into(),
            worktree: "/tmp/wt-98501".into(),
        };
        record_execution(&db_str, &rec).expect("sqlite3 audit write should succeed");

        let out = Command::new("python3")
            .arg("-c")
            .arg("import sqlite3, sys; c=sqlite3.connect(sys.argv[1]); r=c.execute('SELECT agent, task_id, root_id, status, tokens_in FROM executions').fetchall(); print(r)")
            .arg(&db_str)
            .output()
            .expect("query sqlite3");
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("('gw', 98501, 98500, 'ok', 4200)"),
            "unexpected rows: {}",
            stdout
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
