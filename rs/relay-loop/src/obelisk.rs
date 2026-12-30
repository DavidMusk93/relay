//! Optional Obelisk session-evidence integration for relay-loop.
//!
//! Obelisk indexes persisted coding-agent sessions (SQLite + FTS5) and can
//! query them through a bounded CLI. Pre-flight evidence is advisory: a
//! missing binary, non-zero exit, timeout, or malformed output never blocks a
//! turn. Relay's Pi session directory can be indexed by pointing a dedicated
//! `obelisk_home` at the relay session tree; `PI_CODING_AGENT_SESSION_DIR` is
//! passed only to the Obelisk subprocess.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::runner::{json_bool_field, json_str_field};
use crate::{one_line, Config};

const OBELISK_PREFLIGHT_LIMIT: &str = "4";

pub(crate) fn session_hint(cfg: &Config) -> String {
    let cmd = cfg.obelisk_cmd.trim();
    let cmd = if cmd.is_empty() { "obelisk" } else { cmd };
    let local = if cfg.obelisk_local { "--local " } else { "" };
    format!(
        "Obelisk session evidence: before re-deriving prior work, query persisted coding-agent sessions: `{cmd} {local}--search \"<unique id or literal error>\" --limit 8 --snippet-tokens 24 --context-limit 1` or `{cmd} {local}--query <file.mjs>` (search/messages/failures/fileHistory/summaries/sql); scope by projectPath/sessionId, skip session.is_invoking results, cite session_id/message_uuid, and verify raw evidence before acting."
    )
}

pub(crate) fn preflight_obelisk(cfg: &Config, body: &str) -> String {
    if !cfg.obelisk {
        return String::new();
    }
    let query = crate::preflight_nmem_query(body);
    if query.is_empty() {
        return String::new();
    }
    let Some(stdout) = run_search(cfg, &query) else {
        return String::new();
    };
    format_evidence(&stdout, &query, cfg.obelisk_max_chars)
}

fn resolve_path(raw: &str, base: Option<&Path>) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let expanded = if trimmed == "~" {
        env::var_os("HOME").map(PathBuf::from)?
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join(rest))?
    } else {
        PathBuf::from(trimmed)
    };
    if expanded.is_absolute() {
        return Some(expanded);
    }
    let root = base
        .map(Path::to_path_buf)
        .or_else(|| env::current_dir().ok())?;
    Some(root.join(expanded))
}

fn run_search(cfg: &Config, query: &str) -> Option<String> {
    let command = cfg.obelisk_cmd.trim();
    if command.is_empty() {
        return None;
    }
    let timeout = cfg.obelisk_timeout_secs.max(1).to_string();
    let mut cmd = Command::new("timeout");
    cmd.arg(&timeout).arg(command);
    if cfg.obelisk_local {
        cmd.arg("--local");
    }
    cmd.args([
        "--search",
        query,
        "--limit",
        OBELISK_PREFLIGHT_LIMIT,
        "--snippet-tokens",
        "24",
        "--context-limit",
        "0",
    ]);
    let home = resolve_path(&cfg.obelisk_home, None);
    if let Some(home) = home.as_ref() {
        cmd.env("OBELISK_HOME", home);
    }
    let pi_root_raw = if !cfg.obelisk_pi_root.trim().is_empty() {
        cfg.obelisk_pi_root.trim()
    } else if !cfg.obelisk_home.trim().is_empty() {
        cfg.session_dir.trim()
    } else {
        ""
    };
    if !pi_root_raw.is_empty() {
        if let Some(root) = resolve_path(pi_root_raw, None) {
            cmd.env("PI_CODING_AGENT_SESSION_DIR", root);
        }
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

fn format_evidence(stdout: &str, query: &str, max_chars: usize) -> String {
    let trimmed = stdout.trim();
    if trimmed.is_empty() || !trimmed.starts_with('[') {
        return String::new();
    }
    let wrapped = format!("{{\"hits\":{trimmed}}}");
    let hits = crate::json_object_array_field(&wrapped, "hits");
    if hits.is_empty() {
        return String::new();
    }
    let mut out = format!(
        "\nPre-flight Obelisk evidence for '{}' (advisory; verify raw evidence before acting; scope follow-up queries by session_id):\n",
        one_line(query, 120)
    );
    let mut seen: Vec<String> = Vec::new();
    let mut shown = 0usize;
    for hit in hits {
        if shown >= 4 || out.chars().count() >= max_chars {
            break;
        }
        let Some(message) = crate::json_object_field(hit, "message") else {
            continue;
        };
        let Some(session) = crate::json_object_field(hit, "session") else {
            continue;
        };
        if json_bool_field(session, "is_invoking").unwrap_or(false) {
            continue;
        }
        let session_id = json_str_field(session, "id").unwrap_or_default();
        let message_uuid = json_str_field(message, "uuid").unwrap_or_default();
        let snippet = json_str_field(message, "text").unwrap_or_default();
        if session_id.is_empty()
            || snippet.trim().is_empty()
            || seen.iter().any(|id| id == &message_uuid)
        {
            continue;
        }
        seen.push(message_uuid.clone());
        let role = json_str_field(message, "role").unwrap_or_else(|| "message".to_string());
        let timestamp = json_str_field(message, "timestamp").unwrap_or_default();
        let title = json_str_field(session, "title").unwrap_or_default();
        let line = format!(
            "- session_id={} message_uuid={} role={} timestamp={} title={} :: {}\n",
            session_id,
            message_uuid,
            role,
            timestamp,
            clip_chars(&title.replace('\n', " ").trim(), 100),
            clip_chars(&snippet.replace('\n', " ").trim(), 360)
        );
        if out.chars().count() + line.chars().count() > max_chars && shown > 0 {
            break;
        }
        let remaining = max_chars.saturating_sub(out.chars().count()).max(1);
        out.push_str(&clip_chars(&line, remaining));
        shown += 1;
    }
    if shown == 0 {
        return String::new();
    }
    if out.chars().count() > max_chars {
        clip_chars(&out, max_chars)
    } else {
        out
    }
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return "…".chars().take(max_chars).collect();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bounded_evidence_and_skips_invoking_sessions() {
        let json = r#"[
          {"message":{"uuid":"pi:s1:entry:1","role":"user","timestamp":"2026-12-30T10:00:00Z","text":"Doubao disk alert\nsecond line"},"session":{"id":"pi:s1","title":"Doubao disk failure","is_invoking":false}},
          {"message":{"uuid":"pi:self:entry:1","role":"user","timestamp":"2026-12-30T10:01:00Z","text":"current session should be skipped"},"session":{"id":"pi:self","title":"current","is_invoking":true}}
        ]"#;
        let block = format_evidence(json, "doubao disk", 1000);
        assert!(block.contains("Pre-flight Obelisk evidence"), "{block}");
        assert!(block.contains("session_id=pi:s1"), "{block}");
        assert!(block.contains("message_uuid=pi:s1:entry:1"), "{block}");
        assert!(block.contains("Doubao disk failure"), "{block}");
        assert!(block.contains("second line"), "{block}");
        assert!(!block.contains("current session"), "{block}");
        assert!(block.chars().count() <= 1000, "{}", block.chars().count());
        assert!(format_evidence("[]", "x", 1000).is_empty());
        assert!(format_evidence("not-json", "x", 1000).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn runs_fake_obelisk_with_dedicated_home_and_pi_root() {
        use std::os::unix::fs::PermissionsExt;

        let dir = env::temp_dir().join(format!("relay-obelisk-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let script = dir.join("fake-obelisk");
        let env_log = dir.join("env.log");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"${{OBELISK_HOME:-}}\" \"${{PI_CODING_AGENT_SESSION_DIR:-}}\" \"$*\" > '{}'\ncat <<'JSON'\n[{{\"message\":{{\"uuid\":\"pi:s1:entry:1\",\"role\":\"user\",\"timestamp\":\"2026-12-30T10:00:00Z\",\"text\":\"smq_mirror 30249 disk alert\"}},\"session\":{{\"id\":\"pi:s1\",\"title\":\"mirror disk\",\"is_invoking\":false}}}}]\nJSON\n",
                env_log.display()
            ),
        )
        .expect("script");
        let mut permissions = fs::metadata(&script).expect("meta").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&script, permissions).expect("chmod");
        let mut cfg = Config::default();
        cfg.obelisk = true;
        cfg.obelisk_cmd = script.display().to_string();
        cfg.obelisk_home = dir.join("home").display().to_string();
        cfg.session_dir = dir.join("sessions").display().to_string();
        cfg.obelisk_timeout_secs = 5;
        cfg.obelisk_max_chars = 1200;
        let block = preflight_obelisk(&cfg, "check smq_mirror cluster 30249 disk alert");
        assert!(block.contains("session_id=pi:s1"), "{block}");
        assert!(block.contains("smq_mirror 30249"), "{block}");
        let logged = fs::read_to_string(&env_log).expect("env log");
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(lines.len(), 3, "{logged}");
        assert!(lines[0].ends_with("/home"), "{logged}");
        assert!(lines[1].ends_with("/sessions"), "{logged}");
        assert!(lines[2].contains("--local --search"), "{logged}");
        let _ = fs::remove_dir_all(&dir);
    }
}
