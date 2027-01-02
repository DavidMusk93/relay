use super::*;

#[test]
fn truncate_reply_respects_utf8_boundaries() {
    // 3-byte UTF-8 character ('—') straddling byte 10
    let s = "123456789——tail";
    let out = truncate_reply(s, 10);
    assert!(out.starts_with("123456789\n...[truncated by relay-loop]"));
    assert!(truncate_reply("short", 12000) == "short");
}

#[test]
fn truncate_reply_preserves_head_and_tail_and_collapses_carriage_returns() {
    let cr = "Downloading 10%\rDownloading 50%\rDownloading 100%\r\nDone\r\n";
    assert_eq!(collapse_carriage_returns(cr), "Downloading 100%\nDone\n");

    let mut big = String::from("HEADER_ERROR_LINE_1\nHEADER_CONTEXT_LINE_2\n");
    for i in 0..80 {
        big.push_str(&format!("middle filler line {} with padding text 0123456789\n", i));
    }
    big.push_str("TAIL_ROOT_CAUSE_LINE\nVERDICT: FAIL\n");
    let out = truncate_reply(&big, 400);
    assert!(out.len() <= 400, "output {} bytes must stay within max_bytes=400", out.len());
    assert!(out.contains("HEADER_ERROR_LINE_1"), "must keep 1/3 head");
    assert!(out.contains("TAIL_ROOT_CAUSE_LINE"), "must keep 2/3 tail");
    assert!(out.contains("VERDICT: FAIL"), "must preserve final verdict at tail");
    assert!(out.contains("bytes omitted (lines "), "must include omission line range marker");

    // Single long line with no newlines must never fabricate lines 2-2 of 1
    let single = "A".repeat(400);
    let single_out = truncate_reply(&single, 200);
    assert!(single_out.len() <= 200, "single-line output {} must stay <= 200", single_out.len());
    assert!(single_out.contains("(lines 1-1 of 1)"), "single-line range must be 1-1 of 1, got: {}", single_out);
    assert!(truncate_reply("x".repeat(200).as_str(), 127).contains("[truncated by relay-loop]"));
    assert!(truncate_reply("x".repeat(200).as_str(), 128).len() <= 128);
}

#[test]
fn strip_ansi_and_redact_secrets_masks_colored_bearer_and_preserves_placeholders() {
    // jq -C style ANSI codes between Authorization and Bearer value must not hide the secret
    let colored = "\x1b[1;34m\"Authorization\"\x1b[0m: \x1b[32m\"Bearer opaque-secret-value-9988\"\x1b[0m";
    let cleaned = clean_output_text(colored);
    assert!(!cleaned.contains('\x1b'), "ANSI escapes must be stripped");
    assert!(!cleaned.contains("opaque-secret-value-9988"), "bearer token must be redacted, got: {}", cleaned);
    assert!(cleaned.contains("Bearer [REDACTED]"), "must preserve Bearer label with [REDACTED]");

    // Auth token= and vendor key prefixes are redacted
    let auth_tok = "authorization = token my-opaque-session-token-12345 and sk-live1234567890abcdef";
    let red = clean_output_text(auth_tok);
    assert!(!red.contains("my-opaque-session-token-12345"));
    assert!(!red.contains("sk-live1234567890abcdef"));

    // Documentation placeholders and prose must NOT be redacted
    for ph in [
        "curl -H \"Authorization: Bearer $API_KEY_2\"",
        "curl -H \"Authorization: Bearer ${API_KEY_2}\"",
        "curl -H \"Authorization: Bearer <your-token-1>\"",
        "curl -H \"Authorization: Bearer YOUR_API_KEY_1\"",
        "curl -H \"Authorization: Bearer process.env.KEY_1\"",
        "Use Bearer authentication for API calls",
        "author token description here",
    ] {
        let out = clean_output_text(ph);
        assert_eq!(out, ph, "placeholder/prose must not be redacted: {}", ph);
    }

    // UTF-8 safety on ESC + multibyte char, tab/quote Bearer, @-containing secret, and CJK before authorization
    assert_eq!(strip_ansi("\x1béok"), "ok");
    let tricky = "中文前缀 authorization = token secret@part#9988; Bearer\t\"tab-secret@xyz99\"";
    let tricky_out = clean_output_text(tricky);
    assert!(!tricky_out.contains("secret@part#9988"), "must redact full token including @/#: {}", tricky_out);
    assert!(!tricky_out.contains("tab-secret@xyz99"), "must redact tab+quoted bearer: {}", tricky_out);
}

#[test]
fn truncate_reply_with_spill_writes_0600_redacted_full_archive_and_evicts_ring() {
    let dir = std::env::temp_dir().join(format!("relay-overflow-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);

    let mut big = String::from("HEAD_MARKER\n");
    for i in 0..80 {
        if i == 40 {
            big.push_str("MIDDLE_SENTINEL Authorization: Bearer super-secret-middle-9988\n");
        } else {
            big.push_str(&format!("line {} filler 0123456789abcdef\n", i));
        }
    }
    big.push_str("TAIL_VERDICT_FAIL\n");

    let out = truncate_reply_with_spill(&big, 500, Some(&dir), "review-42");
    assert!(out.len() <= 500, "spilled reply {} must stay <= 500", out.len());
    assert!(out.contains("HEAD_MARKER"));
    assert!(out.contains("TAIL_VERDICT_FAIL"));
    assert!(out.contains("Full: "), "omission marker must reference spilled path: {}", out);

    // Extract spilled path and verify 0600 mode, full middle preserved, and secret redacted
    let pstart = out.find("Full: ").unwrap() + 6;
    let pend = out[pstart..].find(". ...").unwrap() + pstart;
    let spilled = Path::new(&out[pstart..pend]);
    assert!(spilled.is_file(), "spilled file must exist: {:?}", spilled);
    let archived = fs::read_to_string(spilled).unwrap();
    assert!(archived.contains("MIDDLE_SENTINEL"), "archive must preserve unclipped middle");
    assert!(!archived.contains("super-secret-middle-9988"), "archive must redact secrets");
    assert!(archived.contains("Bearer [REDACTED]"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let fmode = fs::metadata(spilled).unwrap().permissions().mode() & 0o777;
        let dmode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(fmode, 0o600, "archive file must be 0600");
        assert_eq!(dmode, 0o700, "archive dir must be 0700");
    }

    // Ring eviction under tiny dir_cap (400 bytes) keeps newest file and drops older ones
    let (_p1, c1) = spill_overflow_archive(&dir, "evict", &"X".repeat(300), 400).unwrap();
    assert!(!c1);
    std::thread::sleep(std::time::Duration::from_millis(15));
    let (p2, c2) = spill_overflow_archive(&dir, "evict", &"Y".repeat(300), 400).unwrap();
    assert!(!c2);
    assert!(p2.is_file(), "newest file must survive ring eviction");
    let count = fs::read_dir(&dir).unwrap().count();
    assert_eq!(count, 1, "older files must be evicted when exceeding dir_cap");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn output_shaping_matches_shared_cross_runtime_golden_fixture() {
    let raw = include_str!("../../../tests/fixtures/output_shaping_golden.json");
    let cases = parse_golden_cases(raw);
    assert!(cases.len() >= 6, "golden fixture must contain >= 6 cases");
    for (name, input, expected) in cases {
        let actual = clean_output_text(&input);
        assert_eq!(actual, expected, "golden fixture mismatch on case `{}`", name);
    }
}

#[test]
fn provider_auth_401_emits_operator_blocker_and_suppresses_review_escalation() {
    let mut cfg = Config::default();
    cfg.name = "gw".into();
    cfg.l1_review_agent = "opencode".into();
    cfg.escalation_agent = "opencode".into();
    let t = Task {
        id: 159364,
        from: "lead".into(),
        body: "test".into(),
        kind: "task".into(),
        reply_to: 159278,
        depth: 0,
        chain: vec![],
        cancel: Arc::new(CancelHandle::new()),
    };
    let res = RunResult {
        output: String::new(),
        succeeded: false,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: "runner exited with status 1".into(),
        stderr_tail: "ERROR failed to refresh models before get_model_info: unexpected status 401 Unauthorized: Trae get_detail_param returned status 401 Unauthorized".into(),
        trace_tail: String::new(),
    };

    assert!(provider_auth_detail(&res).is_some(), "must classify Trae 401 as provider auth failure");
    assert!(!output_side_effects_allowed(&res), "401 turn must suppress side effects");
    assert_eq!(
        escalation_target(&cfg, &t, &["gw".into()], &res, false),
        None,
        "#159368 regression: 401 auth failure must NOT escalate an L1 review to @opencode"
    );
    let rep = report_json_with_diff("gw", &res, &[], None, &[]);
    assert!(rep.contains("provider auth expired (401)"), "report chip must surface 401 auth expiry: {}", rep);
    assert!(rep.contains("traex login"), "report narrative must include traex login remediation");
}

fn parse_golden_cases(raw: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(idx) = raw[pos..].find("\"name\"") {
        let start = pos + idx;
        let Some(end) = raw[start..].find('}') else { break };
        let obj = &raw[start..start + end + 1];
        let name = json_field_str(obj, "name").unwrap_or_default();
        let input = json_field_str(obj, "input").unwrap_or_default();
        let expected = json_field_str(obj, "expected").unwrap_or_default();
        if !name.is_empty() {
            out.push((name, input, expected));
        }
        pos = start + end + 1;
    }
    out
}

fn json_field_str(obj: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\":", key);
    let kpos = obj.find(&needle)? + needle.len();
    let rest = obj[kpos..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut i = 1;
    let mut out = String::new();
    while i < bytes.len() {
        if bytes[i] == b'"' {
            return Some(out);
        }
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' if i + 4 < bytes.len() => {
                    let hex = &rest[i + 1..i + 5];
                    if let Ok(code) = u32::from_str_radix(hex, 16) {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    i += 4;
                }
                other => out.push(other as char),
            }
            i += 1;
            continue;
        }
        let ch = rest[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

#[test]
fn tool_usage_note_counts_nmem_cbm_and_grep() {
    assert_eq!(tool_usage_note("+0s :: turn 1 started"), None);
    let trace = [
        "+0s -> nowledge-mem.read_working_memory",
        "+1s -> bash · nmem m search relay",
        "+2s -> codebase-memory-mcp.search_graph",
        "+3s -> Grep · renderDiff",
        "+4s -> bash · rg -n foo src/",
        "+5s -> bash · make test",
    ].join("\n");
    assert_eq!(
        tool_usage_note(&trace).as_deref(),
        Some("tools: nmem=2 cbm=1 grep=2 total=6")
    );
    let d = Config::default();
    assert!(d.nmem_hint.contains("nmem"));
    assert!(d.nmem_hint.contains("codebase-memory-mcp"));
    assert!(d.nmem_hint.contains("rg/grep"));
}

#[test]
fn agy_prompt_includes_preamble_and_nmem_hint() {
    let mut cfg = Config::default();
    cfg.preamble = "Team rule one.".into();
    cfg.nmem_hint = "Use nmem.".into();
    let p = build_agy_prompt(&cfg, "Do task");
    assert!(p.contains("Team rule one."));
    assert!(p.contains("Use nmem."));
    assert!(p.ends_with("\n\nDo task"));
}

#[test]
fn harness_value_comments_are_stripped_but_hash_targets_survive() {
    assert_eq!(strip_value_comment("900   # silence budget"), "900");
    assert_eq!(strip_value_comment("#chatroom"), "#chatroom");
    assert_eq!(strip_value_comment(" #chatroom"), "#chatroom");
    assert_eq!(strip_value_comment("chatroom"), "chatroom");
    let mut cfg = Config::default();
    apply_kv(&mut cfg, "turn_timeout", strip_value_comment("900   # silence budget"));
    apply_kv(&mut cfg, "turn_silence_kill", strip_value_comment("1800 # hard silence stop"));
    apply_kv(&mut cfg, "turn_cap", strip_value_comment("3600 # hard cap"));
    apply_kv(&mut cfg, "reply_to", strip_value_comment("#chatroom"));
    assert_eq!(cfg.turn_timeout_secs, 900);
    assert_eq!(cfg.turn_silence_kill_secs, 1800);
    assert_eq!(cfg.turn_cap_secs, 3600);
    assert_eq!(cfg.reply_to, "#chatroom");
}

#[test]
fn apply_kv_parses_and_overrides() {
    let mut cfg = Config::default();
    apply_kv(&mut cfg, "name", "\"alice\"");
    apply_kv(&mut cfg, "runner", "agy");
    apply_kv(&mut cfg, "max_turns", "12");
    apply_kv(&mut cfg, "trigger_kinds", "task, review , ");
    assert_eq!(cfg.name, "alice");
    assert_eq!(cfg.runner, "agy");
    assert_eq!(cfg.max_turns, 12);
    assert_eq!(cfg.trigger_kinds_vec(), vec!["task", "review"]);
}

#[test]
fn apply_kv_parses_obelisk_policy_and_bounds() {
    let mut cfg = Config::default();
    apply_kv(&mut cfg, "obelisk", "on");
    apply_kv(&mut cfg, "obelisk_cmd", "/opt/tools/obelisk");
    apply_kv(&mut cfg, "obelisk_home", ".tmp/relay-obelisk");
    apply_kv(&mut cfg, "obelisk_pi_root", ".tmp/sessions/pi-go");
    apply_kv(&mut cfg, "obelisk_local", "0");
    apply_kv(&mut cfg, "obelisk_timeout_secs", "999");
    apply_kv(&mut cfg, "obelisk_max_chars", "50");
    assert!(cfg.obelisk);
    assert_eq!(cfg.obelisk_cmd, "/opt/tools/obelisk");
    assert_eq!(cfg.obelisk_home, ".tmp/relay-obelisk");
    assert_eq!(cfg.obelisk_pi_root, ".tmp/sessions/pi-go");
    assert!(!cfg.obelisk_local);
    assert_eq!(cfg.obelisk_timeout_secs, 60);
    assert_eq!(cfg.obelisk_max_chars, 200);
    assert!(obelisk::session_hint(&cfg).contains("--search"));
    assert!(obelisk::session_hint(&cfg).contains("Obelisk session evidence"));
}

#[test]
fn report_json_carries_status_narrative_trace_and_notes() {
    let base = |output: &str, timed_out: bool, err: &str, trace: &str| RunResult {
        output: output.into(), succeeded: false, timed_out, cancelled: false, spawn_error: None,
        error_detail: String::new(), stderr_tail: err.into(), trace_tail: trace.into(),
    };
    let timed = report_json("pi-od", &base("", true, "", "+1s turn 1 started\n+3s -> bash: ls"), &[]);
    assert!(timed.contains("\"status\":\"timeout\""), "{}", timed);
    assert!(timed.contains("\"chip\":\"agent pi-od timed out before producing output\""), "{}", timed);
    assert!(timed.contains("\"+3s -> bash: ls\""), "timeout keeps the trace: {}", timed);
    let partial = report_json("pi-od", &base("half an answer", true, "", "+1s turn 1 started"), &[]);
    assert!(partial.contains("\"chip\":\"timed out — partial output\""), "{}", partial);
    assert!(partial.contains("half an answer"), "{}", partial);
    let err = report_json("pi-od", &base("", false, "auth failed", ""), &[]);
    assert!(err.contains("\"status\":\"error\"") && err.contains("auth failed"), "{}", err);
    let prio = report_json("flowkit", &RunResult {
        error_detail: "Your Trae access token has expired".into(),
        ..base("", false, "unrelated stderr", "")
    }, &[]);
    assert!(prio.contains("Your Trae access token has expired") && !prio.contains("unrelated stderr"), "{}", prio);
    let ok = RunResult { output: "done".into(), succeeded: true, timed_out: false, cancelled: false,
                         spawn_error: None, error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new() };
    let mut notes = vec!["dispatched @velox (depth 1, message #7)".to_string()];
    let body = report_json("pi-od", &ok, &notes);
    assert!(body.contains("\"status\":\"ok\""), "{}", body);
    assert!(body.contains("\"narrative\":\"done\""), "{}", body);
    assert!(!body.contains("\"chip\""), "an ok run needs no chip: {}", body);
    assert!(body.contains("dispatched @velox"), "{}", body);
    notes.clear();
    let stopped = report_json("pi-od", &RunResult { cancelled: true, ..base("", false, "", "") }, &notes);
    assert!(stopped.contains("\"status\":\"stopped\"") && stopped.contains("stopped by operator"), "{}", stopped);
}

#[test]
fn claim_lease_uses_short_heartbeat_backed_window() {
    let mut cfg = Config::default();
    cfg.turn_cap_secs = 28_800;
    assert_eq!(claim_lease_ms(&cfg), 180_000, "3-min heartbeat lease prevents 8-hour zombie locks");
    assert!(LEASE_RENEW_INTERVAL_SECS * 1000 < LEASE_MS as u64, "renewal must fire well before lease expiry");
}

#[test]
fn session_rotation_honours_turn_and_token_budgets() {
    assert!(!rotation_due(0, 0, 0, 0), "0/0 disables rotation");
    assert!(!rotation_due(39, 599_999, 40, 600_000));
    assert!(rotation_due(40, 0, 40, 600_000), "turn budget reached");
    assert!(rotation_due(3, 600_000, 40, 600_000), "last turn's input reached the token budget");
    assert!(!rotation_due(999, 999_999, 0, 0), "explicit 0 keeps one session forever");
    assert!(rotation_due(5, 10, 5, 0), "turn budget alone is enough");
    // Codex/traex report cumulative usage across internal turns; that number
    // must never be compared against the per-turn context ceiling.
    let codex_cumulative_usage = true;
    let rotation_turns = if codex_cumulative_usage { 0 } else { 1u64 };
    let rotation_tokens = if codex_cumulative_usage { 0 } else { 63_338_962u64 };
    assert!(!rotation_due(rotation_turns, rotation_tokens, 30, 400_000),
        "cumulative traex/codex usage must not rotate the bound session");
    let codex_forced = if false { 0 } else { 1u64 };
    assert!(rotation_due(codex_forced, 500_000, 30, 400_000),
        "per-turn runner usage above the ceiling still rotates");
}

#[test]
fn zero_budgets_mean_run_forever() {
    let now = Instant::now();
    let idle_long_ago = now - Duration::from_secs(86_400);
    let started_long_ago = Some(now - Duration::from_secs(86_400));
    // all budgets zero -> never self-exit, even after a day of silence
    assert!(!self_exit_due(3, 0, idle_long_ago, started_long_ago, 0, 0));
    assert!(!self_exit_due(0, 0, idle_long_ago, started_long_ago, 0, 0));
    // explicit budgets still fire
    assert!(self_exit_due(3, 0, idle_long_ago, started_long_ago, 7200, 0));
    assert!(self_exit_due(0, 0, now, started_long_ago, 0, 7200));
    assert!(self_exit_due(100, 100, now, started_long_ago, 0, 0));
    // idle only applies after at least one turn
    assert!(!self_exit_due(0, 0, idle_long_ago, started_long_ago, 7200, 0));
}

#[test]
fn turn_clock_bounds_silence_and_hard_cap() {
    let now = Instant::now();
    let idle = Duration::from_secs(300);
    let silence_kill = Duration::from_secs(900);
    let cap = Duration::from_secs(3600);
    // long but chatty: last event 5s ago, 20 minutes in -> still running
    assert_eq!(turn_state(now - Duration::from_secs(1200), now - Duration::from_secs(5), idle, silence_kill, cap), TurnState::Running);
    // silent past the idle budget -> stalled (warn only)
    assert_eq!(turn_state(now - Duration::from_secs(600), now - Duration::from_secs(301), idle, silence_kill, cap), TurnState::Stalled);
    // silent past the silence kill budget -> graceful stop
    assert_eq!(turn_state(now - Duration::from_secs(1200), now - Duration::from_secs(901), idle, silence_kill, cap), TurnState::SilenceExceeded);
    // silence kill disabled (0) -> stays Stalled instead of killing
    assert_eq!(turn_state(now - Duration::from_secs(1200), now - Duration::from_secs(901), idle, Duration::ZERO, cap), TurnState::Stalled);
    // past the hard cap -> stop even if it just emitted
    assert_eq!(turn_state(now - Duration::from_secs(3601), now - Duration::from_secs(1), idle, silence_kill, cap), TurnState::CapExceeded);
    // defaults: 15m silence warn, 20m silence kill, 8h hard wall-clock cap
    let d = Config::default();
    assert_eq!(d.turn_timeout_secs, 900);
    assert_eq!(d.turn_silence_kill_secs, 1200);
    assert_eq!(d.turn_cap_secs, 28800);
}

#[test]
fn rate_limit_retry_triggers_even_after_silence_kill() {
    let res = RunResult {
        output: "partial".into(),
        succeeded: false,
        timed_out: true,
        cancelled: false,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: "Trae chat error: Per-minute request or token limit exceeded. code=4070".into(),
        trace_tail: String::new(),
    };
    assert!(should_retry_rate_limit(&res));
    let cancelled = RunResult { cancelled: true, ..res };
    assert!(!should_retry_rate_limit(&cancelled));
}

#[test]
fn review_verdict_parses_explicit_lines_blocks_and_json() {
    assert_eq!(parse_review_verdict("All green.\nVERDICT: PASS", ""), (ReviewVerdict::Pass, "line"));
    assert_eq!(parse_review_verdict("- **VERDICT: FAIL** \npath:1 bug", ""), (ReviewVerdict::Fail, "line"));
    let block = "findings...\n```relay-verdict\n{\"verdict\":\"fail\",\"findings\":[]}\n```";
    assert_eq!(parse_review_verdict(block, ""), (ReviewVerdict::Fail, "block"));
    assert_eq!(parse_review_verdict("no explicit verdict here", ""), (ReviewVerdict::Unknown, "missing"));
    // Trace tail fallback only participates when the final output omits a verdict.
    assert_eq!(parse_review_verdict("", "+1s >> VERDICT: PASS"), (ReviewVerdict::Pass, "line"));
    // Generic prose containing the word fail must not be misread as a verdict.
    assert_eq!(parse_review_verdict("I could not fail to notice the bug", ""), (ReviewVerdict::Unknown, "missing"));
}

#[test]
fn review_bounce_target_picks_caller_and_refuses_self_or_system() {
    let mk = |from: &str, chain: Vec<String>| Task {
        id: 7, from: from.into(), kind: "review".into(), body: String::new(), reply_to: 0,
        depth: 1, chain, cancel: Arc::new(CancelHandle::new()),
    };
    assert_eq!(review_bounce_target(&mk("fd", vec!["fd".into()]), "opencode"), Some("fd".into()));
    assert_eq!(review_bounce_target(&mk("fd", vec!["lead".into(), "se".into()]), "opencode"), Some("se".into()));
    assert_eq!(review_bounce_target(&mk("fd", vec!["lead".into()]), "opencode"), None);
    assert_eq!(review_bounce_target(&mk("system", vec![]), "opencode"), None);
    assert_eq!(review_bounce_target(&mk("opencode", vec!["opencode".into()]), "opencode"), None);
}

#[test]
fn review_report_json_carries_machine_readable_verdict() {
    let report = String::from("{\"v\":1,\"status\":\"ok\",\"notes\":[]}");
    let out = attach_review_verdict_json(report, ReviewVerdict::Fail, "line");
    assert!(out.contains("\"verdict\":{\"result\":\"fail\",\"source\":\"line\"}"), "{}", out);
    assert!(out.ends_with("}"));
}

#[test]
fn review_packet_renders_diff_receipts_and_narrative() {
    let res = RunResult {
        output: "Implemented the fix; tests pass.".into(),
        succeeded: true, timed_out: false, cancelled: false, spawn_error: None,
        error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new(),
    };
    let diff = worktree::DiffSummary {
        files: vec![worktree::DiffFile { path: "src/a.rs".into(), adds: 3, dels: 1 }],
        adds: 3, dels: 1,
        patch: "diff --git a/src/a.rs b/src/a.rs\n+let x = 1;\n".into(),
        truncated: false,
        hash: "abc123".into(),
    };
    let notes = vec!["lint: code-lint ok (1 file)".to_string(), "lint: md-lint ok (1 file)".to_string()];
    let body = report_json_with_diff("opendesign", &res, &notes, Some(&diff), &[]);
    let packet = render_forwarded_report_packet(42, &body).unwrap_or_default();
    assert!(!packet.is_empty(), "packet must render");
    assert!(packet.contains("report #42"), "{}", packet);
    assert!(packet.contains("status: ok"), "{}", packet);
    assert!(packet.contains("diff: sha256=abc123 files=1 (+3 -1)"), "{}", packet);
    assert!(packet.contains("src/a.rs (+3 -1)"), "{}", packet);
    assert!(packet.contains("+let x = 1;"), "{}", packet);
    assert!(packet.contains("lint: code-lint ok (1 file)"), "{}", packet);
    assert!(packet.contains("lint: md-lint ok (1 file)"), "{}", packet);
    assert!(packet.contains("Implemented the fix; tests pass."), "{}", packet);
    let plain = render_forwarded_report_packet(7, "raw narrative").unwrap_or_default();
    assert!(!plain.is_empty(), "plain packet must render");
    assert!(plain.contains("Auto-forwarded context from report #7"), "{}", plain);
    assert!(plain.contains("raw narrative"), "{}", plain);
}

#[test]
fn review_request_body_forbids_dispatch_and_carries_diff_hash() {
    let body = build_review_request_body(
        "L1 fast review", "opendesign", "standard", 11, 22,
        "uncovered relay-contract item(s) x with no relay-dispatch", Some("abcdef0123456789"),
    );
    assert!(body.contains("diff_hash=abcdef0123456789"), "{}", body);
    assert!(body.contains("VERDICT: PASS") && body.contains("VERDICT: FAIL"), "{}", body);
    assert!(body.contains("Do NOT dispatch another agent"), "{}", body);
    assert!(!body.to_ascii_lowercase().contains("emit a crisp"), "{}", body);
    let no_hash = build_review_request_body("SOTA review", "opendesign", "standard", 11, 22, "timeout", None);
    assert!(!no_hash.contains("diff_hash="), "{}", no_hash);
}

#[test]
fn review_diff_dedupe_requires_complete_readback_and_matching_hash() {
    let prior = vec!["0123456789abcdef0123".to_string()];
    assert!(review_diff_already_reviewed(Some("0123456789abcdef0123"), true, &prior));
    assert!(!review_diff_already_reviewed(Some("0123456789abcdef0123"), false, &prior));
    assert!(!review_diff_already_reviewed(Some("ffffffffffffffffffff"), true, &prior));
    assert!(!review_diff_already_reviewed(None, true, &prior));
    assert!(!review_diff_already_reviewed(Some(""), true, &prior));
}

#[test]
fn thread_page_collects_review_diff_hashes() {
    let page = r#"{"root":1,"has_more":false,"messages":[{"id":1,"from":"lead","kind":"task","state":"done","body":"go"},{"id":2,"from":"opendesign","kind":"report","state":"done","reply_to":1,"body":"{}"},{"id":3,"from":"opendesign","kind":"review","state":"done","reply_to":2,"body":"L1 fast review requested; diff_hash=0123456789abcdef0123"},{"id":4,"from":"opendesign","kind":"review","state":"done","reply_to":2,"body":"review without a diff hash"}]}"#;
    let p = parse_thread_page(page, 0);
    assert_eq!(p.review_count, 2);
    assert_eq!(p.review_diff_hashes, vec!["0123456789abcdef0123".to_string()]);
    assert_eq!(extract_review_diff_hash("diff_hash=none"), None);
    assert_eq!(extract_review_diff_hash("diff_hash=0123456789abcdef0123\n"), Some("0123456789abcdef0123".into()));
    let mut rb = ThreadReadback::new(1, LookupState::Available);
    assert!(merge_thread_page(&mut rb, &p, true));
    assert_eq!(rb.review_diff_hashes, vec!["0123456789abcdef0123".to_string()]);
}

#[test]
fn config_default_runs_deterministic_post_lint_and_lists_applets() {
    let d = Config::default();
    assert!(d.post_lint, "deterministic applet gate must be on by default");
    assert!(d.nmem_hint.contains("mr-deliver"), "{}", d.nmem_hint);
    assert!(d.nmem_hint.contains("nmem-lint"), "{}", d.nmem_hint);
}

#[test]
fn thread_page_marks_review_escalation_records() {
    let page = r#"{"root":1,"has_more":false,"messages":[{"id":1,"from":"lead","kind":"task","state":"done","body":"go"},{"id":2,"from":"opencode","kind":"report","state":"done","reply_to":1,"body":"{}"},{"id":3,"from":"opencode","kind":"review","state":"done","reply_to":2,"body":"rev"},{"id":4,"from":"system","kind":"review_escalation","state":"done","reply_to":3,"body":"SLA"}]}"#;
    let p = parse_thread_page(page, 0);
    assert!(p.has_messages);
    assert_eq!(p.review_count, 1);
    assert!(p.review_escalated);
}

#[test]
fn extract_successor_id_flags_unfinished_handoffs() {
    assert_eq!(extract_successor_id("`successor_id`: velox-new-clang1606-migration"), Some("velox-new-clang1606-migration".into()));
    assert_eq!(extract_successor_id("+6007s >> successor_id: phase-2-rss\n"), Some("phase-2-rss".into()));
    assert_eq!(extract_successor_id("successor_id: none"), None);
    assert_eq!(extract_successor_id("successor_id: pending\nsuccessor_id: none"), None);
    assert_eq!(extract_successor_id("交付保持不变，`successor_id: none`。"), None);
    assert_eq!(extract_successor_id("successor_id: none，"), None);
    assert_eq!(extract_successor_id("successor_id: phase-2-rss。"), Some("phase-2-rss".into()));
    assert_eq!(extract_successor_id("- `successor_id`：沿 #15676 跟进 30684，仅在有效 worker 内复核积压。"), Some("沿 #15676 跟进 30684，仅在有效 worker 内复核积压".into()));
    assert_eq!(extract_successor_id("- **successor_id:** #13424（等待操作员授权）。"), Some("#13424（等待操作员授权".into()));
    assert_eq!(extract_successor_id("successor_id: none（等待操作员授权，当前无可执行工作）"), None);
}

#[test]
fn harness_profiles_dir_prefers_non_empty_override() {
    assert_eq!(harness_profiles_dir(None), "/etc/relay-agents/harness");
    assert_eq!(harness_profiles_dir(Some("")), "/etc/relay-agents/harness");
    assert_eq!(harness_profiles_dir(Some("   ")), "/etc/relay-agents/harness");
    assert_eq!(harness_profiles_dir(Some(" /tmp/empty-agents ")), "/tmp/empty-agents");
}

#[test]
fn successor_declaration_tri_state_and_trace_source_filter() {
    use SuccessorDeclaration::{ExplicitNone, Incomplete, Undeclared};
    assert_eq!(parse_successor_declaration("report complete"), Undeclared);
    assert_eq!(parse_successor_declaration("successor_id: none"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: pending\nsuccessor_id: none"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: none\nsuccessor_id: pending"), Incomplete("pending".into()));
    assert_eq!(parse_successor_declaration("successor_id: #13416"), Incomplete("#13416".into()));
    // Bracketed, starred, dash-prefixed, and CJK none spellings stay terminal.
    assert_eq!(parse_successor_declaration("successor_id: (none)"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: *none*"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: （无）"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: —（无）"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: ( none )"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: * none *"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: — none"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: -- none"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: “无”"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: 无后续"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: 无需跟进"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: nil"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: nothing"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: —"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: ()"), ExplicitNone);
    assert_eq!(parse_successor_declaration("{\"successor_id\":\"none\"}"), ExplicitNone);
    assert_eq!(parse_successor_declaration("{\"successor_id\":\"#13416\"}"), Incomplete("#13416".into()));
    // A long successor with no ASCII separator must stay incomplete, not
    // collapse to terminal none through truncation.
    let long_cjk = format!("successor_id: {}", "后继任务".repeat(150));
    assert_eq!(extract_successor_id(&long_cjk).map(|v| v.chars().count()), Some(512));

    // #23679 shape: final output omits successor_id and tool stdout echoes
    // an old mailbox message; the echo must not become the current successor.
    let old_echo = "+12s >> final report posted\n+346s | successor_id: #13416 (old message #15662)\n+347s <- bash ok 120ms";
    assert_eq!(resolve_incomplete_successor("report complete: 3/3 closed", old_echo), None);
    assert_eq!(resolve_incomplete_successor("report complete", "+346s <- bash ok · successor_id: #13416"), None);
    // Explicit none is terminal even when the trace carries a declaration.
    assert_eq!(resolve_incomplete_successor("report complete\nsuccessor_id: none", "+500s >> successor_id: #13416"), None);
    assert_eq!(resolve_incomplete_successor("successor_id: none", "+100s | successor_id: #13416"), None);
    assert_eq!(resolve_incomplete_successor("successor_id: ()", "+500s >> successor_id: #13416"), None);
    assert_eq!(resolve_incomplete_successor("successor_id: 无后续", "+500s >> successor_id: #13416"), None);
    // Non-assistant trace tags and untagged lines never declare a successor.
    for tag in ["|", "<-", "->", "±", "::", "!!"] {
        let trace = format!("+100s {} successor_id: #13416", tag);
        assert_eq!(resolve_incomplete_successor("report complete", &trace), None, "tag {tag}");
    }
    assert_eq!(resolve_incomplete_successor("report complete", "+100s successor_id: #13416"), None);
    assert_eq!(resolve_incomplete_successor("report complete", "+100s runner started"), None);
    // A real assistant >> incomplete successor still routes when output omits the field.
    assert_eq!(resolve_incomplete_successor("report complete", "+500s >> successor_id: #13416"), Some("#13416".into()));
    assert_eq!(resolve_incomplete_successor("report complete", "+100s | successor_id: none\n+200s >> successor_id: #13416"), Some("#13416".into()));
    // Tool stdout echoes cannot override an assistant declaration in either order.
    assert_eq!(resolve_incomplete_successor("report complete", "+100s >> successor_id: #13416\n+200s | successor_id: none"), Some("#13416".into()));
    assert_eq!(resolve_incomplete_successor("report complete", "+100s >> successor_id: none\n+200s | successor_id: #13416"), None);
    // An incomplete successor in the final output always routes.
    assert_eq!(resolve_incomplete_successor("report incomplete\nsuccessor_id: #13416", ""), Some("#13416".into()));
}

#[test]
fn report_36484_trace_rule_and_close_paren_none_are_terminal() {
    use SuccessorDeclaration::{ExplicitNone, Incomplete, Undeclared};
    // Real report #36484 trace lines: the ownership rule contains
    // `successor_id: none)` inside tool output. Neither direct trace
    // extraction nor final resolution may produce a successor or escalate.
    let trace = "+290s <- bash ok · 143: Long-horizon completion & ownership: (1) never declare done (`successor_id: none`) while any requested acceptance i…\n+290s | 143: Long-horizon completion & ownership: (1) never declare done (`successor_id: none`) while any requested acceptance item lacks concrete verification evidence; (2) enforce enviro…";
    assert_eq!(extract_successor_id(trace), None);
    assert_eq!(resolve_incomplete_successor("report #36484 complete: 6/6 acceptance items verified.", trace), None);
    let rule = "143: Long-horizon completion & ownership: (1) never declare done (`successor_id: none`) while any requested acceptance item lacks concrete verification evidence; (2) enforce enviro…";
    assert_eq!(extract_successor_id(rule), None);
    // An assistant >> echo of the rule is prose, not an explicit field.
    assert_eq!(resolve_incomplete_successor("report complete", &format!("+500s >> {rule}")), None);
    // ASCII/fullwidth close parentheses and quotes terminate explicit none.
    assert_eq!(parse_successor_declaration("successor_id: none) while any requested acceptance item lacks concrete verification evidence;"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: none）等待操作员授权"), ExplicitNone);
    assert_eq!(parse_successor_declaration("successor_id: \"none\""), ExplicitNone);
    assert_eq!(resolve_incomplete_successor("report complete\nsuccessor_id: none) while any requested acceptance item lacks concrete verification evidence;", "+500s >> successor_id: #13416"), None);
    assert_eq!(resolve_incomplete_successor("report complete\nsuccessor_id: none）等待操作员授权", "+500s >> successor_id: #13416"), None);
    assert_eq!(resolve_incomplete_successor("report complete\nsuccessor_id: \"none\"", "+500s >> successor_id: #13416"), None);
    // Assistant trace declarations with close parentheses/quotes are terminal.
    assert_eq!(resolve_incomplete_successor("report complete", "+500s >> successor_id: none)"), None);
    assert_eq!(resolve_incomplete_successor("report complete", "+500s >> successor_id: none）"), None);
    assert_eq!(resolve_incomplete_successor("report complete", "+500s >> successor_id: \"none\""), None);
    // A real assistant non-none successor still routes and escalates.
    assert_eq!(resolve_incomplete_successor("report complete", "+500s >> successor_id: #13416)"), Some("#13416".into()));
    assert_eq!(parse_successor_declaration("successor_id: #13416)"), Incomplete("#13416".into()));
    // Mid-line mentions, fenced code, and blockquotes are not declarations.
    assert_eq!(parse_successor_declaration("the rule says successor_id: #13416 in prose"), Undeclared);
    assert_eq!(parse_successor_declaration("report\n```text\nsuccessor_id: #13416\n```"), Undeclared);
    assert_eq!(parse_successor_declaration("report\n> successor_id: #13416"), Undeclared);
    assert_eq!(resolve_incomplete_successor("report complete", "+500s >> > successor_id: #13416"), None);
    assert_eq!(resolve_incomplete_successor("report complete", "+100s >> ```text\n+101s >> successor_id: #13416\n+102s >> ```"), None);
    // Tool tags are ignored even when passed directly to extract_successor_id.
    for tag in ["|", "<-", "->"] {
        assert_eq!(extract_successor_id(&format!("+100s {} successor_id: #13416", tag)), None, "tag {tag}");
    }
}

#[test]
fn pi_json_trace_producer_keeps_tool_echo_out_of_successor_resolution() {
    let tool_echo = r#"{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","result":{"content":[{"type":"text","text":"successor_id: #13416 (old message #15662)"}]},"isError":false,"durationMs":120}"#;
    let mut st = runner::StreamState::new();
    runner::Flavor::PiJson.parse_line(tool_echo, &mut st);
    runner::Flavor::PiJson.parse_line(
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"report complete: 3/3 closed"}}"#,
        &mut st);
    let tail = runner::trace_tail(&st, 300);
    assert!(tail.contains("| successor_id: #13416"), "{tail}");
    assert_eq!(resolve_incomplete_successor(&st.text, &tail), None);

    let mut st = runner::StreamState::new();
    runner::Flavor::PiJson.parse_line(tool_echo, &mut st);
    runner::Flavor::PiJson.parse_line(
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"successor_id: none\n"}}"#,
        &mut st);
    let tail = runner::trace_tail(&st, 300);
    assert!(tail.contains(">> successor_id: none"), "{tail}");
    assert_eq!(resolve_incomplete_successor(&st.text, &tail), None);

    let mut st = runner::StreamState::new();
    runner::Flavor::PiJson.parse_line(tool_echo, &mut st);
    runner::Flavor::PiJson.parse_line(
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"successor_id: #13416\n"}}"#,
        &mut st);
    let tail = runner::trace_tail(&st, 300);
    assert!(tail.contains(">> successor_id: #13416"), "{tail}");
    assert_eq!(resolve_incomplete_successor("report complete", &tail), Some("#13416".into()));
}

#[test]
fn unwrap_nested_report_json_extracts_narrative_and_trailing_turns() {
    let nested = "{\"v\":1,\"status\":\"ok\",\"narrative\":\"**接 #16435**\\n\\n| 项 | 实测 |\\n| --- | --- |\\n| 测试 | OK |\\n\\nsuccessor_id: none（等待操作员授权）\"}\n\n---\n后台探针 82797 已排空。";
    let out = unwrap_nested_report_json(nested);
    assert!(out.starts_with("**接 #16435**\n\n| 项 | 实测 |"), "got: {}", out);
    assert!(out.contains("后台探针 82797 已排空。"), "must keep trailing turn: {}", out);
    assert!(!out.contains("\"narrative\""), "must not leak outer JSON: {}", out);
    assert_eq!(extract_successor_id(&out), None);
    // Plain non-report JSON must remain untouched.
    let plain_json = "{\"foo\":1,\"bar\":\"baz\"}";
    assert_eq!(unwrap_nested_report_json(plain_json), plain_json);
}

#[test]
fn preflight_team_roster_and_nmem_query_work() {
    let dir = env::temp_dir().join(format!("relay-roster-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let self_h = dir.join("gw.harness");
    fs::write(&self_h, "name = gw\ncaps = gateway,cube\n").unwrap();
    fs::write(dir.join("fd.harness"), "name = fd\ncaps = fringedb,storage # comment\n").unwrap();
    fs::write(dir.join("se.harness"), "name = se\ncaps = stream_engine,velox_stream\n").unwrap();
    let mut cfg = Config::default();
    cfg.name = "gw".into();
    cfg.harness_file = self_h.to_string_lossy().to_string();
    let roster = preflight_team_roster(&cfg);
    assert!(roster.contains("@fd: fringedb,storage"), "{}", roster);
    assert!(roster.contains("@se: stream_engine,velox_stream"), "{}", roster);
    assert!(!roster.contains("@gw:"), "must exclude self: {}", roster);
    let q = preflight_nmem_query("@flowkit please check fringedb ssd-cache bfi in #byte-devops https://example.com");
    assert!(q.contains("fringedb") && q.contains("ssd-cache") && q.contains("bfi"), "{}", q);
    assert!(!q.contains("@flowkit") && !q.contains("#byte-devops") && !q.contains("https"), "{}", q);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn binary_update_ready_detects_replacement_after_settle() {
    let dir = env::temp_dir().join(format!("relay-upd-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("relay-loop");
    fs::write(&bin, b"v1").unwrap();
    let fp1 = binary_fingerprint(&bin).unwrap();
    assert!(!binary_update_ready(&bin, fp1, Duration::ZERO), "unchanged binary must not trigger");
    // Atomic replace changes inode/content.
    let tmp = dir.join("relay-loop.new");
    fs::write(&tmp, b"v2-longer").unwrap();
    fs::rename(&tmp, &bin).unwrap();
    assert!(binary_update_ready(&bin, fp1, Duration::ZERO), "replaced binary must trigger");
    assert!(!binary_update_ready(&bin, fp1, Duration::from_secs(60)), "must wait for settle window");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn auto_drain_boundary_never_resumes_claims_on_the_outdated_image() {
    let bound = Duration::from_secs(MAX_AUTO_DRAIN_SECS);
    let at = |secs: u64| Some(Duration::from_secs(secs));
    // A binary update pauses claiming from the first detection tick.
    assert_eq!(
        drain_action(true, false, at(0), bound, false),
        DrainAction::HoldPaused
    );
    assert_eq!(
        drain_action(true, false, at(MAX_AUTO_DRAIN_SECS - 1), bound, false),
        DrainAction::HoldPaused
    );
    // At and past the 180s deadline the outdated image must never claim
    // again: the deadline only escalates a log line. RED before the fix,
    // where crossing it cleared `drain_claim_paused` and the old runner
    // claimed the covered task (baseline-handoff-180.json).
    assert_eq!(
        drain_action(true, false, at(MAX_AUTO_DRAIN_SECS), bound, false),
        DrainAction::PausedOverdue
    );
    for secs in [
        MAX_AUTO_DRAIN_SECS,
        MAX_AUTO_DRAIN_SECS + 600,
        MAX_AUTO_DRAIN_SECS + 3600,
    ] {
        assert_ne!(
            drain_action(true, false, at(secs), bound, false),
            DrainAction::Claim,
            "outdated image resumed claiming {secs}s into a binary-update drain"
        );
    }
    // The escalation is logged once; the gate stays paused afterwards.
    assert_eq!(
        drain_action(true, false, at(MAX_AUTO_DRAIN_SECS + 601), bound, true),
        DrainAction::HoldPaused
    );
    // An operator SIGUSR1 drain never claims either, without the auto-update
    // escalation line, and an unknown drain age keeps the pause.
    assert_eq!(
        drain_action(true, true, at(MAX_AUTO_DRAIN_SECS + 60), bound, false),
        DrainAction::HoldPaused
    );
    assert_eq!(
        drain_action(true, false, None, bound, false),
        DrainAction::HoldPaused
    );
    // No update detected and no operator drain: claims stay open.
    assert_eq!(
        drain_action(false, false, None, bound, false),
        DrainAction::Claim
    );
}

#[test]
fn rolling_successor_keeps_the_outdated_parent_drain_marker() {
    // The outdated parent's marker must stay visible while its rolling
    // successor serves new work; the successor only clears it when it is
    // not a rolling successor and the loop is claiming.
    assert!(drain_marker_removable(DrainAction::Claim, false));
    assert!(!drain_marker_removable(DrainAction::Claim, true));
    assert!(!drain_marker_removable(DrainAction::HoldPaused, false));
    assert!(!drain_marker_removable(DrainAction::PausedOverdue, false));
}

#[test]
fn rolling_successor_is_bounded_and_skips_operator_drain() {
    let retry = Duration::from_secs(ROLLING_SPAWN_RETRY_SECS);
    // Operator SIGUSR1 drain and non-overdue drains never spawn a successor.
    assert_eq!(rolling_successor_action(true, true, 0, None), RollingAction::None);
    assert_eq!(rolling_successor_action(false, false, 0, None), RollingAction::None);
    // Auto-update drain after the 180s boundary spawns once, then waits for
    // the retry cooldown and stops at the bounded attempt cap.
    assert_eq!(rolling_successor_action(false, true, 0, None), RollingAction::Spawn);
    assert_eq!(
        rolling_successor_action(false, true, 1, Some(Duration::from_secs(1))),
        RollingAction::None
    );
    assert_eq!(rolling_successor_action(false, true, 1, Some(retry)), RollingAction::Spawn);
    assert_eq!(
        rolling_successor_action(false, true, MAX_ROLLING_SPAWN_ATTEMPTS, None),
        RollingAction::None
    );
    assert_eq!(
        rolling_successor_action(false, true, MAX_ROLLING_SPAWN_ATTEMPTS + 1, Some(retry)),
        RollingAction::None
    );
}

#[test]
fn mention_routing_triggers_only_mentioned_agents() {
    assert_eq!(extract_mentions("hey @pi-go and @pi-od!"), vec!["pi-go", "pi-od"]);
    assert!(should_trigger_for_mentions("pi-go", "@pi-go fix css", 0));
    assert!(!should_trigger_for_mentions("agy-dev", "@pi-go fix css", 0));
    assert!(should_trigger_for_mentions("agy-dev", "@all status check", 0));
    assert!(should_trigger_for_mentions("agy-dev", "no mentions means broadcast", 0));
    // #11100 regression: delegated task (depth >= 1) addressed to @fd whose body
    // references collaborator agents (@flowkit, @opencode, @e2e) must trigger @fd.
    assert!(should_trigger_for_mentions("fd", "同 @flowkit 回放，接收 @opencode 与 @e2e 回执", 1));
}

fn dispatch_cfg() -> Config {
    let mut cfg = Config::default();
    cfg.name = "pi-od".into();
    cfg.max_dispatch_depth = 3;
    cfg.max_dispatch_per_turn = 2;
    cfg
}

#[test]
fn parses_dispatch_blocks_and_ignores_plain_text() {
    let out = "Done.\n\n```relay-dispatch\nto: @pi-go\nkind: task\nbody: run the migration test\n```\n\nmore text";
    let d = parse_dispatches(out);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].to, "@pi-go");
    assert_eq!(d[0].kind, "task");
    assert_eq!(d[0].body, "run the migration test");
    assert!(parse_dispatches("no blocks here").is_empty());
}

#[test]
fn dispatch_body_keeps_following_lines() {
    let out = "```relay-dispatch\nto: @agy-dev\nkind: task\nbody: first line\nsecond line\n```";
    let d = parse_dispatches(out);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].to, "@agy-dev");
    assert_eq!(d[0].kind, "task");
    assert_eq!(d[0].body, "first line\nsecond line");
    assert!(!d[0].body.contains("to:"));
    assert!(!d[0].body.contains("kind:"));
}

#[test]
fn dispatch_supports_multi_target_backticks_and_deduplicates() {
    let out = "```relay-dispatch\nto: `@se`, @fd, @se\nkind: review\nbody: check ABI contract\n```";
    let d = parse_dispatches(out);
    assert_eq!(d.len(), 2);
    assert_eq!(d[0].to, "@se");
    assert_eq!(d[1].to, "@fd");
    assert_eq!(d[0].kind, "review");
    assert_eq!(d[0].body, "check ABI contract");
    // Header-only block with empty body must NOT emit a ghost dispatch.
    let empty = "```relay-dispatch\nto: @gw\nkind: task\n```";
    assert!(parse_dispatches(empty).is_empty());
}

#[test]
fn dispatch_guardrails_block_self_cycle_depth_and_caps() {
    let cfg = dispatch_cfg();
    let chain = vec!["lead".to_string(), "pi-od".to_string()];
    let d = |to: &str| Dispatch { to: to.into(), kind: "task".into(), body: "x".into() };
    assert!(check_dispatch(&d("@pi-go"), "pi-od", 0, &chain, 0, &cfg).is_ok());
    // self
    assert!(check_dispatch(&d("@pi-od"), "pi-od", 0, &chain, 0, &cfg).unwrap_err().contains("self"));
    // malformed target
    assert!(check_dispatch(&d("pi-go"), "pi-od", 0, &chain, 0, &cfg).is_err());
    // iterative round-trip handoff is allowed up to 3 prior visits
    assert!(check_dispatch(&d("@lead"), "pi-od", 0, &chain, 0, &cfg).is_ok());
    // unbounded ping-pong (>= 4 prior visits) is blocked
    let loop_chain = vec!["lead".into(), "pi-od".into(), "lead".into(), "lead".into(), "lead".into()];
    assert!(check_dispatch(&d("@lead"), "pi-od", 0, &loop_chain, 0, &cfg).unwrap_err().contains("cycle"));
    // depth budget
    assert!(check_dispatch(&d("@pi-go"), "pi-od", 3, &chain, 0, &cfg).unwrap_err().contains("depth"));
    // per-turn cap
    assert!(check_dispatch(&d("@pi-go"), "pi-od", 0, &chain, 2, &cfg).unwrap_err().contains("cap"));
}

#[test]
fn reviewer_and_self_iterator_roles_cannot_dispatch() {
    let mut cfg = dispatch_cfg();
    let chain = vec!["lead".to_string(), "opencode".to_string()];
    let d = Dispatch { to: "@pi-go".into(), kind: "task".into(), body: "x".into() };
    cfg.role = "reviewer".into();
    // On automated L1 review turns, reviewer still cannot dispatch (no buck-passing).
    assert!(check_dispatch_for_kind(&d, "opencode", 0, &chain, 0, &cfg, "review").unwrap_err().contains("cannot dispatch"));
    assert!(check_dispatch(&d, "opencode", 0, &chain, 0, &cfg).unwrap_err().contains("cannot dispatch"));
    // On explicit task turns (e.g. context-drift audit & fan-out #113207), reviewer CAN dispatch to owning specialists.
    assert!(check_dispatch_for_kind(&d, "opencode", 0, &chain, 0, &cfg, "task").is_ok());
    assert!(!role_cannot_dispatch_kind(&cfg, "task"));
    assert!(role_cannot_dispatch_kind(&cfg, "review"));
    assert!(prompt::progressive_preamble(&cfg, "review").contains("never emit `relay-dispatch`"));
    assert!(prompt::progressive_preamble(&cfg, "task").contains("fan out `relay-dispatch`"));
    // Self-iterator never dispatches regardless of kind.
    cfg.role = "self_iterator".into();
    assert!(check_dispatch_for_kind(&d, "opendesign", 0, &chain, 0, &cfg, "task").unwrap_err().contains("cannot dispatch"));
    assert!(check_dispatch_for_kind(&d, "opendesign", 0, &chain, 0, &cfg, "review").unwrap_err().contains("cannot dispatch"));
    cfg.role = "self-iterator".into();
    assert!(role_cannot_dispatch(&cfg));
    cfg.role = "executor".into();
    assert!(!role_cannot_dispatch(&cfg));
    assert!(check_dispatch(&d, "pi-od", 0, &chain, 0, &cfg).is_ok());
}

#[test]
fn role_config_is_parsed_and_default_is_executor() {
    let mut cfg = Config::default();
    assert_eq!(cfg.role, "executor");
    apply_kv(&mut cfg, "role", "Reviewer");
    assert_eq!(cfg.role, "reviewer");
    apply_kv(&mut cfg, "role", "self_iterator");
    assert_eq!(cfg.role, "self_iterator");
    apply_kv(&mut cfg, "role", "bogus");
    assert_eq!(cfg.role, "self_iterator");
}

#[test]
fn delegate_caller_wakes_upstream_agent_within_depth_budget() {
    let mut t = Task {
        id: 10621, from: "e2e".into(), kind: "task".into(), body: "merge".into(),
        reply_to: 10594, depth: 1,
        chain: vec!["e2e".into()], cancel: Arc::new(CancelHandle::new()),
    };
    assert_eq!(delegate_caller(&t, "se", 5, &[]), Some("e2e".into()));
    // Skip if already explicitly dispatched to caller.
    assert_eq!(delegate_caller(&t, "se", 5, &["@e2e".into()]), None);
    // Skip at root depth 0 or when caller is human/system.
    t.depth = 0;
    assert_eq!(delegate_caller(&t, "se", 5, &[]), None);
    t.depth = 1;
    t.chain = vec!["lead".into()];
    assert_eq!(delegate_caller(&t, "se", 5, &[]), None);
    // Depth-5 leaf subtask still unwinds callback to its caller (bounded by chain length < 16).
    t.depth = 5;
    t.chain = vec!["e2e".into()];
    assert_eq!(delegate_caller(&t, "se", 5, &[]), Some("e2e".into()));
    assert_eq!(callback_depth(5), 4);
    assert_eq!(callback_depth(1), 1);
    // SOTA arbitrator resets downstream delegation depth to 1 so deep reviews can dispatch remediation.
    let mut sota_cfg = Config::default();
    sota_cfg.agent_tier = "sota".into();
    assert_eq!(dispatch_next_depth(&sota_cfg, 5), 1);
    assert_eq!(dispatch_next_depth(&Config::default(), 3), 4);
    // Review escalations and callback msgs must NEVER bounce callbacks back (#19159).
    t.depth = 1;
    t.chain = vec!["opencode".into()];
    t.kind = "review".into();
    assert_eq!(delegate_caller(&t, "gpt", 5, &[]), None);
    t.kind = "msg".into();
    assert_eq!(delegate_caller(&t, "opencode", 5, &[]), None);
    // Chain length cap (16) still guarantees termination.
    t.kind = "task".into();
    t.chain = (0..16).map(|i| format!("a{}", i)).collect();
    assert_eq!(delegate_caller(&t, "se", 5, &[]), None);
    assert_eq!(Config::default().max_dispatch_depth, 5);
}

#[test]
fn thread_active_work_and_structured_human_blocker_gate() {
    let valid = parse_human_blockers(
        "```relay-blocker\nkind: human-authorization\ntarget: successor\nowner: operator\nreason: release stop\n```\n"
    );
    assert_eq!(valid.len(), 1);
    assert!(valid_human_blocker(&valid[0]));
    assert!(!valid_human_blocker(&HumanBlocker { kind: "schedule".into(), target: "successor".into(), owner: "op".into(), reason: "r".into() }));
    assert!(!valid_human_blocker(&HumanBlocker { kind: "human-authorization".into(), target: String::new(), owner: "op".into(), reason: "r".into() }));
    assert!(!valid_human_blocker(&HumanBlocker { kind: "human-authorization".into(), target: "successor".into(), owner: String::new(), reason: "r".into() }));
    assert!(!valid_human_blocker(&HumanBlocker { kind: "human-authorization".into(), target: "successor".into(), owner: "op".into(), reason: String::new() }));
    assert!(parse_human_blockers("```relay-approve\nitem: approval\n```\n").is_empty());
    let active_json = r#"{"messages":[{"id":19111,"kind":"review","state":"running","body":"review only"},{"id":19112,"kind":"review","state":"done","body":"r2"},{"id":19113,"kind":"review","state":"done","body":"r3"},{"id":18920,"kind":"task","state":"queued","body":"implement multi-block-merge on remote daily CI"},{"id":17103,"kind":"task","state":"done","body":"done task"},{"id":19000,"kind":"msg","state":"queued","body":"msg"}]}"#;
    let (active, rev_count) = parse_thread_active_work_and_reviews(active_json, 17103);
    assert_eq!(rev_count, 3, "must count thread reviews for hard auto-review budget");
    assert!(rev_count >= MAX_THREAD_AUTO_REVIEWS);
    // invReviewOnlyNotCoverage: only `task` counts, never `review` or `msg`.
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, 18920);
    let covered_item = ContractItem { id: "multi-block-merge".into(), done: false, head: String::new(), owner: "env: remote daily CI".into(), evidence: "tracked by #18920".into(), human_approved: false, approval_card: false };
    assert_eq!(all_open_contract_items_covered(&[covered_item.clone()], &active), vec![18920]);
    // invInvalidReferenceEscalates: reference to done/missing #17103 must NOT count as covered.
    let bad_ref = ContractItem { id: "multi-block-merge".into(), done: false, head: String::new(), owner: "env: remote daily CI".into(), evidence: "tracked by #17103".into(), human_approved: false, approval_card: false };
    assert!(all_open_contract_items_covered(&[bad_ref], &active).is_empty());
    // invPartialCoverageEscalates: 1 covered + 1 uncovered must NOT suppress escalation.
    let uncovered = ContractItem { id: "paired-perf".into(), done: false, head: String::new(), owner: "env: prod".into(), evidence: "pending".into(), human_approved: false, approval_card: false };
    assert!(all_open_contract_items_covered(&[covered_item.clone(), uncovered], &active).is_empty());
    // invEnvMismatchEscalates: local task must NOT cover prod item.
    let local_only = vec![ActiveThreadTask { id: 18920, state: "running".into(), body: "local offline test for multi-block-merge".into(), owners: Vec::new()}];
    let prod_item = ContractItem { id: "multi-block-merge".into(), done: false, head: String::new(), owner: "env: prod".into(), evidence: "tracked by #18920".into(), human_approved: false, approval_card: false };
    assert!(all_open_contract_items_covered(&[prod_item], &local_only).is_empty());
    // relay-feedback parser
    let fbs = parse_feedbacks("text\n```relay-feedback\ncategory: scheduler\nseverity: high\ntitle: Escalation dedup boundary\nbody: Repro in #24413\n```\n");
    assert_eq!(fbs.len(), 1);
    assert_eq!(fbs[0].category, "scheduler");
    assert_eq!(fbs[0].severity, "high");
    assert_eq!(fbs[0].title, "Escalation dedup boundary");
    assert_eq!(fbs[0].body, "Repro in #24413");
    let rev_refs = extract_forwarded_report_ids("L1 fast review & dispatch requested by @flowkit (tier=standard, task #18566, report #21907, reason: 1 open).");
    assert_eq!(rev_refs, vec![21907, 18566]);
}

fn coverage_test_items(override_item: Option<(&str, &str)>) -> Vec<ContractItem> {
    let items = [
        ("worker-merge", "local", "worker-merge", "#1001"),
        ("off-arm", "local", "off-arm", "#1002"),
        ("paired-ablation", "local", "paired-ablation", "#1003"),
        ("threshold-gate", "local", "threshold-gate", "#1004"),
        ("dcdn-archive", "local", "dcdn-archive", "#1005"),
    ];
    items
        .iter()
        .map(|(id, env, scope, reference)| {
            let reference = match override_item {
                Some((target, ref_override)) if *id == target => ref_override,
                _ => *reference,
            };
            ContractItem {
                id: (*id).into(),
                done: false,
                head: String::new(),
                owner: String::new(),
                evidence: format!(
                    "(contract_id=contract-sanitized-open environment={} scope={} reference={}) — sanitized open item",
                    env, scope, reference
                ), human_approved: false, approval_card: false
            }
        })
        .collect()
}

fn coverage_test_task(
    id: i64,
    state: &str,
    contract: &str,
    env: &str,
    scope: &str,
    ref_valid: bool,
    covers: &str,
) -> ActiveThreadTask {
    ActiveThreadTask {
        id,
        state: state.into(),
        body: format!(
            "contract_id={} environment={} scope={} reference_valid={} reference=#{} covers={}",
            contract, env, scope, ref_valid, id, covers
        ),
        owners: Vec::new(),
    }
}

fn coverage_test_owners() -> Vec<ActiveThreadTask> {
    vec![
        coverage_test_task(1001, "running", "contract-sanitized-open", "local", "worker-merge", true, "worker-merge"),
        coverage_test_task(1002, "queued", "contract-sanitized-open", "local", "off-arm", true, "off-arm"),
        coverage_test_task(1003, "running", "contract-sanitized-open", "local", "paired-ablation", true, "paired-ablation"),
        coverage_test_task(1004, "queued", "contract-sanitized-open", "local", "threshold-gate", true, "threshold-gate"),
        coverage_test_task(1005, "running", "contract-sanitized-open", "local", "dcdn-archive", true, "dcdn-archive"),
    ]
}

#[test]
fn coverage_all_covered_partial_and_empty_escalate() {
    let owners = coverage_test_owners();
    assert_eq!(
        all_open_contract_items_covered(&coverage_test_items(None), &owners),
        vec![1001, 1002, 1003, 1004, 1005]
    );
    assert!(all_open_contract_items_covered(&coverage_test_items(None), &owners[..2]).is_empty());
    assert!(all_open_contract_items_covered(&coverage_test_items(None), &[]).is_empty());
}

// Replays of reports that reached L1 review while a loop without the typed
// coverage gate was running. The case data lives in
// `fixtures/coverage_replay.rs`, so adding the next real report is a data
// edit and the gate is measured against mailbox history, not a synthetic
// report invented next to the implementation.
include!("../fixtures/coverage_replay.rs");
include!("../fixtures/timeout_report_replay.rs");

/// Authenticated paginated readback for the sanitized #26710 timeout
/// thread. `drop_id` removes a carrier (removed-successor control) and
/// `wrong_scope_id` mutates that carrier's scope/covers metadata.
fn timeout_report_readback(drop_id: Option<i64>, wrong_scope_id: Option<i64>) -> ThreadReadback {
    let mut readback = ThreadReadback::new(17737, LookupState::Available);
    readback.pages_fetched = 2;
    readback.active_tasks = TIMEOUT_TASKS
        .iter()
        .filter(|(id, _, _)| Some(*id) != drop_id)
        .map(|(id, state, body)| ActiveThreadTask {
            id: *id,
            state: (*state).into(),
            body: if Some(*id) == wrong_scope_id {
                body.replace("candidate-readonly-probe", "unrelated-scope")
            } else {
                (*body).into()
            },
            owners: Vec::new(),
        })
        .collect();
    readback.queued_lead_msgs = TIMEOUT_QUEUED_LEAD
        .iter()
        .map(|(id, reply_to, body)| QueuedLeadMsg {
            id: *id,
            reply_to: *reply_to,
            body: (*body).into(),
        })
        .collect();
    readback
}

/// #26710 red/green: a complete report followed by a runner timeout keeps
/// its timeout status and open acceptance, and does not open a duplicate
/// review when the authenticated readback shows every actionable item is
/// carried by same-contract/environment/scope in-flight tasks. The queued
/// #18532 resource-owner approval is listed separately, never as execution
/// coverage.
#[test]
fn timeout_complete_report_covered_does_not_escalate() {
    let (cfg, t) = escalation_fixture();
    let res = RunResult {
        output: REPORT_26710_TIMEOUT.into(),
        succeeded: false,
        timed_out: true,
        cancelled: false,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    let items = parse_contract_items(&res.output);
    let open: Vec<&str> = items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect();
    assert_eq!(
        open,
        vec![
            "final-self-contained-bundle",
            "source-host-allocation-receipt",
            "candidate-readonly-probe",
            "paired-performance-and-ablation",
            "dcdn-corpus",
        ]
    );
    assert!(items.iter().filter(|i| !i.done).all(|i| !i.human_approved));
    let successor = resolve_incomplete_successor(&res.output, "").expect("fixture successor");
    assert_eq!(
        parse_successor_entries(&successor),
        Some((vec![24911, 25251, 20576, 17918, 18532], true))
    );
    let readback = timeout_report_readback(None, None);
    assert!(relay_contract_block_complete(&res.output));
    assert!(timeout_complete_report(&res));
    assert!(coverage_eligible_report(&res));
    assert_eq!(readback.pending_approval_msg_ids(), vec![18532, 25416]);
    let pending_owner = pending_resource_owner_ids(&items, &readback);
    assert_eq!(pending_owner, vec![18532], "#18532 is the resource-owner gate");
    assert_eq!(
        resource_owner_pending_note(&pending_owner).as_deref(),
        Some("resource-owner pending (not execution coverage): #18532")
    );
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback, Some(&successor), None),
        CoverageVerdict::Covered(vec![24911, 25251, 20576, 17918]),
        "covered carriers must exclude the #18532 resource-owner approval"
    );
    // A complete report after timeout whose actionable items are carried by
    // in-flight tasks must not open a duplicate review or re-dispatch them.
    assert!(
        escalation_target_tiered(&cfg, &t, &[], &res, false, open.len(), false).is_none(),
        "timeout with a complete covered report must not escalate"
    );
    // The timeout outcome and every open acceptance item stay intact.
    let report = report_json("velox", &res, &[]);
    assert!(report.contains("\"status\":\"timeout\""), "{}", report);
    assert!(report.contains("\"chip\":\"timed out — partial output\""), "{}", report);
    assert_eq!(parse_contract_items(&res.output).iter().filter(|i| !i.done).count(), 5);
}

/// Negative controls for the #26710 timeout replay: removing a valid
/// successor carrier, changing a carrier's scope, truncating the report,
/// an unavailable readback, or a timeout carrying execution error detail
/// must all retain targeted recovery instead of suppressing escalation.
#[test]
fn timeout_complete_report_controls_retain_targeted_recovery() {
    let (cfg, t) = escalation_fixture();
    let base_res = RunResult {
        output: REPORT_26710_TIMEOUT.into(),
        succeeded: false,
        timed_out: true,
        cancelled: false,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    let items = parse_contract_items(&base_res.output);
    let open = items.iter().filter(|i| !i.done).count();
    let successor = resolve_incomplete_successor(&base_res.output, "").expect("fixture successor");

    // Removed successor carrier: #25251 disappears from the readback, so
    // both its item and the successor reference are unresolved.
    let removed = timeout_report_readback(Some(25251), None);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &removed, Some(&successor), None),
        CoverageVerdict::Uncovered
    );
    assert!(escalation_target_tiered(&cfg, &t, &[], &base_res, true, open, false).is_some());

    // Even when every item is carried, an unresolved successor id fails closed.
    let full = timeout_report_readback(None, None);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &full, Some("#24911, #99999"), None),
        CoverageVerdict::Uncovered
    );

    // Wrong scope: #25251 remains active but no longer names the item scope.
    let wrong = timeout_report_readback(None, Some(25251));
    assert_eq!(
        evaluate_acceptance_coverage(&items, &wrong, Some(&successor), None),
        CoverageVerdict::Uncovered
    );
    assert_eq!(
        unowned_open_contract_items_in_readback(&items, &wrong)
            .iter()
            .map(|i| i.id.as_str())
            .collect::<Vec<_>>(),
        vec!["candidate-readonly-probe"]
    );

    // Truncated report: an unclosed relay-contract fence is never eligible
    // for timeout coverage, and its successor declaration is gone.
    let truncated_body = format!(
        "{}```relay-contract\n- [ ] final-self-contained-bundle (contract_id=contract-tlb-pair environment=d2 scope=final-self-contained-bundle) — truncated",
        REPORT_26710_TIMEOUT
            .split("```relay-contract")
            .next()
            .expect("fixture has contract block")
    );
    let truncated = RunResult { output: truncated_body, ..base_res.clone() };
    assert!(!relay_contract_block_complete(&truncated.output));
    assert!(!timeout_complete_report(&truncated));
    assert!(!coverage_eligible_report(&truncated));
    assert!(resolve_incomplete_successor(&truncated.output, "").is_none());
    assert!(escalation_target_tiered(&cfg, &t, &[], &truncated, true, 1, false).is_some());

    // Unavailable lookup defers a review instead of proving coverage.
    let unavailable = ThreadReadback::new(17737, LookupState::Unavailable);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &unavailable, Some(&successor), None),
        CoverageVerdict::LookupUnavailable
    );
    assert!(!auto_review_permitted(true, false));
    assert!(escalation_target_tiered(&cfg, &t, &[], &base_res, true, open, false).is_some());

    // A timeout carrying execution error detail is not a clean complete report.
    let errored = RunResult { error_detail: "turn timed out".into(), ..base_res.clone() };
    assert!(!timeout_complete_report(&errored));
    assert!(escalation_target_tiered(&cfg, &t, &[], &errored, true, open, false).is_some());
}

#[test]
fn coverage_replay_fixtures_cover_every_open_item() {
    for case in COVERAGE_REPLAYS {
        assert!(
            case.body.len() >= case.min_body_len,
            "report #{}: fixture body looks truncated ({} < {} bytes)",
            case.report, case.body.len(), case.min_body_len
        );
        let items = parse_contract_items(case.body);
        let open: Vec<&str> = items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect();
        assert!(
            !open.is_empty(),
            "report #{}: a replay must carry at least one open contract item",
            case.report
        );
        for (id, state, _) in case.tasks {
            assert!(
                matches!(*state, "queued" | "running"),
                "report #{}: task #{} is '{}', which never carries coverage",
                case.report, id, state
            );
        }
        for (id, state, _) in case.cross_tasks {
            assert!(
                matches!(*state, "queued" | "running"),
                "report #{}: cross-thread task #{} is '{}', which never carries coverage",
                case.report, id, state
            );
        }
        let active: Vec<ActiveThreadTask> = case
            .tasks
            .iter()
            .map(|(id, state, body)| ActiveThreadTask {
                id: *id,
                state: (*state).into(),
                body: (*body).into(),
                owners: Vec::new(),
            })
            .collect();
        let cross_active: Vec<ActiveThreadTask> = case
            .cross_tasks
            .iter()
            .map(|(id, state, body)| ActiveThreadTask {
                id: *id,
                state: (*state).into(),
                body: (*body).into(),
                owners: Vec::new(),
            })
            .collect();
        let mut readback = ThreadReadback::new(case.report, LookupState::Available);
        readback.active_tasks = active;
        readback.queued_lead_msgs = case
            .queued_lead
            .iter()
            .map(|(id, reply_to, body)| QueuedLeadMsg {
                id: *id,
                reply_to: *reply_to,
                body: (*body).into(),
            })
            .collect();
        readback.queued_receipts = case
            .queued_receipts
            .iter()
            .map(|(id, reply_to, task_id, body)| QueuedReceiptMsg {
                id: *id,
                reply_to: *reply_to,
                task_id: *task_id,
                body: (*body).into(),
            })
            .collect();
        readback.done_task_ids = case.done_tasks.to_vec();
        readback.reports = case
            .reports
            .iter()
            .map(|(id, reply_to, has_wait)| ThreadReportRef {
                id: *id,
                reply_to: *reply_to,
                has_wait: *has_wait,
                approval_cards: Vec::new(),
                items: Vec::new(),
            })
            .collect();
        readback.pages_fetched = 1;
        let cross = if cross_active.is_empty() {
            None
        } else {
            Some(CrossThreadReadback {
                lookup_state: LookupState::Available,
                active_tasks: cross_active,
                detail: None,
            })
        };
        let verdict = match cross.as_ref() {
            Some(cross) => evaluate_acceptance_coverage_cross_thread(
                &items, &readback, cross, case.successor, None,
            ),
            None => evaluate_acceptance_coverage(&items, &readback, case.successor, None),
        };
        assert_eq!(
            verdict,
            CoverageVerdict::Covered(case.covered_by.to_vec()),
            "report #{}: open items [{}] must be covered by {:?}",
            case.report,
            open.join(", "),
            case.covered_by
        );
        // Negative control 1: without the carriers the same report escalates.
        let mut bare = ThreadReadback::new(case.report, LookupState::Available);
        bare.pages_fetched = 1;
        let bare_cross = if case.cross_tasks.is_empty() {
            None
        } else {
            Some(CrossThreadReadback {
                lookup_state: LookupState::Available,
                active_tasks: Vec::new(),
                detail: None,
            })
        };
        let bare_verdict = match bare_cross.as_ref() {
            Some(cross) => evaluate_acceptance_coverage_cross_thread(
                &items, &bare, cross, case.successor, None,
            ),
            None => evaluate_acceptance_coverage(&items, &bare, case.successor, None),
        };
        assert_eq!(
            bare_verdict,
            CoverageVerdict::Uncovered,
            "report #{}: must still escalate when no active task carries its open items",
            case.report
        );
        // Negative control 2: an unavailable lookup is never coverage.
        let unavailable = ThreadReadback::new(case.report, LookupState::Unavailable);
        assert_eq!(
            evaluate_acceptance_coverage(&items, &unavailable, case.successor, None),
            CoverageVerdict::LookupUnavailable,
            "report #{}: an unavailable readback must not suppress escalation",
            case.report
        );
    }
}

#[test]
fn report_24372_cross_thread_carriers_block_duplicate_dispatch_only() {
    let items = parse_contract_items(REPORT_24372.body);
    assert_eq!(
        items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect::<Vec<_>>(),
        vec![
            "paired-performance-and-ablations",
            "native-multi-block-publication",
            "dcdn-original-corpus",
        ]
    );
    let mut readback = ThreadReadback::new(19088, LookupState::Available);
    readback.pages_fetched = 1;
    let cross_from = |tasks: &[(i64, &str, &str)]| CrossThreadReadback {
        lookup_state: LookupState::Available,
        active_tasks: tasks
            .iter()
            .map(|(id, state, body)| ActiveThreadTask {
                id: *id,
                state: (*state).into(),
                body: (*body).into(),
                owners: Vec::new(),
            })
            .collect(),
        detail: None,
    };
    let both = cross_from(REPORT_24372.cross_tasks);
    assert_eq!(
        evaluate_acceptance_coverage_cross_thread(
            &items, &readback, &both, REPORT_24372.successor, None,
        ),
        CoverageVerdict::Covered(vec![25251, 24322])
    );
    // Suppression blocks duplicate dispatch but never closes an item.
    assert_eq!(items.iter().filter(|i| !i.done).count(), 3);
    assert!(items.iter().all(|i| !i.human_approved));
    assert_eq!(
        unowned_open_contract_items_in_readback_cross_thread(&items, &readback, &both),
        Vec::<&ContractItem>::new()
    );

    // Removing one carrier exposes only its corresponding continuation gap.
    let only_24322 = cross_from(&[(24322, "queued", TASK_24373_24322)]);
    assert_eq!(
        evaluate_acceptance_coverage_cross_thread(
            &items, &readback, &only_24322, REPORT_24372.successor, None,
        ),
        CoverageVerdict::Uncovered
    );
    let gap_25251 = unowned_open_contract_items_in_readback_cross_thread(
        &items, &readback, &only_24322,
    );
    assert_eq!(
        gap_25251.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        vec!["paired-performance-and-ablations"]
    );
    let only_25251 = cross_from(&[(25251, "queued", TASK_24373_25251)]);
    assert_eq!(
        evaluate_acceptance_coverage_cross_thread(
            &items, &readback, &only_25251, REPORT_24372.successor, None,
        ),
        CoverageVerdict::Uncovered
    );
    let gap_24322 = unowned_open_contract_items_in_readback_cross_thread(
        &items, &readback, &only_25251,
    );
    assert_eq!(
        gap_24322.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        vec!["native-multi-block-publication"]
    );

    // An unavailable state snapshot fails closed even when thread pages succeeded.
    let mut unavailable = both;
    unavailable.lookup_state = LookupState::Unavailable;
    unavailable.active_tasks.clear();
    assert_eq!(
        evaluate_acceptance_coverage_cross_thread(
            &items, &readback, &unavailable, REPORT_24372.successor, None,
        ),
        CoverageVerdict::LookupUnavailable
    );
}

#[test]
fn parse_state_active_tasks_keeps_only_real_in_flight_tasks() {
    let state_json = r#"{"version":"fixture","messages":[
        {"id":25251,"kind":"task","state":"queued","body":"contract_id=contract-24372 environment=tlb-source scope=paired-performance-and-ablations covers=paired-performance-and-ablations reference_valid=true reference=#25251"},
        {"id":25251,"kind":"task","state":"running","body":"duplicate"},
        {"id":24322,"kind":"task","state":"running","body":"contract_id=contract-24372 environment=isolated-worker scope=native-multi-block-publication covers=native-multi-block-publication reference_valid=true reference=#24322"},
        {"id":17105,"kind":"task","state":"done","body":"contract_id=contract-24372 environment=tlb-source scope=paired-performance-and-ablations covers=paired-performance-and-ablations reference_valid=true reference=#17105"},
        {"id":24373,"kind":"review","state":"queued","body":"contract_id=contract-24372 environment=tlb-source scope=paired-performance-and-ablations covers=paired-performance-and-ablations reference_valid=true reference=#24373"},
        {"id":18532,"kind":"msg","state":"queued","to":["@lead"],"body":"审批申请 contract_id=contract-24372 environment=tlb-source scope=paired-performance-and-ablations covers=paired-performance-and-ablations reference_valid=true reference=#18532"},
        {"id":24324,"kind":"task","state":"running","body_cut":true,"body":"contract_id=contract-24372 environment=tlb-source scope=paired-performance-and-ablations covers=paired-performance-and-ablations reference_valid=true reference=#24324"},
        {"id":40000,"kind":"task","state":"running","body":"current message"}
    ]}"#;
    let parsed = parse_state_active_tasks(state_json, 40000).expect("valid state snapshot");
    assert_eq!(
        parsed.iter().map(|t| (t.id, t.state.as_str())).collect::<Vec<_>>(),
        vec![(25251, "queued"), (24322, "running")]
    );
    // Fail closed on malformed or truncated state snapshots.
    assert!(parse_state_active_tasks("{}", 40000).is_none());
    assert!(parse_state_active_tasks("not json", 40000).is_none());
    assert!(parse_state_active_tasks(r#"{"messages":[]"#, 40000).is_none());
    assert!(parse_state_active_tasks(r#"{"messages":[{"kind":"task","state":"queued"}]}"#, 40000).is_none());
    // A valid empty snapshot is an available zero-carrier state.
    assert_eq!(parse_state_active_tasks(r#"{"messages":[]}"#, 40000), Some(Vec::new()));
}


#[test]
fn report_28819_external_deferrals_parse_and_fail_closed() {
    let items = parse_contract_items(REPORT_28819.body);
    assert_eq!(
        items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect::<Vec<_>>(),
        vec!["source-host-allocation-receipt", "paired-performance-and-ablations", "dcdn-corpus"]
    );
    let json_quote = |text: &str| -> String {
        let mut out = String::from("\"");
        for c in text.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                _ => out.push(c),
            }
        }
        out.push('"');
        out
    };
    let wait_text = "Owner has not replied.\n\n```relay-wait\ncheck: probe-owner-reply\ninterval: 15m\ntimeout: 24h\nresume: report owner reply or record no-reply with open items\n```\n";
    let wait_body = json_quote(&format!(
        r#"{{"v":1,"status":"ok","narrative":{}}}"#,
        json_quote(wait_text)
    ));
    let page_json = format!(
        r##"{{"root":17922,"has_more":false,"messages":[{{"id":17922,"from":"velox","to":["#byte-devops"],"kind":"msg","state":"done","body":"root"}},{{"id":18532,"from":"opencode","to":["@lead"],"recipients":["lead"],"kind":"msg","state":"queued","reply_to":16691,"attempts":0,"body":"审批申请：候选 bundle 隔离暂存与独占测量租约。审批状态：待审批。"}},{{"id":28035,"from":"velox","to":["@lead"],"kind":"msg","state":"queued","reply_to":18532,"attempts":0,"body":"更新 #18532 资源申请绑定的最终制品摘要。"}},{{"id":22693,"from":"gw","kind":"task","state":"done","body":"external corpus owner request"}},{{"id":28285,"from":"gw","kind":"report","state":"done","reply_to":22693,"body":{wait_body}}},{{"id":17105,"from":"velox","kind":"task","state":"running","body":"{task17105}"}},{{"id":26782,"from":"gpt","kind":"task","state":"queued","body":"{task26782}"}},{{"id":27748,"from":"e2e","kind":"task","state":"queued","body":"{task27748}"}},{{"id":28819,"from":"velox","kind":"report","state":"done","reply_to":17922,"body":"current report"}},{{"id":28820,"from":"velox","kind":"review","state":"done","body":"review"}}]}}"##,
        wait_body = wait_body,
        task17105 = TASK_17105,
        task26782 = TASK_26782,
        task27748 = TASK_27748,
    );
    let page = parse_thread_page(&page_json, 28819);
    assert_eq!(page.root, Some(17922));
    assert_eq!(page.queued_lead_msgs.iter().map(|m| m.id).collect::<Vec<_>>(), vec![18532, 28035]);
    assert_eq!(page.done_task_ids, vec![22693]);
    assert_eq!(page.reports, vec![ThreadReportRef { id: 28285, reply_to: 22693, has_wait: true, approval_cards: Vec::new(), items: Vec::new() }]);
    assert_eq!(
        page.active_tasks.iter().map(|t| (t.id, t.state.as_str())).collect::<Vec<_>>(),
        vec![(17105, "running"), (26782, "queued"), (27748, "queued")]
    );
    assert_eq!(page.review_count, 1);
    let readback_from = |json: &str| {
        let mut rb = ThreadReadback::new(17922, LookupState::Available);
        rb.pages_fetched = 1;
        assert!(merge_thread_page(&mut rb, &parse_thread_page(json, 28819), true));
        rb
    };
    let readback = readback_from(&page_json);
    assert_eq!(readback.pending_approval_msg_ids(), vec![18532, 28035]);
    assert_eq!(readback.watcher_task_ids(), vec![22693]);
    let successor = Some("#17105（配对采样，等 #18532）；#22693（DCDN 原语料");
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback, successor, None),
        CoverageVerdict::Covered(vec![17105])
    );
    // Without the annotated successor the running parent #17105 still
    // covers the paired item through topic synonyms, and every acceptance
    // item stays open with approval never granted.
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback, None, None),
        CoverageVerdict::Covered(vec![17105])
    );
    assert_eq!(items.iter().filter(|i| !i.done).count(), 3);
    assert!(items.iter().all(|i| !i.human_approved));

    // Fail closed when the queued approval request is no longer queued.
    let settled_approval = page_json.replace(
        r#""id":18532,"from":"opencode","to":["@lead"],"recipients":["lead"],"kind":"msg","state":"queued""#,
        r#""id":18532,"from":"opencode","to":["@lead"],"recipients":["lead"],"kind":"msg","state":"done""#,
    );
    assert_ne!(settled_approval, page_json);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback_from(&settled_approval), successor, None),
        CoverageVerdict::Uncovered
    );
    // A lead-authored queued message never requests operator approval.
    let lead_authored = page_json.replace(
        r#""id":18532,"from":"opencode","#,
        r#""id":18532,"from":"lead","#,
    );
    assert_ne!(lead_authored, page_json);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback_from(&lead_authored), successor, None),
        CoverageVerdict::Uncovered
    );
    // Approval keywords are required; prose alone never seeds pending approval.
    let no_keyword = page_json.replace(
        "审批申请：候选 bundle 隔离暂存与独占测量租约。审批状态：待审批。",
        "资源申请：候选 bundle 隔离暂存与独占测量租约。状态：待定。",
    );
    assert_ne!(no_keyword, page_json);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback_from(&no_keyword), successor, None),
        CoverageVerdict::Uncovered
    );
    // A queued @lead message that says approval was granted never counts as
    // pending approval.
    let granted_body = page_json.replace(
        "审批申请：候选 bundle 隔离暂存与独占测量租约。审批状态：待审批。",
        "审批已通过：资源申请批准。",
    );
    assert_ne!(granted_body, page_json);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback_from(&granted_body), successor, None),
        CoverageVerdict::Uncovered
    );
    // A done task whose report registered no relay-wait is not a watcher.
    let no_wait = page_json.replace(
        &wait_body,
        &json_quote(
            r#"{"v":1,"status":"ok","narrative":"Owner has not replied; no async wait registered."}"#,
        ),
    );
    assert_ne!(no_wait, page_json);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback_from(&no_wait), successor, None),
        CoverageVerdict::Uncovered
    );
    // A newer direct report settles the async watcher.
    let newer_settled = page_json.replace(
        r#"{"id":28819"#,
        r#"{"id":28290,"from":"gw","kind":"report","state":"done","reply_to":22693,"body":"settled"},{"id":28819"#,
    );
    assert_ne!(newer_settled, page_json);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback_from(&newer_settled), successor, None),
        CoverageVerdict::Uncovered
    );
    // The running parent alone still carries the paired item when the
    // queued topic-only sibling is absent.
    let no_topic_carrier = page_json.replace(
        &format!(r#"{{"id":26782,"from":"gpt","kind":"task","state":"queued","body":"{}"}},"#, TASK_26782),
        "",
    );
    assert_ne!(no_topic_carrier, page_json);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback_from(&no_topic_carrier), successor, None),
        CoverageVerdict::Covered(vec![17105])
    );
    // With the running parent removed, the queued topic-only carrier
    // #26782 resolves the paired item by itself.
    let no_parent_carrier = page_json.replace(
        &format!(r#"{{"id":17105,"from":"velox","kind":"task","state":"running","body":"{}"}},"#, TASK_17105),
        "",
    );
    assert_ne!(no_parent_carrier, page_json);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback_from(&no_parent_carrier), None, None),
        CoverageVerdict::Covered(vec![26782])
    );
    // Removing both paired-item carriers leaves it unowned and escalates.
    let no_paired_carrier = no_parent_carrier.replace(
        &format!(r#"{{"id":26782,"from":"gpt","kind":"task","state":"queued","body":"{}"}},"#, TASK_26782),
        "",
    );
    assert_ne!(no_paired_carrier, no_parent_carrier);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback_from(&no_paired_carrier), None, None),
        CoverageVerdict::Uncovered
    );
    // An annotated successor without any external approval/watcher id fails
    // closed even when every item is otherwise covered.
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback, Some("#17105（配对采样）"), None),
        CoverageVerdict::Uncovered
    );
    // Trailing prose after an annotation fails closed.
    assert_eq!(
        evaluate_acceptance_coverage(
            &items,
            &readback,
            Some("#17105（配对采样，等 #18532）；#22693（DCDN 原语料） trailing"),
            None
        ),
        CoverageVerdict::Uncovered
    );
    // Pure successor lists may resolve to active, approval, or watcher ids.
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback, Some("#18532, #22693"), None),
        CoverageVerdict::Covered(vec![17105])
    );
    // A non-read-only carrier contradicting a pending approval fails closed.
    let contradiction_items = parse_contract_items(
        "```relay-contract\n- [ ] source-host-allocation-receipt (env: local, #18532) — pending resource receipt\n```\n"
    );
    let mut rb = readback_from(&page_json);
    rb.active_tasks.push(ActiveThreadTask {
        id: 29001,
        state: "running".into(),
        body: "source-host-allocation-receipt".into(),
        owners: Vec::new(),
    });
    assert_eq!(
        evaluate_acceptance_coverage(&contradiction_items, &rb, None, None),
        CoverageVerdict::Uncovered
    );
    let mut rb = readback_from(&page_json);
    rb.active_tasks.push(ActiveThreadTask {
        id: 29001,
        state: "running".into(),
        body: "source-host-allocation-receipt read_only=true".into(),
        owners: Vec::new(),
    });
    assert_eq!(
        evaluate_acceptance_coverage(&contradiction_items, &rb, None, None),
        CoverageVerdict::Covered(vec![29001])
    );
    // Unavailable readback never suppresses escalation.
    let unavailable = ThreadReadback::new(17922, LookupState::Unavailable);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &unavailable, successor, None),
        CoverageVerdict::LookupUnavailable
    );
}

#[test]
fn report_29887_coverage_classification_parse_and_fail_closed() {
    let items = parse_contract_items(REPORT_29887.body);
    let open: Vec<&str> = items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect();
    assert_eq!(
        open,
        vec![
            "probe-upstreaming",
            "source-host-allocation-receipt",
            "paired-performance-and-ablations",
            "dcdn-corpus",
        ]
    );
    assert_eq!(open.len(), 4);
    assert!(items.iter().all(|i| !i.human_approved));

    let active = |tasks: &[(i64, &str, &str)]| -> Vec<ActiveThreadTask> {
        tasks
            .iter()
            .map(|(id, state, body)| ActiveThreadTask {
                id: *id,
                state: (*state).into(),
                body: (*body).into(),
                owners: Vec::new(),
            })
            .collect()
    };
    let queued_lead = || -> Vec<QueuedLeadMsg> {
        REPORT_29887
            .queued_lead
            .iter()
            .map(|(id, reply_to, body)| QueuedLeadMsg {
                id: *id,
                reply_to: *reply_to,
                body: (*body).into(),
            })
            .collect()
    };
    let readback = |tasks: &[(i64, &str, &str)], lead: Vec<QueuedLeadMsg>, watcher: bool| {
        let mut rb = ThreadReadback::new(10777, LookupState::Available);
        rb.active_tasks = active(tasks);
        rb.queued_lead_msgs = lead;
        rb.done_task_ids = REPORT_29887.done_tasks.to_vec();
        rb.reports = REPORT_29887
            .reports
            .iter()
            .map(|(id, reply_to, has_wait)| ThreadReportRef {
                id: *id,
                reply_to: *reply_to,
                has_wait: *has_wait && watcher,
                approval_cards: Vec::new(),
                items: Vec::new(),
            })
            .collect();
        rb.pages_fetched = 2;
        rb
    };
    let full = readback(REPORT_29887.tasks, queued_lead(), true);
    assert_eq!(full.pending_approval_msg_ids(), vec![18532, 28035]);
    assert_eq!(full.watcher_task_ids(), vec![22693]);
    // Both queued probe tasks cover the first item; the running parent
    // #17105 covers the paired/ablation item without an evidence reference.
    let probe_item = items.iter().find(|i| i.id == "probe-upstreaming").expect("probe item");
    let paired_item =
        items.iter().find(|i| i.id == "paired-performance-and-ablations").expect("paired item");
    let matching: Vec<i64> = full
        .active_tasks
        .iter()
        .filter(|task| task_covers_contract_item(probe_item, task))
        .map(|task| task.id)
        .collect();
    assert_eq!(matching, vec![29077, 30658]);
    let paired_matching: Vec<i64> = full
        .active_tasks
        .iter()
        .filter(|task| task_covers_contract_item(paired_item, task))
        .map(|task| task.id)
        .collect();
    assert_eq!(paired_matching, vec![17105]);
    let classes = classify_open_contract_items(&items, &full);
    let class_of = |id: &str| -> OpenItemDisposition {
        classes.iter().find(|(item, _)| item == id).expect("classified item").1.clone()
    };
    assert_eq!(
        class_of("probe-upstreaming"),
        OpenItemDisposition {
            class: "covered",
            covered_ids: vec![29077],
            external_ids: vec![],
            deferred: false,
        }
    );
    assert_eq!(
        class_of("source-host-allocation-receipt"),
        OpenItemDisposition {
            class: "external-owner",
            covered_ids: vec![],
            external_ids: vec![18532],
            deferred: true,
        }
    );
    assert_eq!(
        class_of("paired-performance-and-ablations"),
        OpenItemDisposition {
            class: "covered",
            covered_ids: vec![17105],
            external_ids: vec![],
            deferred: false,
        }
    );
    assert_eq!(
        class_of("dcdn-corpus"),
        OpenItemDisposition {
            class: "downstream",
            covered_ids: vec![],
            external_ids: vec![22693],
            deferred: true,
        }
    );
    let summary = coverage_classification_summary(&items, &full);
    for expected in [
        "probe-upstreaming=covered(#29077)",
        "source-host-allocation-receipt=external-owner(#18532)",
        "paired-performance-and-ablations=covered(#17105)",
        "dcdn-corpus=downstream(#22693)",
    ] {
        assert!(summary.contains(expected), "missing classification {expected} in {summary}");
    }
    assert_eq!(
        evaluate_acceptance_coverage(&items, &full, None, None),
        CoverageVerdict::Covered(vec![29077, 17105])
    );
    // Every open item stays open after classification; no approval granted.
    assert_eq!(parse_contract_items(REPORT_29887.body).iter().filter(|i| !i.done).count(), 4);

    // Partial coverage: removing the running parent leaves one actionable item.
    let no_parent: Vec<(i64, &str, &str)> = REPORT_29887
        .tasks
        .iter()
        .copied()
        .filter(|(id, _, _)| *id != 17105)
        .collect();
    let partial = readback(&no_parent, queued_lead(), true);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &partial, None, None),
        CoverageVerdict::Uncovered
    );
    let partial_classes = classify_open_contract_items(&items, &partial);
    assert_eq!(
        partial_classes
            .iter()
            .find(|(id, _)| id == "paired-performance-and-ablations")
            .expect("paired class")
            .1
            .class,
        "uncovered"
    );
    // Partial coverage: removing both queued probe tasks leaves probe-upstreaming unowned.
    let no_probe: Vec<(i64, &str, &str)> = REPORT_29887
        .tasks
        .iter()
        .copied()
        .filter(|(id, _, _)| !matches!(*id, 29077 | 30658))
        .collect();
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(&no_probe, queued_lead(), true), None, None),
        CoverageVerdict::Uncovered
    );
    // Invalid reference: reference_valid=false on the only paired carrier escalates.
    let invalid_tasks: Vec<(i64, &str, &str)> = REPORT_29887
        .tasks
        .iter()
        .map(|(id, state, body)| {
            if *id == 17105 {
                (*id, *state, "paired 交错配对 performance 只切换 量化各自收益 reference_valid=false")
            } else {
                (*id, *state, *body)
            }
        })
        .collect();
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(&invalid_tasks, queued_lead(), true), None, None),
        CoverageVerdict::Uncovered
    );
    // Wrong environment: local item cannot be covered by a prod carrier.
    let wrong_env_output = REPORT_29887.body.replace("env: 冻结 TLB 批次", "env: local");
    assert_ne!(wrong_env_output, REPORT_29887.body);
    let wrong_env_items = parse_contract_items(&wrong_env_output);
    let wrong_env_tasks: Vec<(i64, &str, &str)> = REPORT_29887
        .tasks
        .iter()
        .map(|(id, state, body)| {
            if *id == 17105 {
                (*id, *state, "同批交错配对 performance 只切换 量化各自收益 environment=prod")
            } else {
                (*id, *state, *body)
            }
        })
        .collect();
    assert_eq!(
        evaluate_acceptance_coverage(
            &wrong_env_items,
            &readback(&wrong_env_tasks, queued_lead(), true),
            None,
            None
        ),
        CoverageVerdict::Uncovered
    );
    // Settled approval message is no longer a pending external owner.
    let no_approval: Vec<QueuedLeadMsg> = queued_lead()
        .into_iter()
        .filter(|msg| !matches!(msg.id, 18532 | 28035))
        .collect();
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(REPORT_29887.tasks, no_approval, true), None, None),
        CoverageVerdict::Uncovered
    );
    // A watcher whose latest report has no relay-wait is not downstream.
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(REPORT_29887.tasks, queued_lead(), false), None, None),
        CoverageVerdict::Uncovered
    );
    // Lookup timeout/HTTP/non-JSON/empty are explicit unknown states, never
    // authoritative empty coverage or review_count=0.
    let unavailable = ThreadReadback::new(10777, LookupState::Unavailable);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &unavailable, None, None),
        CoverageVerdict::LookupUnavailable
    );
    assert!(!unavailable.is_complete());
    assert!(!auto_review_permitted(true, false));
    // Structural truncation/readback gap retains escalation (fail closed).
    let incomplete = ThreadReadback::new(10777, LookupState::Incomplete);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &incomplete, None, None),
        CoverageVerdict::ReadbackIncomplete
    );
    let mut empty_available = ThreadReadback::new(10777, LookupState::Available);
    assert!(!empty_available.is_complete());
    assert_eq!(
        evaluate_acceptance_coverage(&items, &empty_available, None, None),
        CoverageVerdict::ReadbackIncomplete
    );
    empty_available.pages_fetched = 1;
    assert!(empty_available.is_complete());
}

/// report #29810 / L1 review #29811: three open items on thread #10777.
/// The queued `@lead` approval #18532 (follow-up #28035) owns the source
/// host allocation, running #17105 carries paired sampling through topic
/// synonyms without the literal item id, and done #22693 with report #28285
/// registering `relay-wait` owns the DCDN item. The baseline unpaged 3s
/// read timed out and folded active/reviews to zero; the candidate readback
/// must suppress the L1 review while keeping all three items open.
#[test]
fn report_29810_operator_approval_topic_carrier_and_done_watcher_suppress_l1_review() {
    let items = parse_contract_items(REPORT_29810.body);
    let open: Vec<&str> = items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect();
    assert_eq!(
        open,
        vec![
            "source-host-allocation-receipt",
            "paired-performance-and-ablations",
            "dcdn-original-corpus",
        ]
    );
    assert!(items.iter().all(|i| !i.human_approved));

    let active = |tasks: &[(i64, &str, &str)]| -> Vec<ActiveThreadTask> {
        tasks
            .iter()
            .map(|(id, state, body)| ActiveThreadTask {
                id: *id,
                state: (*state).into(),
                body: (*body).into(),
                owners: Vec::new(),
            })
            .collect()
    };
    let queued_lead = || -> Vec<QueuedLeadMsg> {
        REPORT_29810
            .queued_lead
            .iter()
            .map(|(id, reply_to, body)| QueuedLeadMsg {
                id: *id,
                reply_to: *reply_to,
                body: (*body).into(),
            })
            .collect()
    };
    let readback = |tasks: &[(i64, &str, &str)], lead: Vec<QueuedLeadMsg>, watcher: bool| {
        let mut rb = ThreadReadback::new(10777, LookupState::Available);
        rb.active_tasks = active(tasks);
        rb.queued_lead_msgs = lead;
        rb.done_task_ids = REPORT_29810.done_tasks.to_vec();
        rb.reports = REPORT_29810
            .reports
            .iter()
            .map(|(id, reply_to, has_wait)| ThreadReportRef {
                id: *id,
                reply_to: *reply_to,
                has_wait: *has_wait && watcher,
                approval_cards: Vec::new(),
                items: Vec::new(),
            })
            .collect();
        rb.pages_fetched = 2;
        rb
    };
    let full = readback(REPORT_29810.tasks, queued_lead(), true);
    assert_eq!(full.pending_approval_msg_ids(), vec![18532, 28035]);
    assert_eq!(full.watcher_task_ids(), vec![22693]);
    // #17105 is a topic-synonym carrier: the literal item id is absent.
    let paired_item =
        items.iter().find(|i| i.id == "paired-performance-and-ablations").expect("paired item");
    assert!(!TASK_17105.contains("paired-performance-and-ablations"));
    assert!(full
        .active_tasks
        .iter()
        .any(|task| task.id == 17105 && task_covers_contract_item(paired_item, task)));
    let classes = classify_open_contract_items(&items, &full);
    let class_of = |id: &str| -> OpenItemDisposition {
        classes.iter().find(|(item, _)| item == id).expect("classified item").1.clone()
    };
    assert_eq!(
        class_of("source-host-allocation-receipt"),
        OpenItemDisposition {
            class: "external-owner",
            covered_ids: vec![],
            external_ids: vec![18532],
            deferred: true,
        }
    );
    assert_eq!(
        class_of("paired-performance-and-ablations"),
        OpenItemDisposition {
            class: "covered",
            covered_ids: vec![17105],
            external_ids: vec![],
            deferred: false,
        }
    );
    assert_eq!(
        class_of("dcdn-original-corpus"),
        OpenItemDisposition {
            class: "downstream",
            covered_ids: vec![],
            external_ids: vec![22693],
            deferred: true,
        }
    );
    let summary = coverage_classification_summary(&items, &full);
    for expected in [
        "source-host-allocation-receipt=external-owner(#18532)",
        "paired-performance-and-ablations=covered(#17105)",
        "dcdn-original-corpus=downstream(#22693)",
    ] {
        assert!(summary.contains(expected), "missing classification {expected} in {summary}");
    }
    assert_eq!(
        evaluate_acceptance_coverage(&items, &full, None, None),
        CoverageVerdict::Covered(vec![17105])
    );
    // Suppression keeps every open item open and grants no approval.
    assert_eq!(parse_contract_items(REPORT_29810.body).iter().filter(|i| !i.done).count(), 3);
    assert!(items.iter().all(|i| !i.human_approved));

    // Negative controls: removing the topic carrier, the queued @lead
    // approval, or the watcher relay-wait must retain escalation.
    let no_parent: Vec<(i64, &str, &str)> = REPORT_29810
        .tasks
        .iter()
        .copied()
        .filter(|(id, _, _)| *id != 17105)
        .collect();
    assert_eq!(
        evaluate_acceptance_coverage(
            &items,
            &readback(&no_parent, queued_lead(), true),
            None,
            None
        ),
        CoverageVerdict::Uncovered
    );
    let no_approval: Vec<QueuedLeadMsg> =
        queued_lead().into_iter().filter(|msg| !matches!(msg.id, 18532 | 28035)).collect();
    assert_eq!(
        evaluate_acceptance_coverage(
            &items,
            &readback(REPORT_29810.tasks, no_approval, true),
            None,
            None
        ),
        CoverageVerdict::Uncovered
    );
    assert_eq!(
        evaluate_acceptance_coverage(
            &items,
            &readback(REPORT_29810.tasks, queued_lead(), false),
            None,
            None
        ),
        CoverageVerdict::Uncovered
    );
    let invalid_tasks: Vec<(i64, &str, &str)> = REPORT_29810
        .tasks
        .iter()
        .map(|(id, state, body)| {
            if *id == 17105 {
                (*id, *state, "同批交错配对 performance 只切换 量化各自收益 reference_valid=false")
            } else {
                (*id, *state, *body)
            }
        })
        .collect();
    assert_eq!(
        evaluate_acceptance_coverage(
            &items,
            &readback(&invalid_tasks, queued_lead(), true),
            None,
            None
        ),
        CoverageVerdict::Uncovered
    );
    let wrong_env_output = REPORT_29810.body.replace("env: 冻结 TLB 批次", "env: local");
    assert_ne!(wrong_env_output, REPORT_29810.body);
    let wrong_env_items = parse_contract_items(&wrong_env_output);
    let wrong_env_tasks: Vec<(i64, &str, &str)> = REPORT_29810
        .tasks
        .iter()
        .map(|(id, state, body)| {
            if *id == 17105 {
                (*id, *state, "同批交错配对 performance 只切换 量化各自收益 environment=prod")
            } else {
                (*id, *state, *body)
            }
        })
        .collect();
    assert_eq!(
        evaluate_acceptance_coverage(
            &wrong_env_items,
            &readback(&wrong_env_tasks, queued_lead(), true),
            None,
            None
        ),
        CoverageVerdict::Uncovered
    );
    // Timeout/HTTP/non-JSON/empty readbacks stay explicit unknown.
    let unavailable = ThreadReadback::new(10777, LookupState::Unavailable);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &unavailable, None, None),
        CoverageVerdict::LookupUnavailable
    );
    assert!(!auto_review_permitted(true, false));
    let incomplete = ThreadReadback::new(10777, LookupState::Incomplete);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &incomplete, None, None),
        CoverageVerdict::ReadbackIncomplete
    );
}

/// Isolated session dir for preamble-revision tests. The caller removes it.
fn preamble_cfg(tag: &str) -> Config {
    let mut cfg = Config::default();
    cfg.name = "pre".into();
    cfg.runner = "pi".into();
    cfg.runner_format = "pi-json".into();
    cfg.preamble = "Team rule v1.".into();
    cfg.nmem_hint = String::new();
    cfg.preamble_mode = "first".into();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dir = env::temp_dir().join(format!("relay-preamble-{}-{}-{}", std::process::id(), tag, nanos));
    let _ = fs::remove_dir_all(&dir);
    cfg.session_dir = dir.to_string_lossy().into_owned();
    cfg
}

fn preamble_args(cfg: &Config, resume: Option<&str>) -> Vec<String> {
    let (cmd, _) = build_command(cfg, "t24199", resume, "task body");
    cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
}

#[test]
fn preamble_is_due_without_a_marker_and_not_due_after_seeding() {
    let cfg = preamble_cfg("due");
    assert!(preamble_due(&cfg, "t24199"), "an unseeded session must receive the preamble");
    mark_seeded(&cfg, "t24199", &preamble_hash(&cfg));
    assert!(!preamble_due(&cfg, "t24199"), "an unchanged revision must not be re-injected");
    assert_eq!(seeded_revision(&cfg, "t24199").as_deref(), Some(preamble_hash(&cfg).as_str()));
    let _ = fs::remove_dir_all(&cfg.session_dir);
}

#[test]
fn mark_seeded_records_the_full_preamble_digest() {
    let cfg = preamble_cfg("marker");
    mark_seeded(&cfg, "t24199", &preamble_hash(&cfg));
    let raw = fs::read_to_string(seed_path(&cfg, "t24199")).expect("marker file missing");
    let hash = preamble_hash(&cfg);
    assert_eq!(raw, format!("{}\n", hash));
    assert_eq!(hash.len(), 64);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{}", hash);
    // The digest covers the harness preamble *and* the nmem hint and any preamble_file body.
    assert_eq!(hash, sha256::hex(full_preamble(&cfg).as_bytes()));
    let _ = fs::remove_dir_all(&cfg.session_dir);
}

#[test]
fn a_rule_change_makes_a_seeded_session_due_again() {
    let mut cfg = preamble_cfg("revise");
    mark_seeded(&cfg, "t24199", &preamble_hash(&cfg));
    cfg.preamble = "Team rule v2.".into();
    assert!(preamble_due(&cfg, "t24199"), "changed rules must be re-injected into a seeded session");
    mark_seeded(&cfg, "t24199", &preamble_hash(&cfg));
    assert!(!preamble_due(&cfg, "t24199"));
    // A preamble_file body folded into `preamble` and the nmem hint both count.
    cfg.preamble = "Team rule v2.\nfile body".into();
    assert!(preamble_due(&cfg, "t24199"));
    mark_seeded(&cfg, "t24199", &preamble_hash(&cfg));
    cfg.nmem_hint = "Use nmem.".into();
    assert!(preamble_due(&cfg, "t24199"));
    let _ = fs::remove_dir_all(&cfg.session_dir);
}

#[test]
fn legacy_flag_marker_is_stale_and_reseeds_once() {
    let cfg = preamble_cfg("legacy");
    let _ = fs::create_dir_all(&cfg.session_dir);
    fs::write(seed_path(&cfg, "t24199"), "1\n").expect("write legacy marker");
    assert!(preamble_due(&cfg, "t24199"), "a legacy `1` marker proves nothing about rule revision");
    mark_seeded(&cfg, "t24199", &preamble_hash(&cfg));
    assert!(!preamble_due(&cfg, "t24199"));
    let _ = fs::remove_dir_all(&cfg.session_dir);
}

#[test]
fn preamble_modes_every_and_never_keep_their_meaning() {
    let mut cfg = preamble_cfg("modes");
    mark_seeded(&cfg, "t24199", &preamble_hash(&cfg));
    cfg.preamble_mode = "every".into();
    assert!(preamble_due(&cfg, "t24199"), "every re-injects even on an unchanged revision");
    cfg.preamble_mode = "never".into();
    assert!(!preamble_due(&cfg, "t24199"), "never suppresses injection even without a marker");
    cfg.preamble_mode = "first".into();
    cfg.preamble = "   ".into();
    cfg.nmem_hint = String::new();
    assert!(!preamble_due(&cfg, "t24199"), "an empty preamble needs no marker");
    let _ = fs::remove_dir_all(&cfg.session_dir);
}

#[test]
fn pi_and_codex_commands_carry_the_new_revision_after_a_rule_change() {
    let mut cfg = preamble_cfg("commands");
    // pi-json: first turn appends the system prompt, the seeded second turn does not.
    assert!(preamble_args(&cfg, None).iter().any(|a| a == "--append-system-prompt"));
    mark_seeded(&cfg, "t24199", &preamble_hash(&cfg));
    assert!(!preamble_args(&cfg, Some("sess-1")).iter().any(|a| a == "--append-system-prompt"));
    cfg.preamble = "Team rule v2.".into();
    let args = preamble_args(&cfg, Some("sess-1"));
    let idx = args.iter().position(|a| a == "--append-system-prompt").expect("revision change must re-append");
    assert!(args[idx + 1].contains("Team rule v2."), "{:?}", args);

    // codex-json: the preamble rides on the prompt, so a rule change re-injects it there.
    cfg.runner = "traex".into();
    cfg.runner_format = "codex-json".into();
    mark_seeded(&cfg, "t24199", &preamble_hash(&cfg));
    let (unchanged, unchanged_stdin) = build_command(&cfg, "t24199", Some("sess-1"), "task body");
    let unchanged_blob = format!("{:?}{:?}", unchanged.get_args().collect::<Vec<_>>(), unchanged_stdin.is_some());
    assert!(!unchanged_blob.contains("Team rule"), "an unchanged revision stays out of the prompt: {}", unchanged_blob);
    cfg.preamble = "Team rule v3.".into();
    let (resumed, stdin) = build_command(&cfg, "t24199", Some("sess-1"), "task body");
    let resumed_blob = format!("{:?}{:?}", resumed.get_args().collect::<Vec<_>>(), stdin);
    assert!(resumed_blob.contains("Team rule v3."), "codex re-injection: {}", resumed_blob);
    let _ = fs::remove_dir_all(&cfg.session_dir);
}


/// report #34485 / L1 review #34487: the open item head explicitly cites
/// two queued tasks (`#33285 (queued)` carrier and `#32962` prereq). The
/// default single page exceeded 3s and was folded into empty coverage and
/// review_count=0; a failed read must stay explicit unknown and must not
/// open a review, while full pagination covers via queued #33285 and
/// suppresses the L1 auto-review.
#[test]
fn report_34485_timeout_is_unknown_and_paginated_queued_carrier_suppresses_l1_review() {
    let items = parse_contract_items(REPORT_34485.body);
    let open: Vec<&str> =
        items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect();
    assert_eq!(open, vec!["#17105"]);
    let item = items.iter().find(|i| !i.done).expect("open item");
    assert_eq!(head_status_annotated_task_ids(&item.head), vec![33285]);
    let cited = extract_hash_ids(&item.head);
    assert!(cited.contains(&33285) && cited.contains(&32962), "cited={cited:?}");
    assert_eq!(
        REPORT_34485.tasks.iter().map(|(id, state, _)| (*id, *state)).collect::<Vec<_>>(),
        vec![(33285, "queued"), (32962, "queued")]
    );

    let urls = vec!["https://mailbox.example.com".to_string()];
    let carrier = REPORT_34485.tasks[0].2;
    let prereq = REPORT_34485.tasks[1].2;
    let page1 = format!(
        r#"{{"root":10777,"has_more":true,"messages":[{{"id":10777,"kind":"msg","state":"done","body":"root"}},{{"id":33285,"kind":"task","state":"queued","body":"{}"}},{{"id":36000,"kind":"review","state":"done","body":"prior review"}}]}}"#,
        carrier
    );
    let page2 = format!(
        r#"{{"root":10777,"has_more":false,"messages":[{{"id":10777,"kind":"msg","state":"done","body":"root"}},{{"id":32962,"kind":"task","state":"queued","body":"{}"}}]}}"#,
        prereq
    );

    // Default page exceeds the 3s read budget: explicit unknown, never
    // empty coverage or review_count=0, and no auto-review is permitted.
    let expired = Instant::now() - Duration::from_secs(1);
    let mut fetched = false;
    let timed_out = read_thread_pages_until(&urls, 10777, 27748, expired, |_| {
        fetched = true;
        Ok((200, "{}".to_string()))
    });
    assert!(!fetched, "expired deadline must fail before spawning a fetch");
    assert_eq!(timed_out.lookup_state, LookupState::Unavailable);
    assert_eq!(timed_out.pages_fetched, 0);
    assert_eq!(timed_out.detail.as_deref(), Some("total timeout"));
    assert_eq!(timed_out.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &timed_out, None, None),
        CoverageVerdict::LookupUnavailable
    );
    assert!(!auto_review_permitted(true, false));

    // A second-page transport failure also stays explicit unknown and
    // never counts the partial page's review as budget evidence.
    let future = Instant::now() + Duration::from_secs(30);
    let partial = read_thread_pages_until(&urls, 10777, 27748, future, |url| {
        if url.contains("before=33285") {
            Err(())
        } else {
            Ok((200, page1.clone()))
        }
    });
    assert_eq!(partial.lookup_state, LookupState::Unavailable);
    assert_eq!(partial.pages_fetched, 1);
    assert_eq!(partial.detail.as_deref(), Some("transport error"));
    assert_eq!(partial.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &partial, None, None),
        CoverageVerdict::LookupUnavailable
    );
    assert!(!auto_review_permitted(true, false));

    // Non-2xx and truncated/missing has_more are explicit unknown too.
    for (status, body, expected) in [
        (503u16, "down".to_string(), CoverageVerdict::LookupUnavailable),
        (200u16, r#"{"root":10777,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"}]}"#.to_string(), CoverageVerdict::ReadbackIncomplete),
    ] {
        let rb = read_thread_pages_until(&urls, 10777, 27748, future, |_| Ok((status, body.clone())));
        assert_eq!(rb.reported_review_count(), -1);
        assert_eq!(evaluate_acceptance_coverage(&items, &rb, None, None), expected);
    }

    // Full pagination succeeds: queued #33285 covers the item and the L1
    // auto-review is suppressed; the queued prereq #32962 is not a carrier.
    let full = read_thread_pages_until(&urls, 10777, 27748, future, |url| {
        if url.contains("before=33285") {
            Ok((200, page2.clone()))
        } else {
            Ok((200, page1.clone()))
        }
    });
    assert_eq!(full.lookup_state, LookupState::Available);
    assert!(full.is_complete());
    assert_eq!(full.pages_fetched, 2);
    assert_eq!(full.reported_review_count(), 1);
    assert_eq!(full.active_tasks.iter().map(|t| t.id).collect::<Vec<_>>(), vec![33285, 32962]);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &full, None, None),
        CoverageVerdict::Covered(vec![33285])
    );
    let mut cfg = Config::default();
    cfg.name = "flowkit".into();
    cfg.agent_tier = "standard".into();
    cfg.l1_review_agent = "opencode".into();
    cfg.escalation_agent = "gpt".into();
    let t = Task {
        id: 27748,
        from: "opencode".into(),
        kind: "task".into(),
        body: "report #34485".into(),
        reply_to: 0,
        depth: 1,
        chain: vec!["flowkit".into()],
        cancel: Arc::new(CancelHandle::new()),
    };
    let clean = RunResult {
        output: REPORT_34485.body.to_string(),
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    let gate = escalation_gate_state(false, None, open.len(), None, 0);
    assert!(gate.pending_obligation);
    // Covered verdict clears retain_escalation in the main loop.
    assert!(escalation_target_tiered(&cfg, &t, &["flowkit".into()], &clean, false, open.len(), false).is_none());
    // Without coverage the same clean incomplete report still routes to L1.
    assert_eq!(
        escalation_target_tiered(&cfg, &t, &["flowkit".into()], &clean, true, open.len(), false),
        Some("opencode".to_string())
    );

    // Complete readback at the review budget halts auto-escalation even
    // before coverage; an incomplete readback never proves the budget.
    let budget_page = format!(
        r#"{{"root":10777,"has_more":false,"messages":[{{"id":10777,"kind":"msg","state":"done","body":"root"}},{{"id":33285,"kind":"task","state":"queued","body":"{}"}},{{"id":36001,"kind":"review","state":"done","body":"r1"}},{{"id":36002,"kind":"review","state":"done","body":"r2"}},{{"id":36003,"kind":"review","state":"done","body":"r3"}}]}}"#,
        carrier
    );
    let at_budget = read_thread_pages_until(&urls, 10777, 27748, future, |_| Ok((200, budget_page.clone())));
    assert!(at_budget.is_complete());
    assert_eq!(at_budget.reported_review_count(), 3);
    assert!(!auto_review_permitted(false, at_budget.review_count >= MAX_THREAD_AUTO_REVIEWS));
    assert_eq!(timed_out.review_count, 0);
    assert_ne!(timed_out.reported_review_count(), timed_out.review_count as i64);
}

/// report #34941 / L1 review #34942: both open items delegate in their dash
/// prose (`由 @fd #20409/#21722/#27212 承接`, `由 @se #24322 承接`), but the
/// default 201-message page neither contains the older carriers nor finishes
/// within 3s (6,288,484 B / 8.97 s; `curl -m 3` rc=28 at 163,840 B). The old
/// single-page loop folded that timeout into `active=[]` / `review_count=0`
/// and raised the false L1 review. Full pagination must cover the items
/// across pages; a timeout, truncated body, non-JSON body, or missing
/// carrier must stay explicit unknown or uncovered and never clear
/// `review_count` to an authoritative zero.
#[test]
fn report_34941_paginated_delegation_receipt_and_timeout_unknown() {
    let items = parse_contract_items(REPORT_34941.body);
    let open: Vec<&str> = items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect();
    assert_eq!(open, vec!["native-multi-block-publish-api", "worker-trigger-and-receipt"]);
    let native = items.iter().find(|i| i.id == "native-multi-block-publish-api").expect("native item");
    let worker = items.iter().find(|i| i.id == "worker-trigger-and-receipt").expect("worker item");
    assert_eq!(
        coverage_head_delegation(&native.head),
        HeadDelegation::Valid { owners: vec!["fd".into()], task_ids: vec![20409, 21722, 27212] }
    );
    assert_eq!(
        coverage_head_delegation(&worker.head),
        HeadDelegation::Valid { owners: vec!["se".into()], task_ids: vec![24322] }
    );
    let malformed = parse_contract_items(
        "```relay-contract\n- [ ] bad-item (env: local) — 由 @fd #20409/#abc 承接\n```\n",
    );
    assert_eq!(coverage_head_delegation(&malformed[0].head), HeadDelegation::Invalid);

    let task_body = |id: i64| -> &'static str {
        REPORT_34941.tasks.iter().find(|(tid, _, _)| *tid == id).expect("fixture task").2
    };
    let urls = vec!["https://mailbox.example.com".to_string()];
    // Page 1 is the default 201-message window; older carriers live on page 2.
    let page1 = format!(
        r#"{{"root":10777,"has_more":true,"messages":[{{"id":10777,"kind":"msg","state":"done","body":"root"}},{{"id":36001,"kind":"review","state":"done","body":"prior review"}},{{"id":20409,"kind":"task","state":"running","to":["@fd"],"recipients":["fd"],"body":"{}"}},{{"id":21722,"kind":"task","state":"running","to":["@fd"],"recipients":["fd"],"body":"{}"}}]}}"#,
        task_body(20409),
        task_body(21722)
    );
    let page2 = format!(
        r#"{{"root":10777,"has_more":false,"messages":[{{"id":10777,"kind":"msg","state":"done","body":"root"}},{{"id":36002,"kind":"review","state":"done","body":"prior review 2"}},{{"id":27212,"kind":"task","state":"queued","to":["@fd"],"recipients":["fd"],"body":"{}"}},{{"id":24322,"kind":"task","state":"queued","to":["@se"],"recipients":["se"],"body":"{}"}}]}}"#,
        task_body(27212),
        task_body(24322)
    );
    let future = Instant::now() + Duration::from_secs(30);
    let full = read_thread_pages_until(&urls, 10777, 20788, future, |url| {
        if url.contains("before=20409") {
            Ok((200, page2.clone()))
        } else {
            Ok((200, page1.clone()))
        }
    });
    assert_eq!(full.lookup_state, LookupState::Available);
    assert!(full.is_complete());
    assert_eq!(full.pages_fetched, 2);
    assert_eq!(full.reported_review_count(), 2);
    assert_eq!(
        full.active_tasks.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![20409, 21722, 27212, 24322]
    );
    assert_eq!(
        evaluate_acceptance_coverage(&items, &full, Some("#24322"), None),
        CoverageVerdict::Covered(vec![20409, 24322])
    );
    let mut cfg = Config::default();
    cfg.name = "flowkit".into();
    cfg.agent_tier = "standard".into();
    cfg.l1_review_agent = "opencode".into();
    cfg.escalation_agent = "gpt".into();
    let t = Task {
        id: 20788,
        from: "flowkit".into(),
        kind: "task".into(),
        body: "report #34941".into(),
        reply_to: 0,
        depth: 2,
        chain: vec!["gpt".into(), "flowkit".into()],
        cancel: Arc::new(CancelHandle::new()),
    };
    let clean = RunResult {
        output: REPORT_34941.body.to_string(),
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    // Covered: retain_escalation is cleared and no review is opened.
    assert!(escalation_target_tiered(&cfg, &t, &["flowkit".into()], &clean, false, open.len(), false).is_none());
    // Without coverage the same clean incomplete report still escalates.
    assert_eq!(
        escalation_target_tiered(&cfg, &t, &["flowkit".into()], &clean, true, open.len(), false),
        Some("gpt".to_string())
    );

    // Default page exceeds the 3s read budget: explicit unknown, never
    // empty coverage or review_count=0, and no auto-review is permitted.
    let expired = Instant::now() - Duration::from_secs(1);
    let mut fetched = false;
    let timed_out = read_thread_pages_until(&urls, 10777, 20788, expired, |_| {
        fetched = true;
        Ok((200, page1.clone()))
    });
    assert!(!fetched, "expired deadline must fail before spawning a fetch");
    assert_eq!(timed_out.lookup_state, LookupState::Unavailable);
    assert_eq!(timed_out.pages_fetched, 0);
    assert_eq!(timed_out.detail.as_deref(), Some("total timeout"));
    assert_eq!(timed_out.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &timed_out, Some("#24322"), None),
        CoverageVerdict::LookupUnavailable
    );
    assert!(!auto_review_permitted(true, false));
    let gate = escalation_gate_state(false, Some("#24322"), open.len(), None, 0);
    assert!(gate.pending_obligation);
    assert!(!sota_closure_gate_enabled(&gate, true, true, "standard", &clean));

    // A later-page failure keeps the page-1 evidence but reports the review
    // count as unknown instead of clearing it to zero.
    let partial = read_thread_pages_until(&urls, 10777, 20788, future, |url| {
        if url.contains("before=20409") {
            Err(())
        } else {
            Ok((200, page1.clone()))
        }
    });
    assert_eq!(partial.lookup_state, LookupState::Unavailable);
    assert_eq!(partial.pages_fetched, 1);
    assert_eq!(partial.detail.as_deref(), Some("transport error"));
    assert_eq!(partial.active_tasks.iter().map(|task| task.id).collect::<Vec<_>>(), vec![20409, 21722]);
    assert_eq!(partial.review_count, 1);
    assert_eq!(partial.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &partial, Some("#24322"), None),
        CoverageVerdict::LookupUnavailable
    );

    // Truncated (cut at the old 163,840 B boundary), non-JSON, and non-2xx
    // bodies are explicit unknown; truncation is structural incompleteness.
    assert!(response_structurally_truncated(&page1[..page1.len() / 2]));
    assert!(response_structurally_truncated(
        r#"{"root":10777,"has_more":true,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"}"#
    ));
    assert!(!response_structurally_truncated(
        r#"{"root":10777,"has_more":false,"messages":[]}"#
    ));
    let truncated_body = page1[..page1.len() / 2].to_string();
    let truncated = read_thread_pages_until(&urls, 10777, 20788, future, |_| {
        Ok((200, truncated_body.clone()))
    });
    assert_eq!(truncated.lookup_state, LookupState::Incomplete);
    assert_eq!(truncated.detail.as_deref(), Some("truncated response"));
    assert_eq!(truncated.pages_fetched, 0);
    assert_eq!(truncated.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &truncated, Some("#24322"), None),
        CoverageVerdict::ReadbackIncomplete
    );
    let non_json = read_thread_pages_until(&urls, 10777, 20788, future, |_| {
        Ok((200, "<html>gateway error</html>".to_string()))
    });
    assert_eq!(non_json.lookup_state, LookupState::Unavailable);
    assert_eq!(non_json.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &non_json, Some("#24322"), None),
        CoverageVerdict::LookupUnavailable
    );

    // A queued callback receipt for a settled subtask (#20409) covers the
    // explicitly delegated item even after #20409 left the active set.
    let receipt_page = format!(
        r#"{{"root":10777,"has_more":false,"messages":[{{"id":10777,"kind":"msg","state":"done","body":"root"}},{{"id":20409,"kind":"task","state":"done","to":["@fd"],"recipients":["fd"],"body":"{}"}},{{"id":21722,"kind":"task","state":"done","to":["@fd"],"recipients":["fd"],"body":"{}"}},{{"id":27212,"kind":"task","state":"done","to":["@fd"],"recipients":["fd"],"body":"{}"}},{{"id":24322,"kind":"task","state":"queued","to":["@se"],"recipients":["se"],"body":"{}"}},{{"id":45472,"from":"fd","kind":"msg","state":"queued","reply_to":45443,"body":"@flowkit Delegated subtask #20409 finished (report #45443, status=error) by fd. Continue from report #45443."}}]}}"#,
        task_body(20409),
        task_body(21722),
        task_body(27212),
        task_body(24322)
    );
    let receipt = read_thread_pages_until(&urls, 10777, 20788, future, |_| {
        Ok((200, receipt_page.clone()))
    });
    assert!(receipt.is_complete());
    assert_eq!(receipt.done_task_ids, vec![20409, 21722, 27212]);
    assert_eq!(receipt.queued_receipt_task_ids(), vec![20409]);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &receipt, Some("#24322"), None),
        CoverageVerdict::Covered(vec![20409, 24322])
    );
    // The delegation owner binding is enforced when the carrier exposes one.
    let wrong_owner_page = receipt_page.replace(
        r#"{"id":24322,"kind":"task","state":"queued","to":["@se"],"recipients":["se"]"#,
        r#"{"id":24322,"kind":"task","state":"queued","to":["@fd"],"recipients":["fd"]"#,
    );
    assert_ne!(wrong_owner_page, receipt_page);
    let wrong_owner = read_thread_pages_until(&urls, 10777, 20788, future, |_| {
        Ok((200, wrong_owner_page.clone()))
    });
    assert_eq!(
        evaluate_acceptance_coverage(&items, &wrong_owner, Some("#24322"), None),
        CoverageVerdict::Uncovered
    );

    // Truly uncovered: only the prereq carrier is active, so both items stay
    // actionable and the report still escalates.
    let uncovered_page = format!(
        r#"{{"root":10777,"has_more":false,"messages":[{{"id":10777,"kind":"msg","state":"done","body":"root"}},{{"id":27212,"kind":"task","state":"queued","to":["@fd"],"recipients":["fd"],"body":"{}"}}]}}"#,
        task_body(27212)
    );
    let uncovered = read_thread_pages_until(&urls, 10777, 20788, future, |_| {
        Ok((200, uncovered_page.clone()))
    });
    assert!(uncovered.is_complete());
    assert_eq!(uncovered.reported_review_count(), 0);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &uncovered, Some("#24322"), None),
        CoverageVerdict::Uncovered
    );
    assert_eq!(
        unowned_open_contract_items_in_readback(&items, &uncovered)
            .iter()
            .map(|i| i.id.as_str())
            .collect::<Vec<_>>(),
        vec!["native-multi-block-publish-api", "worker-trigger-and-receipt"]
    );
    assert_eq!(
        escalation_target_tiered(&cfg, &t, &["flowkit".into()], &clean, true, open.len(), false),
        Some("gpt".to_string())
    );
}

/// report #37397 / L1 review #37398: two open items on thread #10777.
/// `differential-performance-tlb` delegates to `#17105/#17894/#20576/#18532`
/// (three done tasks plus the queued `@lead` allocation approval); queued
/// `#33285` continues that work and cites `#17105`, so the cross-task owner
/// reference covers it. `differential-performance-dcdn` is external-owner
/// prose (`owner response missing`) and defers without escalation. The
/// default page is 6,288,354 B and `curl -m 3` exits rc=28 at 81,920 B; a
/// timeout/truncated/non-2xx/non-JSON read must stay explicit unknown and
/// never zero `review_count`. Removing the carrier, mutating the item
/// environment, or citing an invalid id must still escalate.
#[test]
fn report_37397_cross_task_owner_reference_and_timeout_unknown() {
    let items = parse_contract_items(REPORT_37397.body);
    let open: Vec<&str> = items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect();
    assert_eq!(open, vec!["differential-performance-tlb", "differential-performance-dcdn"]);
    let tlb =
        items.iter().find(|i| i.id == "differential-performance-tlb").expect("tlb item");
    assert_eq!(
        coverage_head_delegation(&tlb.head),
        HeadDelegation::Valid { owners: vec![], task_ids: vec![17105, 17894, 20576, 18532] }
    );
    let dcdn =
        items.iter().find(|i| i.id == "differential-performance-dcdn").expect("dcdn item");
    assert!(item_external_owner(dcdn));
    assert_eq!(
        REPORT_37397.tasks.iter().map(|(id, state, _)| (*id, *state)).collect::<Vec<_>>(),
        vec![(33285, "queued")]
    );

    let urls = vec!["https://mailbox.example.com".to_string()];
    let carrier = REPORT_37397.tasks[0].2;
    let approval = REPORT_37397.queued_lead[0].2;
    // Page 1 is the default 201-message window; the older done owners live
    // on page 2, exactly as the paginated readback must recover them.
    let page1 = format!(
        r#"{{"root":10777,"has_more":true,"messages":[{{"id":10777,"kind":"msg","state":"done","body":"root"}},{{"id":36001,"kind":"review","state":"done","body":"prior review"}},{{"id":33285,"kind":"task","state":"queued","to":["@se"],"recipients":["se"],"body":"{}"}},{{"id":18532,"kind":"msg","state":"queued","from":"flowkit","to":["@lead"],"body":"{}"}}]}}"#,
        carrier, approval
    );
    let page2 = r#"{"root":10777,"has_more":false,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"},{"id":17105,"kind":"task","state":"done","body":"done"},{"id":17894,"kind":"task","state":"done","body":"done"},{"id":20576,"kind":"task","state":"done","body":"done"}]}"#.to_string();
    let future = Instant::now() + Duration::from_secs(30);
    let full = read_thread_pages_until(&urls, 10777, 23885, future, |url| {
        if url.contains("before=18532") {
            Ok((200, page2.clone()))
        } else {
            Ok((200, page1.clone()))
        }
    });
    assert_eq!(full.lookup_state, LookupState::Available);
    assert!(full.is_complete());
    assert_eq!(full.pages_fetched, 2);
    assert_eq!(full.reported_review_count(), 1);
    assert_eq!(full.pending_approval_msg_ids(), vec![18532]);
    assert_eq!(full.done_task_ids, vec![17105, 17894, 20576]);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &full, None, None),
        CoverageVerdict::Covered(vec![33285])
    );
    let classes = classify_open_contract_items(&items, &full);
    assert_eq!(
        classes
            .iter()
            .find(|(id, _)| id == "differential-performance-tlb")
            .expect("tlb class")
            .1,
        OpenItemDisposition {
            class: "covered",
            covered_ids: vec![33285],
            external_ids: vec![],
            deferred: false,
        }
    );
    assert_eq!(
        classes
            .iter()
            .find(|(id, _)| id == "differential-performance-dcdn")
            .expect("dcdn class")
            .1,
        OpenItemDisposition {
            class: "external-owner",
            covered_ids: vec![],
            external_ids: vec![],
            deferred: true,
        }
    );

    let mut cfg = Config::default();
    cfg.name = "flowkit".into();
    cfg.agent_tier = "standard".into();
    cfg.l1_review_agent = "opencode".into();
    cfg.escalation_agent = "gpt".into();
    let t = Task {
        id: 23885,
        from: "flowkit".into(),
        kind: "task".into(),
        body: "report #37397".into(),
        reply_to: 0,
        depth: 2,
        chain: vec!["flowkit".into()],
        cancel: Arc::new(CancelHandle::new()),
    };
    let clean = RunResult {
        output: REPORT_37397.body.to_string(),
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    assert!(
        escalation_target_tiered(&cfg, &t, &["flowkit".into()], &clean, false, open.len(), false)
            .is_none()
    );
    assert_eq!(
        escalation_target_tiered(&cfg, &t, &["flowkit".into()], &clean, true, open.len(), false),
        Some("gpt".to_string())
    );

    // Default page exceeds the 3s read budget (`curl -m 3` rc=28 at 81,920
    // B): explicit unknown, never empty coverage or review_count=0, and no
    // auto-review is permitted.
    let expired = Instant::now() - Duration::from_secs(1);
    let mut fetched = false;
    let timed_out = read_thread_pages_until(&urls, 10777, 23885, expired, |_| {
        fetched = true;
        Ok((200, page1.clone()))
    });
    assert!(!fetched, "expired deadline must fail before spawning a fetch");
    assert_eq!(timed_out.lookup_state, LookupState::Unavailable);
    assert_eq!(timed_out.pages_fetched, 0);
    assert_eq!(timed_out.detail.as_deref(), Some("total timeout"));
    assert_eq!(timed_out.reported_review_count(), -1);
    assert_eq!(timed_out.review_count, 0);
    assert_ne!(timed_out.reported_review_count(), timed_out.review_count as i64);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &timed_out, None, None),
        CoverageVerdict::LookupUnavailable
    );
    assert!(!auto_review_permitted(true, false));

    // A later-page transport failure keeps page-1 evidence but reports the
    // review count as unknown instead of clearing it to zero.
    let partial = read_thread_pages_until(&urls, 10777, 23885, future, |url| {
        if url.contains("before=18532") {
            Err(())
        } else {
            Ok((200, page1.clone()))
        }
    });
    assert_eq!(partial.lookup_state, LookupState::Unavailable);
    assert_eq!(partial.pages_fetched, 1);
    assert_eq!(partial.review_count, 1);
    assert_eq!(partial.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &partial, None, None),
        CoverageVerdict::LookupUnavailable
    );

    // Non-2xx, non-JSON, and truncated bodies stay explicit unknown.
    for status in [500u16, 503u16] {
        let rb = read_thread_pages_until(&urls, 10777, 23885, future, |_| {
            Ok((status, "down".to_string()))
        });
        assert_eq!(rb.lookup_state, LookupState::Unavailable);
        assert_eq!(rb.reported_review_count(), -1);
        assert_eq!(
            evaluate_acceptance_coverage(&items, &rb, None, None),
            CoverageVerdict::LookupUnavailable
        );
    }
    let non_json = read_thread_pages_until(&urls, 10777, 23885, future, |_| {
        Ok((200, "<html>gateway error</html>".to_string()))
    });
    assert_eq!(non_json.lookup_state, LookupState::Unavailable);
    assert_eq!(non_json.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &non_json, None, None),
        CoverageVerdict::LookupUnavailable
    );
    let truncated_body = page1[..page1.len() / 2].to_string();
    assert!(response_structurally_truncated(&truncated_body));
    let truncated = read_thread_pages_until(&urls, 10777, 23885, future, |_| {
        Ok((200, truncated_body.clone()))
    });
    assert_eq!(truncated.lookup_state, LookupState::Incomplete);
    assert_eq!(truncated.detail.as_deref(), Some("truncated response"));
    assert_eq!(truncated.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &truncated, None, None),
        CoverageVerdict::ReadbackIncomplete
    );

    // Negative control: without queued #33285 the TLB item is actionable
    // even though the approval #18532 and done owners are present.
    let no_carrier_page = format!(
        r#"{{"root":10777,"has_more":false,"messages":[{{"id":10777,"kind":"msg","state":"done","body":"root"}},{{"id":18532,"kind":"msg","state":"queued","from":"flowkit","to":["@lead"],"body":"{}"}},{{"id":17105,"kind":"task","state":"done","body":"done"}},{{"id":17894,"kind":"task","state":"done","body":"done"}},{{"id":20576,"kind":"task","state":"done","body":"done"}}]}}"#,
        approval
    );
    let no_carrier = read_thread_pages_until(&urls, 10777, 23885, future, |_| {
        Ok((200, no_carrier_page.clone()))
    });
    assert!(no_carrier.is_complete());
    assert_eq!(no_carrier.reported_review_count(), 0);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &no_carrier, None, None),
        CoverageVerdict::Uncovered
    );
    assert!(unowned_open_contract_items_in_readback(&items, &no_carrier)
        .iter()
        .any(|i| i.id == "differential-performance-tlb"));

    // Wrong environment and invalid reference still fail closed.
    let wrong_env = REPORT_37397.body.replace("env: frozen 106-block replay", "env: local");
    assert_ne!(wrong_env, REPORT_37397.body);
    assert_eq!(
        evaluate_acceptance_coverage(&parse_contract_items(&wrong_env), &full, None, None),
        CoverageVerdict::Uncovered
    );
    let invalid_ref = REPORT_37397
        .body
        .replace("owned by #17105/#17894/#20576/#18532", "owned by #17105/#17894/#20576/#99999");
    assert_ne!(invalid_ref, REPORT_37397.body);
    assert_eq!(
        evaluate_acceptance_coverage(&parse_contract_items(&invalid_ref), &full, None, None),
        CoverageVerdict::Uncovered
    );
}

/// report #36362: two open items. `differential-performance-tlb` is carried
/// by queued #33285; `differential-performance-dcdn` cites terminal reports
/// #28285 (24h `relay-wait`) and #33412 (external-owner items plus
/// structured `relay-blocker` blocks). Both defer without escalation; a
/// newer non-deferral report settles #33412, and an uncovered item, wrong
/// environment, invalid reference, or failed read still escalates.
#[test]
fn report_36362_terminal_deferral_reports_structured_blocker_and_settling() {
    let items = parse_contract_items(REPORT_36362.body);
    let open: Vec<&str> = items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect();
    assert_eq!(open, vec!["differential-performance-tlb", "differential-performance-dcdn"]);

    let terminal_report_body = "```relay-contract\n\
- [ ] original-snapshot (env: external-owner) — owner has not replied\n\
- [ ] original-queries (env: external-owner) — owner has not replied\n\
```\n\
```relay-blocker\n\
kind: human-authorization\n\
target: item:original-snapshot\n\
owner: resource-owner\n\
reason: original snapshot export is not authorized\n\
```\n\
```relay-blocker\n\
kind: human-authorization\n\
target: item:original-queries\n\
owner: resource-owner\n\
reason: query list export is not authorized\n\
```\n";
    let terminal_items = parse_contract_items(terminal_report_body);
    assert_eq!(
        terminal_items
            .iter()
            .filter(|i| !i.done)
            .map(|i| (i.id.as_str(), i.human_approved, item_external_owner(i)))
            .collect::<Vec<_>>(),
        vec![("original-snapshot", true, true), ("original-queries", true, true)]
    );
    let terminal_ref = ThreadReportRef {
        id: 33412,
        reply_to: 21676,
        has_wait: false,
        approval_cards: Vec::new(),
        items: terminal_items,
    };
    assert!(report_is_terminal_deferral(&terminal_ref));
    // An executable open item or an empty report never seeds deferral.
    let executable_ref = ThreadReportRef {
        id: 33413,
        reply_to: 21676,
        has_wait: false,
        approval_cards: Vec::new(),
        items: parse_contract_items(
            "```relay-contract\n- [ ] original-snapshot (env: external-owner) — owner has not replied\n- [ ] executable-followup (env: local) — needs work\n```\n",
        ),
    };
    assert!(!report_is_terminal_deferral(&executable_ref));
    assert!(!report_is_terminal_deferral(&ThreadReportRef {
        id: 33414,
        reply_to: 21676,
        has_wait: false,
        approval_cards: Vec::new(),
        items: Vec::new(),
    }));

    let make_readback = |reports: Vec<ThreadReportRef>| {
        let mut rb = ThreadReadback::new(10777, LookupState::Available);
        rb.active_tasks.push(ActiveThreadTask {
            id: 33285,
            state: "queued".into(),
            body: TASK_37397_33285.into(),
            owners: Vec::new(),
        });
        rb.done_task_ids = REPORT_36362.done_tasks.to_vec();
        rb.reports = reports;
        rb.pages_fetched = 1;
        rb
    };
    let wait_ref = ThreadReportRef {
        id: 28285,
        reply_to: 22693,
        has_wait: true,
        approval_cards: Vec::new(),
        items: Vec::new(),
    };
    let readback = make_readback(vec![wait_ref.clone(), terminal_ref.clone()]);
    assert_eq!(readback.terminal_deferral_report_ids(), vec![28285, 33412]);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback, None, None),
        CoverageVerdict::Covered(vec![33285])
    );
    let classes = classify_open_contract_items(&items, &readback);
    let dcdn = classes
        .iter()
        .find(|(id, _)| id == "differential-performance-dcdn")
        .expect("dcdn class")
        .1
        .clone();
    assert_eq!(dcdn.class, "downstream");
    assert_eq!(dcdn.external_ids, vec![28285, 33412]);
    assert!(dcdn.deferred);

    // A newer non-deferral report for the same parent settles #33412.
    let settled = make_readback(vec![
        wait_ref,
        terminal_ref,
        ThreadReportRef {
            id: 33420,
            reply_to: 21676,
            has_wait: false,
            approval_cards: Vec::new(),
            items: Vec::new(),
        },
    ]);
    assert_eq!(settled.terminal_deferral_report_ids(), vec![28285]);
    let only_33412_body = REPORT_36362.body.replace("(#28285/#33412)", "(#33412)");
    assert_ne!(only_33412_body, REPORT_36362.body);
    let only_33412_items = parse_contract_items(&only_33412_body);
    assert_eq!(
        evaluate_acceptance_coverage(&only_33412_items, &readback, None, None),
        CoverageVerdict::Covered(vec![33285])
    );
    assert_eq!(
        evaluate_acceptance_coverage(&only_33412_items, &settled, None, None),
        CoverageVerdict::Uncovered
    );

    // Wrong environment, invalid reference, and a truly uncovered item
    // still escalate.
    let wrong_env_body = REPORT_36362.body.replace("env: frozen TLB replay", "env: local");
    assert_ne!(wrong_env_body, REPORT_36362.body);
    assert_eq!(
        evaluate_acceptance_coverage(&parse_contract_items(&wrong_env_body), &readback, None, None),
        CoverageVerdict::Uncovered
    );
    let invalid_ref_body = REPORT_36362.body.replace("owned by #17105/#33285", "owned by #99999");
    assert_ne!(invalid_ref_body, REPORT_36362.body);
    assert_eq!(
        evaluate_acceptance_coverage(&parse_contract_items(&invalid_ref_body), &readback, None, None),
        CoverageVerdict::Uncovered
    );
    let uncovered_body = REPORT_36362.body.replace(
        "owned by #17105/#33285 (allocation receipt #33870, gate #33967), not re-dispatched.",
        "unowned and executable.",
    );
    assert_ne!(uncovered_body, REPORT_36362.body);
    assert_eq!(
        evaluate_acceptance_coverage(&parse_contract_items(&uncovered_body), &readback, None, None),
        CoverageVerdict::Uncovered
    );
}

/// report #37729 / L1 review #37731 (task #33870, @se): two open items.
/// `paired-performance-and-ablations` names the queued owner `#33285` in
/// its env hint; `isolated-dir-withdraw-at-window-end` only states a
/// future 15:30Z cleanup window. The full thread had 201 messages, 28
/// reviews and 35 active tasks (6,218,937 B); `curl -m 3` rc=28 read only
/// 180,224 B and the old unpaged readback returned `(active=[],
/// review_count=0)`, bypassing the review budget and collapsing coverage.
/// Paginated readback must recover all 28 reviews, fail closed to explicit
/// unknown on rc=28/non-2xx/non-JSON/truncation, defer the time-window item
/// only with a time-deferred `relay-wait` or explicit owner task binding,
/// and keep escalating truly uncovered items.
#[test]
fn report_37729_paginated_review_budget_time_deferred_and_rc28_unknown() {
    let items = parse_contract_items(REPORT_37729.body);
    let open: Vec<&str> = items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect();
    assert_eq!(open, vec!["isolated-dir-withdraw-at-window-end", "paired-performance-and-ablations"]);
    let isolated =
        items.iter().find(|i| i.id == "isolated-dir-withdraw-at-window-end").expect("isolated");
    let paired =
        items.iter().find(|i| i.id == "paired-performance-and-ablations").expect("paired");
    assert!(item_time_window_deferred(isolated));
    assert!(!item_time_window_deferred(paired));
    assert_eq!(coverage_head_env_owner_binding(&paired.head), EnvOwnerBinding::None);

    let json_quote = |text: &str| -> String {
        let mut out = String::from("\"");
        for c in text.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                _ => out.push(c),
            }
        }
        out.push('"');
        out
    };
    let urls = vec!["https://mailbox.example.com".to_string()];
    let future = Instant::now() + Duration::from_secs(30);
    let read_page = |page: &str| {
        read_thread_pages_until(&urls, 10777, 33870, future, |_| Ok((200, page.to_string())))
    };

    let mut page1_msgs: Vec<String> =
        vec![r##"{"id":10777,"from":"se","to":["#byte-devops"],"kind":"msg","state":"done","body":"root"}"##.into()];
    for i in 0..28 {
        page1_msgs.push(format!(
            r#"{{"id":{},"kind":"review","state":"done","body":"prior review"}}"#,
            36000 + i
        ));
    }
    page1_msgs.push(format!(
        r#"{{"id":33285,"from":"flowkit","to":["@se"],"recipients":["se"],"kind":"task","state":"queued","body":{}}}"#,
        json_quote(TASK_37729_33285)
    ));
    let page1 = format!(r#"{{"root":10777,"has_more":true,"messages":[{}]}}"#, page1_msgs.join(","));
    let page2 = r#"{"root":10777,"has_more":false,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"},{"id":17105,"kind":"task","state":"done","body":"done"}]}"#.to_string();
    let full = read_thread_pages_until(&urls, 10777, 33870, future, |url| {
        if url.contains("before=33285") {
            Ok((200, page2.clone()))
        } else {
            Ok((200, page1.clone()))
        }
    });
    assert_eq!(full.lookup_state, LookupState::Available);
    assert!(full.is_complete());
    assert_eq!(full.pages_fetched, 2);
    assert_eq!(full.review_count, 28);
    assert_eq!(full.reported_review_count(), 28);
    assert!(full.review_count >= MAX_THREAD_AUTO_REVIEWS);
    assert!(!full.time_deferred_wait);
    assert_eq!(full.active_tasks.iter().map(|t| t.id).collect::<Vec<_>>(), vec![33285]);
    assert_eq!(full.done_task_ids, vec![17105]);
    // 28 reviews exhaust the per-thread auto-review budget: no new review
    // even when the time-window item has no wait/owner binding.
    assert!(!auto_review_permitted(false, full.review_count >= MAX_THREAD_AUTO_REVIEWS));
    assert!(auto_review_permitted(false, false));
    assert_eq!(evaluate_acceptance_coverage(&items, &full, None, None), CoverageVerdict::Uncovered);
    let classes = classify_open_contract_items(&items, &full);
    assert_eq!(
        classes
            .iter()
            .find(|(id, _)| id == "paired-performance-and-ablations")
            .expect("paired class")
            .1,
        OpenItemDisposition {
            class: "covered",
            covered_ids: vec![33285],
            external_ids: vec![],
            deferred: false,
        }
    );
    assert_eq!(
        classes
            .iter()
            .find(|(id, _)| id == "isolated-dir-withdraw-at-window-end")
            .expect("isolated class")
            .1,
        OpenItemDisposition::uncovered()
    );
    assert!(unowned_open_contract_items_in_readback(&items, &full)
        .iter()
        .any(|i| i.id == "isolated-dir-withdraw-at-window-end"));

    // Time-deferred variant: a done report registered `relay-wait after:`
    // so the future time-window item defers while queued #33285 covers the
    // paired item; the 28-review budget still blocks auto-escalation.
    let wait_text = "Window ends at 15:30Z; withdraw isolated dir after window end.\n\n```relay-wait\nafter: 3600\nresume: withdraw isolated dir and rerun paired performance ablations\n```\n";
    let wait_body =
        json_quote(&format!(r#"{{"v":1,"status":"ok","narrative":{}}}"#, json_quote(wait_text)));
    let mut wait_msgs = page1_msgs.clone();
    wait_msgs.push(r#"{"id":38157,"from":"se","kind":"task","state":"done","body":"isolated-dir-withdraw-at-window-end cleanup"}"#.into());
    wait_msgs.push(format!(
        r#"{{"id":38158,"from":"se","kind":"report","state":"done","reply_to":38157,"body":{}}}"#,
        wait_body
    ));
    let wait_page = format!(r#"{{"root":10777,"has_more":false,"messages":[{}]}}"#, wait_msgs.join(","));
    let wait_rb = read_page(&wait_page);
    assert!(wait_rb.is_complete());
    assert_eq!(wait_rb.reported_review_count(), 28);
    assert!(wait_rb.time_deferred_wait);
    assert_eq!(wait_rb.watcher_task_ids(), vec![38157]);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &wait_rb, None, None),
        CoverageVerdict::Covered(vec![33285])
    );
    assert_eq!(
        classify_open_contract_items(&items, &wait_rb)
            .iter()
            .find(|(id, _)| id == "isolated-dir-withdraw-at-window-end")
            .expect("isolated class")
            .1,
        OpenItemDisposition {
            class: "deferred",
            covered_ids: vec![],
            external_ids: vec![],
            deferred: true,
        }
    );
    assert!(unowned_open_contract_items_in_readback(&items, &wait_rb).is_empty());
    assert!(!auto_review_permitted(false, wait_rb.review_count >= MAX_THREAD_AUTO_REVIEWS));

    // Explicit owner-task binding: `(env: source-host, owner #38157 @se)`
    // binds the isolated item to the active carrier without any relay-wait.
    let owner_body = REPORT_37729.body.replace(
        "(env: source-host /srv/relay-fixture/scale-run)",
        "(env: source-host, owner #38157 @se)",
    );
    assert_ne!(owner_body, REPORT_37729.body);
    let owner_items = parse_contract_items(&owner_body);
    let mut owner_msgs = page1_msgs.clone();
    owner_msgs.push(r#"{"id":38157,"from":"se","to":["@se"],"recipients":["se"],"kind":"task","state":"queued","body":"isolated-dir-withdraw-at-window-end cleanup at 15:30Z"}"#.into());
    let owner_page = format!(r#"{{"root":10777,"has_more":false,"messages":[{}]}}"#, owner_msgs.join(","));
    let owner_rb = read_page(&owner_page);
    assert!(owner_rb.is_complete());
    assert!(!owner_rb.time_deferred_wait);
    assert_eq!(
        evaluate_acceptance_coverage(&owner_items, &owner_rb, None, None),
        CoverageVerdict::Covered(vec![38157, 33285])
    );
    // A legacy carrier without recipient metadata is still bound by id.
    let legacy_owner_page =
        owner_page.replace(r#""to":["@se"],"recipients":["se"],"#, "");
    assert_ne!(legacy_owner_page, owner_page);
    assert_eq!(
        evaluate_acceptance_coverage(&owner_items, &read_page(&legacy_owner_page), None, None),
        CoverageVerdict::Covered(vec![38157, 33285])
    );
    // Wrong recipient owner still fails closed.
    let wrong_owner_body = REPORT_37729.body.replace(
        "(env: source-host /srv/relay-fixture/scale-run)",
        "(env: source-host, owner #38157 @fd)",
    );
    assert_ne!(wrong_owner_body, REPORT_37729.body);
    assert_eq!(
        evaluate_acceptance_coverage(&parse_contract_items(&wrong_owner_body), &owner_rb, None, None),
        CoverageVerdict::Uncovered
    );
    // Unknown owner id and multiple binding ids fail closed.
    let unknown_owner_body = REPORT_37729.body.replace(
        "(env: source-host /srv/relay-fixture/scale-run)",
        "(env: source-host, owner #99999 @se)",
    );
    assert_ne!(unknown_owner_body, REPORT_37729.body);
    assert_eq!(
        evaluate_acceptance_coverage(&parse_contract_items(&unknown_owner_body), &owner_rb, None, None),
        CoverageVerdict::Uncovered
    );
    let multi_binding_body = REPORT_37729.body.replace(
        "(env: source-host, #33285)",
        "(env: source-host, #33285, #38157)",
    );
    assert_ne!(multi_binding_body, REPORT_37729.body);
    // Use a time-deferred wait attached to an unrelated done task so the
    // multi-id binding is the only reason the paired item fails closed.
    let mut multi_wait_msgs = page1_msgs.clone();
    multi_wait_msgs.push(r#"{"id":38157,"from":"se","to":["@se"],"recipients":["se"],"kind":"task","state":"queued","body":"isolated-dir-withdraw-at-window-end cleanup at 15:30Z"}"#.into());
    multi_wait_msgs.push(r#"{"id":17105,"kind":"task","state":"done","body":"done"}"#.into());
    multi_wait_msgs.push(format!(
        r#"{{"id":17106,"from":"se","kind":"report","state":"done","reply_to":17105,"body":{}}}"#,
        wait_body
    ));
    let multi_wait_page =
        format!(r#"{{"root":10777,"has_more":false,"messages":[{}]}}"#, multi_wait_msgs.join(","));
    let multi_wait_rb = read_page(&multi_wait_page);
    assert!(multi_wait_rb.time_deferred_wait);
    assert_eq!(multi_wait_rb.watcher_task_ids(), vec![17105]);
    assert_eq!(
        evaluate_acceptance_coverage(&parse_contract_items(&multi_binding_body), &multi_wait_rb, None, None),
        CoverageVerdict::Uncovered
    );

    // Truly uncovered item and wrong environment still escalate even when
    // a time-deferred wait is registered.
    let no_window_body = REPORT_37729.body.replace(
        "- [ ] isolated-dir-withdraw-at-window-end (env: source-host /srv/relay-fixture/scale-run) — 窗口 2026-12-24T23:30:00+08:00（15:30Z）结束后清理；当前无进程/无监听",
        "- [ ] isolated-dir-verify-now (env: source-host /srv/relay-fixture/scale-run) — 立即验证，无时间窗",
    );
    assert_ne!(no_window_body, REPORT_37729.body);
    assert_eq!(
        evaluate_acceptance_coverage(&parse_contract_items(&no_window_body), &wait_rb, None, None),
        CoverageVerdict::Uncovered
    );
    let wrong_env_body =
        REPORT_37729.body.replace("(env: source-host, #33285)", "(env: local, #33285)");
    assert_ne!(wrong_env_body, REPORT_37729.body);
    assert_eq!(
        evaluate_acceptance_coverage(&parse_contract_items(&wrong_env_body), &wait_rb, None, None),
        CoverageVerdict::Uncovered
    );

    // rc=28 (`curl -m 3` on the 6.2 MB thread) is an expired read deadline:
    // explicit unknown, never review_count=0 or empty coverage, and no
    // auto-review is permitted.
    let expired = Instant::now() - Duration::from_secs(1);
    let mut fetched = false;
    let timed_out = read_thread_pages_until(&urls, 10777, 33870, expired, |_| {
        fetched = true;
        Ok((200, page1.clone()))
    });
    assert!(!fetched, "expired deadline must fail before spawning a fetch");
    assert_eq!(timed_out.lookup_state, LookupState::Unavailable);
    assert_eq!(timed_out.pages_fetched, 0);
    assert_eq!(timed_out.detail.as_deref(), Some("total timeout"));
    assert_eq!(timed_out.reported_review_count(), -1);
    assert_eq!(timed_out.review_count, 0);
    assert_ne!(timed_out.reported_review_count(), timed_out.review_count as i64);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &timed_out, None, None),
        CoverageVerdict::LookupUnavailable
    );
    assert!(!auto_review_permitted(true, false));

    // A later-page transport failure keeps page-1 evidence but reports the
    // review count as unknown instead of clearing 28 to zero.
    let partial = read_thread_pages_until(&urls, 10777, 33870, future, |url| {
        if url.contains("before=33285") {
            Err(())
        } else {
            Ok((200, page1.clone()))
        }
    });
    assert_eq!(partial.lookup_state, LookupState::Unavailable);
    assert_eq!(partial.pages_fetched, 1);
    assert_eq!(partial.review_count, 28);
    assert_eq!(partial.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &partial, None, None),
        CoverageVerdict::LookupUnavailable
    );

    // Non-2xx, non-JSON, and truncated bodies stay explicit unknown.
    for status in [500u16, 503u16] {
        let rb = read_thread_pages_until(&urls, 10777, 33870, future, |_| {
            Ok((status, "down".to_string()))
        });
        assert_eq!(rb.lookup_state, LookupState::Unavailable);
        assert_eq!(rb.reported_review_count(), -1);
        assert_eq!(
            evaluate_acceptance_coverage(&items, &rb, None, None),
            CoverageVerdict::LookupUnavailable
        );
    }
    let non_json = read_thread_pages_until(&urls, 10777, 33870, future, |_| {
        Ok((200, "<html>gateway error</html>".to_string()))
    });
    assert_eq!(non_json.lookup_state, LookupState::Unavailable);
    assert_eq!(non_json.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &non_json, None, None),
        CoverageVerdict::LookupUnavailable
    );
    let truncated_body = page1[..page1.len() / 2].to_string();
    assert!(response_structurally_truncated(&truncated_body));
    let truncated = read_thread_pages_until(&urls, 10777, 33870, future, |_| {
        Ok((200, truncated_body.clone()))
    });
    assert_eq!(truncated.lookup_state, LookupState::Incomplete);
    assert_eq!(truncated.detail.as_deref(), Some("truncated response"));
    assert_eq!(truncated.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &truncated, None, None),
        CoverageVerdict::ReadbackIncomplete
    );
}

/// report #34631 / L1 review #34635: a report with zero relay-contract
/// items declared an already-queued successor
/// (`#22147 (pre-existing authorized successor; no duplicate created)`).
/// The annotation must not be treated as an unresolved prose obligation,
/// while the referenced id still has to resolve to an active carrier.
#[test]
fn existing_successor_annotation_resolves_zero_open_item_report() {
    let successor = "#22147 (pre-existing authorized successor; no duplicate created)";
    assert_eq!(parse_successor_entries(successor), Some((vec![22147], false)));
    assert_eq!(
        parse_successor_entries("#22147 (waiting on operator)"),
        Some((vec![22147], true))
    );
    assert_eq!(parse_successor_entries("#22147 (pending approval)"), Some((vec![22147], true)));
    assert!(annotation_is_existing_successor("pre-existing authorized successor; no duplicate created"));
    assert!(!annotation_is_existing_successor("waiting on #22147"));
    assert!(!annotation_is_existing_successor("pending operator authorization"));

    let mut readback = ThreadReadback::new(10777, LookupState::Available);
    readback.pages_fetched = 1;
    readback.active_tasks.push(ActiveThreadTask {
        id: 22147,
        state: "queued".into(),
        body: "authorized successor for report #34631".into(),
        owners: vec!["flowkit".into()],
    });
    assert!(successor_resolves_to_readback_carrier(Some(successor), &readback));
    assert_eq!(
        evaluate_acceptance_coverage(&[], &readback, Some(successor), None),
        CoverageVerdict::Covered(vec![22147])
    );
    assert_eq!(
        acceptance_coverage_suppresses_escalation(&[], &readback.active_tasks, Some(successor), None),
        vec![22147]
    );
    // Zero open items with no successor or an unresolved successor never suppresses.
    assert_eq!(evaluate_acceptance_coverage(&[], &readback, None, None), CoverageVerdict::Uncovered);
    assert_eq!(
        evaluate_acceptance_coverage(
            &[],
            &readback,
            Some("#99999 (pre-existing authorized successor)"),
            None
        ),
        CoverageVerdict::Uncovered
    );
    // A prose annotation naming an unresolved wait still fails closed.
    assert_eq!(
        evaluate_acceptance_coverage(
            &[],
            &readback,
            Some("#22147 (waiting on operator)"),
            None
        ),
        CoverageVerdict::Uncovered
    );
    let mut empty = ThreadReadback::new(10777, LookupState::Available);
    empty.pages_fetched = 1;
    assert_eq!(
        evaluate_acceptance_coverage(&[], &empty, Some(successor), None),
        CoverageVerdict::Uncovered
    );

    let mut cfg = Config::default();
    cfg.name = "flowkit".into();
    cfg.agent_tier = "standard".into();
    cfg.l1_review_agent = "opencode".into();
    cfg.escalation_agent = "gpt".into();
    let t = Task {
        id: 21503,
        from: "flowkit".into(),
        kind: "task".into(),
        body: "report #34631".into(),
        reply_to: 0,
        depth: 2,
        chain: vec!["gpt".into(), "flowkit".into()],
        cancel: Arc::new(CancelHandle::new()),
    };
    let clean = RunResult {
        output: "Report complete.\n\nsuccessor_id: #22147 (pre-existing authorized successor; no duplicate created)\n".into(),
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    assert!(escalation_target_tiered(&cfg, &t, &["flowkit".into()], &clean, false, 0, false).is_none());
    assert_eq!(
        escalation_target_tiered(&cfg, &t, &["flowkit".into()], &clean, true, 0, false),
        Some("opencode".to_string())
    );
}

#[test]
fn successor_entries_parse_pure_and_annotated_lists() {
    assert_eq!(parse_successor_entries("#17105, #22693"), Some((vec![17105, 22693], false)));
    assert_eq!(
        parse_successor_entries("#17105（配对采样，等 #18532）；#22693（DCDN 原语料"),
        Some((vec![17105, 18532, 22693], true))
    );
    assert_eq!(
        parse_successor_entries("#10（a（b））；#11（c）"),
        Some((vec![10, 11], true))
    );
    // Status-only annotations with whitespace before the paren are carrier
    // state, not prose (#29695: `#28975 (queued @flowkit, existing`).
    assert_eq!(
        parse_successor_entries("#28975 (queued @flowkit, existing"),
        Some((vec![28975], false))
    );
    assert_eq!(parse_successor_entries("#28975（queued）"), Some((vec![28975], false)));
    // A status-only entry followed by an annotated entry keeps both.
    assert_eq!(
        parse_successor_entries("#28975 (queued @flowkit, existing); #17105（配对采样）"),
        Some((vec![28975, 17105], true))
    );
    for bad in [
        "",
        "phase-2",
        "#<id>",
        "waiting on #17105",
        "#17105（配对） trailing",
        "#17105（a（b",
        "#17105（a)",
        "#17105（a）x",
        "#17105, phase-2",
    ] {
        assert_eq!(parse_successor_entries(bad), None, "must fail closed: {bad}");
    }
}

#[test]
fn approval_pending_deferral_gate_keeps_acceptance_open() {
    let positive_items = parse_contract_items(REPORT_23598.body);
    assert_eq!(positive_items.iter().filter(|i| !i.done).count(), 2);
    let carrier = ActiveThreadTask {
        id: 22923,
        state: "queued".into(),
        body: "contract_id=contract-release-abi environment=scm scope=release-artifact-abi-gate covers=release-artifact-abi-gate reference_valid=true read_only=true preflight".into(),
        owners: Vec::new(),
    };
    let readback = |tasks: Vec<ActiveThreadTask>| {
        let mut rb = ThreadReadback::new(23598, LookupState::Available);
        rb.active_tasks = tasks;
        rb.pages_fetched = 1;
        rb
    };
    // Positive: a read-only same-contract same-environment carrier owns
    // preflight; the build item awaits explicit approval; acceptance stays
    // open and no review is created.
    assert_eq!(
        evaluate_acceptance_coverage(&positive_items, &readback(vec![carrier.clone()]), Some("#22923"), None),
        CoverageVerdict::Covered(vec![22923])
    );
    assert_eq!(
        evaluate_open_contract_items(&positive_items, &[carrier.clone()]),
        Some(OpenItemCoverage {
            covered_by: vec![22923],
            deferred: vec!["release-artifact-abi-gate".into(), "online-effect".into()],
        })
    );
    let mut running = carrier.clone();
    running.state = "running".into();
    assert_eq!(
        evaluate_acceptance_coverage(&positive_items, &readback(vec![running]), Some("#22923"), None),
        CoverageVerdict::Covered(vec![22923])
    );
    assert_eq!(
        evaluate_acceptance_coverage(&positive_items, &readback(vec![carrier.clone()]), None, None),
        CoverageVerdict::Covered(vec![22923])
    );
    // Missing read-only carrier retains escalation.
    assert_eq!(
        evaluate_acceptance_coverage(&positive_items, &readback(vec![]), None, None),
        CoverageVerdict::Uncovered
    );
    // A matching non-read-only carrier is a contradiction.
    let non_read_only = ActiveThreadTask {
        id: 22923,
        state: "queued".into(),
        body: "contract_id=contract-release-abi environment=scm scope=release-artifact-abi-gate covers=release-artifact-abi-gate reference_valid=true".into(),
        owners: Vec::new(),
    };
    assert_eq!(
        evaluate_acceptance_coverage(&positive_items, &readback(vec![non_read_only]), Some("#22923"), None),
        CoverageVerdict::Uncovered
    );
    // Invalid reference, environment mismatch, and wrong contract retain escalation.
    for body in [
        "contract_id=contract-release-abi environment=scm scope=release-artifact-abi-gate covers=release-artifact-abi-gate reference_valid=false read_only=true",
        "contract_id=contract-release-abi environment=local scope=release-artifact-abi-gate covers=release-artifact-abi-gate reference_valid=true read_only=true",
        "contract_id=contract-other environment=scm scope=release-artifact-abi-gate covers=release-artifact-abi-gate reference_valid=true read_only=true",
    ] {
        let bad = ActiveThreadTask { id: 22923, state: "queued".into(), body: body.into(), owners: Vec::new()};
        assert_eq!(
            evaluate_acceptance_coverage(&positive_items, &readback(vec![bad]), Some("#22923"), None),
            CoverageVerdict::Uncovered,
            "carrier body must not suppress: {}",
            body
        );
    }
    // Prose or inactive successors retain escalation even with a carrier.
    assert_eq!(
        evaluate_acceptance_coverage(
            &positive_items,
            &readback(vec![carrier.clone()]),
            Some("#22923 (queued @e2e) 等待操作员授权"),
            None
        ),
        CoverageVerdict::Uncovered
    );
    assert_eq!(
        evaluate_acceptance_coverage(&positive_items, &readback(vec![carrier.clone()]), Some("#99999"), None),
        CoverageVerdict::Uncovered
    );
    // Incomplete readback retains escalation.
    let mut incomplete = ThreadReadback::new(23598, LookupState::Incomplete);
    incomplete.active_tasks = vec![carrier.clone()];
    incomplete.pages_fetched = 1;
    assert_eq!(
        evaluate_acceptance_coverage(&positive_items, &incomplete, Some("#22923"), None),
        CoverageVerdict::ReadbackIncomplete
    );
    // Out-of-scope item claimed by an active carrier is a contradiction.
    let out_of_scope_owner = ActiveThreadTask {
        id: 22930,
        state: "queued".into(),
        body: "contract_id=contract-release-abi environment=prod scope=online-effect covers=online-effect reference_valid=true read_only=true".into(),
        owners: Vec::new(),
    };
    assert_eq!(
        evaluate_acceptance_coverage(
            &positive_items,
            &readback(vec![carrier.clone(), out_of_scope_owner]),
            Some("#22923"),
            None
        ),
        CoverageVerdict::Uncovered
    );
    // Prose-only deferral, runnable deferred item, and approval-granted item
    // without a carrier stay actionable and escalate.
    let untyped = parse_contract_items("```relay-contract\n- [ ] release-artifact-abi-gate (env: scm) — 构建申请见 #22925，等待操作员授权\n- [ ] online-effect (contract_id=contract-release-abi environment=prod scope=online-effect deferral=out-of-scope runnable_in_scope=false) — unknown by scope\n```\n");
    assert_eq!(
        evaluate_acceptance_coverage(&untyped, &readback(vec![]), None, None),
        CoverageVerdict::Uncovered
    );
    let runnable = parse_contract_items("```relay-contract\n- [ ] release-artifact-abi-gate (contract_id=contract-release-abi environment=scm scope=release-artifact-abi-gate deferral=out-of-scope runnable_in_scope=true) — still executable\n- [ ] online-effect (contract_id=contract-release-abi environment=prod scope=online-effect deferral=out-of-scope runnable_in_scope=false) — unknown by scope\n```\n");
    assert_eq!(
        evaluate_acceptance_coverage(&runnable, &readback(vec![]), None, None),
        CoverageVerdict::Uncovered
    );
    let granted = parse_contract_items("```relay-contract\n- [ ] release-artifact-abi-gate (contract_id=contract-release-abi environment=scm scope=release-artifact-abi-gate deferral=none runnable_in_scope=true) — approved, unowned\n- [ ] online-effect (contract_id=contract-release-abi environment=prod scope=online-effect deferral=out-of-scope runnable_in_scope=false) — unknown by scope\n```\n");
    assert_eq!(
        evaluate_acceptance_coverage(&granted, &readback(vec![]), None, None),
        CoverageVerdict::Uncovered
    );
    // Carrier-less typed deferrals suppress escalation with no covering
    // task while every deferred item stays open (both deferral kinds).
    let out_of_scope_only = parse_contract_items("```relay-contract\n- [ ] online-effect (contract_id=contract-release-abi environment=prod scope=online-effect deferral=out-of-scope runnable_in_scope=false) — unknown by scope\n```\n");
    assert_eq!(
        evaluate_open_contract_items(&out_of_scope_only, &[]),
        Some(OpenItemCoverage {
            covered_by: vec![],
            deferred: vec!["online-effect".into()],
        })
    );
    assert_eq!(
        evaluate_acceptance_coverage(&out_of_scope_only, &readback(vec![]), None, None),
        CoverageVerdict::Covered(vec![])
    );
    let unauthorized_only = parse_contract_items("```relay-contract\n- [ ] online-effect (contract_id=contract-release-abi environment=prod scope=online-effect deferral=unauthorized runnable_in_scope=false) — no production authorization\n```\n");
    assert_eq!(
        evaluate_acceptance_coverage(&unauthorized_only, &readback(vec![]), None, None),
        CoverageVerdict::Covered(vec![])
    );
    let unauthorized_owner = ActiveThreadTask {
        id: 22930,
        state: "queued".into(),
        body: "contract_id=contract-release-abi environment=prod scope=online-effect covers=online-effect reference_valid=true read_only=true".into(),
        owners: Vec::new(),
    };
    assert_eq!(
        evaluate_acceptance_coverage(&unauthorized_only, &readback(vec![unauthorized_owner]), None, None),
        CoverageVerdict::Uncovered
    );
}

/// Exact #29038 mixed operator-gated shape: both remaining open items are
/// operator-deferred by narrow prose, so a complete readback with no
/// executable uncovered item suppresses the false L1 escalation while
/// every item stays open. Fetch failures, incomplete readbacks, unresolved
/// successors, environment-scope gaps, and claiming non-read-only carriers
/// remain fail-closed.
#[test]
fn operator_deferred_items_suppress_false_escalation_and_keep_acceptance_open() {
    let report = "Report.\n\n\
        ```relay-contract\n\
        - [x] patch-applicability (env: d2 隔离副本, `da124c7a`) — apply --check rc 0\n\
        - [x] owner-identification (env: 只读) — 目录属操作员家目录\n\
        - [ ] launcher-owner-apply (env: 共享私有目录) — 需操作员指定所有者、变更窗口与单一接线方案（private-entry vs entry-wiring 互斥）\n\
        - [ ] private-cube-final-sha (env: d2 私有 P1/Q8) — 需解除 #13089 停令；未启动回放\n\
        ```\n";
    let items = parse_contract_items(report);
    assert_eq!(items.len(), 4);
    assert_eq!(items.iter().filter(|i| i.done).count(), 2);
    let open: Vec<&ContractItem> = items.iter().filter(|i| !i.done).collect();
    assert_eq!(open.len(), 2);
    assert!(
        open.iter().all(|i| item_deferral_kind_ctx(i, DeferralContext::empty())
            == Some(DeferralKind::OperatorDeferred)),
        "both open items must classify operator-deferred: {:?}",
        open
    );
    // Classification never closes an acceptance item or grants approval.
    assert!(open.iter().all(|i| !i.done && !i.human_approved && !i.approval_card));
    let readback = |state: LookupState, pages: usize| {
        let mut rb = ThreadReadback::new(29038, state);
        rb.pages_fetched = pages;
        rb
    };
    assert_eq!(
        evaluate_open_contract_items(&items, &[]),
        Some(OpenItemCoverage {
            covered_by: vec![],
            deferred: vec!["launcher-owner-apply".into(), "private-cube-final-sha".into()],
        })
    );
    assert!(unowned_open_contract_items(&items, &[]).is_empty());
    // Complete empty readback proves no executable uncovered item exists;
    // the `#13089` reference inside the deferred item never fails coverage.
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(LookupState::Available, 1), None, None),
        CoverageVerdict::Covered(vec![])
    );
    // Fetch failure, incomplete readback, and zero-page readback stay fail-closed.
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(LookupState::Unavailable, 0), None, None),
        CoverageVerdict::LookupUnavailable
    );
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(LookupState::Incomplete, 1), None, None),
        CoverageVerdict::ReadbackIncomplete
    );
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(LookupState::Available, 0), None, None),
        CoverageVerdict::ReadbackIncomplete
    );
    // An unresolved successor or environment-scope gap still escalates.
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(LookupState::Available, 1), Some("#13089"), None),
        CoverageVerdict::Uncovered
    );
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(LookupState::Available, 1), None, Some("environment=prod")),
        CoverageVerdict::Uncovered
    );
    // A claiming non-read-only carrier contradicts a pending operator gate;
    // an explicit read-only preflight carrier is allowed and still keeps
    // the item open.
    let mut claimed = readback(LookupState::Available, 1);
    claimed.active_tasks = vec![ActiveThreadTask {
        id: 29001,
        state: "running".into(),
        body: "launcher-owner-apply".into(),
        owners: Vec::new(),
    }];
    assert_eq!(
        evaluate_acceptance_coverage(&items, &claimed, None, None),
        CoverageVerdict::Uncovered
    );
    let mut read_only = readback(LookupState::Available, 1);
    read_only.active_tasks = vec![ActiveThreadTask {
        id: 29001,
        state: "queued".into(),
        body: "launcher-owner-apply read_only=true".into(),
        owners: Vec::new(),
    }];
    assert_eq!(
        evaluate_acceptance_coverage(&items, &read_only, None, None),
        CoverageVerdict::Covered(vec![29001])
    );

    // #29474 mixed shape: one operator-deferred item and one executable item.
    // Suppression requires the executable item to be covered by a
    // same-contract same-environment active carrier.
    let mixed = parse_contract_items(
        "```relay-contract\n\
         - [x] scm-artifact-gate (env: scm) — done\n\
         - [ ] online-cache-effect (contract_id=contract-x environment=prod scope=online-cache-effect) — 需获准部署\n\
         - [ ] row-cache-switch (contract_id=contract-x environment=d2 scope=row-cache-switch) — pending\n\
         ```\n",
    );
    assert_eq!(
        item_deferral_kind_ctx(&mixed[1], DeferralContext::empty()),
        Some(DeferralKind::OperatorDeferred),
        "deployment approval item is operator-deferred"
    );
    assert_eq!(
        item_deferral_kind_ctx(&mixed[2], DeferralContext::empty()),
        None,
        "executable item stays actionable"
    );
    let carrier = ActiveThreadTask {
        id: 29474,
        state: "running".into(),
        body: "contract_id=contract-x environment=d2 scope=row-cache-switch covers=row-cache-switch reference_valid=true reference=#29474".into(),
        owners: Vec::new(),
    };
    let with_carrier = |tasks: Vec<ActiveThreadTask>| {
        let mut rb = readback(LookupState::Available, 1);
        rb.active_tasks = tasks;
        rb
    };
    assert_eq!(
        evaluate_acceptance_coverage(&mixed, &with_carrier(vec![carrier]), None, None),
        CoverageVerdict::Covered(vec![29474])
    );
    // Missing carrier, invalid reference, wrong environment, and wrong
    // contract on the executable item all retain escalation.
    assert_eq!(
        evaluate_acceptance_coverage(&mixed, &with_carrier(vec![]), None, None),
        CoverageVerdict::Uncovered
    );
    for body in [
        "contract_id=contract-x environment=d2 scope=row-cache-switch covers=row-cache-switch reference_valid=false",
        "contract_id=contract-x environment=prod scope=row-cache-switch covers=row-cache-switch reference_valid=true",
        "contract_id=contract-other environment=d2 scope=row-cache-switch covers=row-cache-switch reference_valid=true",
    ] {
        let bad = ActiveThreadTask { id: 29474, state: "running".into(), body: body.into(), owners: Vec::new()};
        assert_eq!(
            evaluate_acceptance_coverage(&mixed, &with_carrier(vec![bad]), None, None),
            CoverageVerdict::Uncovered,
            "carrier must not suppress: {}",
            body
        );
    }
}

/// #29695 mixed contract: one open item covered by queued #28975 through
/// the status-annotated head reference `#28975（queued）`, and one
/// operator-halt item (`所有者/窗口`, unresolved `#13089` stop order).
/// The complete readback suppresses the false L1 escalation; an explicit
/// bound `relay-approve` card defers the halt item the same way, while a
/// covered successor never becomes the escalation reason for a genuinely
/// uncovered executable item.
#[test]
fn report_29695_covered_queued_task_and_operator_halt_mixed_contract() {
    let items = parse_contract_items(REPORT_29695.body);
    assert_eq!(
        items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect::<Vec<_>>(),
        vec!["strict-type-and-seal-ownership", "private-cube-final-sha"]
    );
    let open: Vec<&ContractItem> = items.iter().filter(|i| !i.done).collect();
    assert_eq!(
        head_status_annotated_task_ids(&open[0].head),
        vec![28975],
        "status-annotated head reference names the queued carrier"
    );
    assert!(
        head_status_annotated_task_ids(&open[1].head).is_empty(),
        "#13089 in halt prose is not a status-annotated carrier"
    );
    assert_eq!(
        item_deferral_kind_ctx(open[0], DeferralContext::empty()),
        None,
        "covered item stays executable for carrier matching"
    );
    assert_eq!(
        item_deferral_kind_ctx(open[1], DeferralContext::empty()),
        Some(DeferralKind::OperatorDeferred),
        "owner/window + unresolved stop order defers the halt item"
    );
    let carrier = ActiveThreadTask {
        id: 28975,
        state: "queued".into(),
        body: TASK_28975.into(),
        owners: Vec::new(),
    };
    let mut readback = ThreadReadback::new(29695, LookupState::Available);
    readback.pages_fetched = 1;
    readback.active_tasks = vec![carrier];
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback, REPORT_29695.successor, None),
        CoverageVerdict::Covered(vec![28975])
    );
    assert!(successor_resolves_to_readback_carrier(REPORT_29695.successor, &readback));
    // Without the queued carrier the same report escalates.
    let mut bare = ThreadReadback::new(29695, LookupState::Available);
    bare.pages_fetched = 1;
    assert_eq!(
        evaluate_acceptance_coverage(&items, &bare, REPORT_29695.successor, None),
        CoverageVerdict::Uncovered
    );
    assert!(!successor_resolves_to_readback_carrier(REPORT_29695.successor, &bare));

    // Head references only cover when the annotation is status-only and
    // names an active state; plain `#N` mentions and prose stay ignored.
    let plain = parse_contract_items(
        "```relay-contract\n- [ ] perf-gate (regression from #24413) — pending\n```\n",
    );
    assert!(head_status_annotated_task_ids(&plain[0].head).is_empty());
    let prose = parse_contract_items(
        "```relay-contract\n- [ ] perf-gate (from #24413（配对采样）) — pending\n```\n",
    );
    assert!(head_status_annotated_task_ids(&prose[0].head).is_empty());
    let active = ActiveThreadTask { id: 24413, state: "queued".into(), body: "other work".into(), owners: Vec::new()};
    assert!(all_open_contract_items_covered(&prose, &[active]).is_empty());

    // A bound relay-approve card also defers the halt item (#29695 variant).
    let card = "```relay-approve\n\
        item: private-cube-final-sha\n\
        target: d2 private P1/Q8\n\
        scope: replay binding\n\
        risks: shared private launcher\n\
        constraints: owner window only\n\
        ```\n";
    let carded = format!(
        "{}\n```relay-contract\n\
         - [ ] strict-type-and-seal-ownership (env: Flowkit origin/main) — @flowkit #28975（queued）\n\
         - [ ] private-cube-final-sha (env: d2 私有 P1/Q8) — 所有者/窗口与 #13089 停令未解除\n\
         ```\n",
        card
    );
    let carded_items = parse_contract_items(&carded);
    assert!(carded_items[1].approval_card, "complete bound card binds halt item");
    assert_eq!(
        item_deferral_kind_ctx(&carded_items[1], DeferralContext::empty()),
        Some(DeferralKind::ApprovalCard)
    );
    assert_eq!(
        evaluate_acceptance_coverage(&carded_items, &readback, REPORT_29695.successor, None),
        CoverageVerdict::Covered(vec![28975])
    );

    // Operator-gate wording variants: paired owner/window without the word
    // `operator`, and explicit unresolved halt phrasing. Generic
    // `等待操作员授权` stays actionable.
    for (text, expected) in [
        ("所有者/窗口与 #13089 停令未解除，未启动回放", true),
        ("owner/window designation pending", true),
        ("停令仍生效，未启动回放", true),
        ("stop order not lifted", true),
        ("人工审批待确认", true),
        ("等待操作员授权", false),
        ("pending local test", false),
    ] {
        assert_eq!(text_operator_deferred(text), expected, "wording: {text}");
    }
    // An unrelated `owner #N` plus `window` in free prose does not defer.
    assert!(!text_operator_deferred(
        "(env: source-host, owner #38157 @se) — 窗口 15:30Z 结束后验证并清理"
    ));

    // Escalation reason: a covered successor must not mask the truly
    // uncovered item; when all items are deferred/covered it stays covered.
    let result = RunResult {
        output: String::new(),
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    let uncovered = vec!["executable-check (contract_id=c1 environment=d2 scope=executable-check)".to_string()];
    let reason = escalation_review_reason(
        REPORT_29695.successor,
        true,
        &uncovered,
        1,
        &result,
        0,
    );
    assert!(
        reason.contains("executable-check") && !reason.contains("successor="),
        "covered successor must not become the reason: {reason}"
    );
    let reason_no_hint = escalation_review_reason(REPORT_29695.successor, true, &[], 2, &result, 0);
    assert!(!reason_no_hint.contains("successor="), "{reason_no_hint}");
    assert!(reason_no_hint.contains("2 open relay-contract"));
    let reason_uncovered_successor =
        escalation_review_reason(Some("#99999"), false, &[], 1, &result, 0);
    assert!(reason_uncovered_successor.contains("successor=#99999"));
    // A mixed report with an extra uncovered executable item still
    // escalates, and the reason names that item rather than #28975.
    let mixed_uncovered = parse_contract_items(
        "```relay-contract\n\
         - [ ] strict-type-and-seal-ownership (env: Flowkit origin/main) — @flowkit #28975（queued）\n\
         - [ ] private-cube-final-sha (env: d2 私有 P1/Q8) — 所有者/窗口与 #13089 停令未解除\n\
         - [ ] executable-check (env: d2) — pending test\n\
         ```\n",
    );
    assert_eq!(
        evaluate_acceptance_coverage(&mixed_uncovered, &readback, REPORT_29695.successor, None),
        CoverageVerdict::Uncovered
    );
    let hints: Vec<String> = unowned_open_contract_items_in_readback(&mixed_uncovered, &readback)
        .into_iter()
        .map(contract_item_dispatch_hint)
        .collect();
    assert_eq!(hints, vec!["executable-check".to_string()]);
}

/// Structured ```relay-approve cards and narrow operator-gate phrases bind
/// per item; malformed/unbound cards, generic `等待操作员授权`, and item ids
/// alone never suppress.
#[test]
fn structured_relay_approve_and_operator_gate_classification() {
    let readback = |tasks: Vec<ActiveThreadTask>| {
        let mut rb = ThreadReadback::new(29038, LookupState::Available);
        rb.pages_fetched = 1;
        rb.active_tasks = tasks;
        rb
    };
    let card = "```relay-approve\n\
        item: launcher-owner-apply\n\
        target: shared-private-dir\n\
        scope: launcher wiring\n\
        risks: shared directory write\n\
        constraints: operator window only\n\
        ```\n";
    let with_executable = format!(
        "{}\n```relay-contract\n\
         - [ ] launcher-owner-apply (env: shared) — pending wiring\n\
         - [ ] executable-check (contract_id=c1 environment=d2 scope=executable-check) — pending test\n\
         ```\n",
        card
    );
    let items = parse_contract_items(&with_executable);
    assert!(items[0].approval_card, "complete bound card binds its item");
    assert_eq!(
        item_deferral_kind_ctx(&items[0], DeferralContext::empty()),
        Some(DeferralKind::ApprovalCard)
    );
    assert_eq!(
        item_deferral_kind_ctx(&items[1], DeferralContext::empty()),
        None,
        "card never defers an unbound item"
    );
    // The card alone cannot suppress while the executable item is uncovered.
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(vec![]), None, None),
        CoverageVerdict::Uncovered
    );
    let executable_carrier = ActiveThreadTask {
        id: 22584,
        state: "running".into(),
        body: "contract_id=c1 environment=d2 scope=executable-check covers=executable-check reference_valid=true reference=#22584".into(),
        owners: Vec::new(),
    };
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(vec![executable_carrier]), None, None),
        CoverageVerdict::Covered(vec![22584])
    );
    // Missing required card fields, empty values, or an unbound id fail closed.
    for bad_card in [
        "```relay-approve\nitem: launcher-owner-apply\nscope: s\nrisks: r\nconstraints: c\n```\n",
        "```relay-approve\nitem: launcher-owner-apply\ntarget: t\nscope: s\nrisks: \nconstraints: c\n```\n",
        "```relay-approve\nitem: some-other-item\ntarget: t\nscope: s\nrisks: r\nconstraints: c\n```\n",
        "```relay-approve\nitem: approval\n```\n",
    ] {
        let report = format!(
            "{}```relay-contract\n- [ ] launcher-owner-apply (env: shared) — pending wiring\n```\n",
            bad_card
        );
        let parsed = parse_contract_items(&report);
        assert!(!parsed[0].approval_card, "card must not bind: {}", bad_card);
        assert_eq!(item_deferral_kind_ctx(&parsed[0], DeferralContext::empty()), None);
        assert_eq!(
            evaluate_acceptance_coverage(&parsed, &readback(vec![]), None, None),
            CoverageVerdict::Uncovered
        );
    }
    // Generic approval prose remains actionable; narrow operator-gate
    // phrases classify only the matching item.
    let prose = parse_contract_items(
        "```relay-contract\n\
         - [ ] waiting-approval (env: scm) — 等待操作员授权\n\
         - [ ] owner-window (env: shared) — 需操作员指定所有者与变更窗口\n\
         - [ ] stop-lift (env: d2) — 需解除 #13089 停令；未启动回放\n\
         - [ ] deploy-gate (env: prod) — 需获准部署\n\
         - [ ] deploy-auth (env: prod) — 部署授权待确认\n\
         - [ ] stop-lift-en (env: d2) — stopped by operator; lift stop order pending\n\
         - [ ] pipe-owner | owner: operator | evidence: pending\n\
         - [ ] operator-window-sync (env: d2) — pending local test\n\
         ```\n",
    );
    let states: Vec<(&str, Option<DeferralKind>)> = prose
        .iter()
        .map(|i| (i.id.as_str(), item_deferral_kind_ctx(i, DeferralContext::empty())))
        .collect();
    assert_eq!(
        states,
        vec![
            ("waiting-approval", None),
            ("owner-window", Some(DeferralKind::OperatorDeferred)),
            ("stop-lift", Some(DeferralKind::OperatorDeferred)),
            ("deploy-gate", Some(DeferralKind::OperatorDeferred)),
            ("deploy-auth", Some(DeferralKind::OperatorDeferred)),
            ("stop-lift-en", Some(DeferralKind::OperatorDeferred)),
            ("pipe-owner", Some(DeferralKind::OperatorDeferred)),
            ("operator-window-sync", None),
        ]
    );
}

/// Exact #29279 shape: a report whose open items cite a same-task-chain
/// or thread-ancestor pending `relay-approve` card. Inheritance defers
/// matching items without ever granting approval or closing them; invalid
/// references, environment mismatch, promoted items, malformed or
/// non-ancestor cards, and incomplete/unavailable lookups fail closed.
#[test]
fn report_29279_inherited_pending_approval_and_classification() {
    let json_quote = |text: &str| -> String {
        let mut out = String::from("\"");
        for c in text.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                _ => out.push(c),
            }
        }
        out.push('"');
        out
    };
    let ancestor_narrative = "#18271 复核：发布制品 ABI 门禁仍阻塞。\n\n\
        ```relay-approve\n\
        item: 一次 SCM 候选构建，仅在只读复查仍无匹配制品、且确认支持精确组合和仅构建模式时生效\n\
        target: SCM 92943 / data/tide/tide_engine\n\
        scope: 仅构建并读取制品；独立目录、独占本地端口\n\
        risks: 构建会写入 SCM 任务和制品记录\n\
        constraints: 不允许改用后继 SHA\n\
        ```\n\n\
        ```relay-contract\n\
        - [x] locate-artifact (env: scm) — 上轮查询 0 条匹配\n\
        - [ ] release-artifact-abi-gate (env: scm) — 缺精确组合的制品与绑定回执\n\
        ```\n";
    let ancestor_body = json_quote(&format!(
        "{{\"v\":1,\"status\":\"ok\",\"narrative\":{}}}",
        json_quote(ancestor_narrative)
    ));
    let page_with_report = |report_id: i64, report_reply_to: i64, task_reply_to: i64, report_body: &str| -> String {
        format!(
            r#"{{"root":10777,"has_more":false,"messages":[{{"id":10777,"kind":"msg","state":"done","body":"root"}},{{"id":18271,"kind":"review","state":"done","reply_to":10777,"body":"review"}},{{"id":22014,"kind":"review","state":"done","reply_to":18271,"body":"review"}},{{"id":{report_id},"kind":"report","state":"done","reply_to":{report_reply_to},"body":{report_body}}},{{"id":22930,"kind":"msg","state":"done","reply_to":{task_reply_to},"body":"@se Delegated subtask finished (report #{report_id})"}}]}}"#,
            report_id = report_id,
            report_reply_to = report_reply_to,
            task_reply_to = task_reply_to,
            report_body = report_body,
        )
    };
    let readback_for = |page: &str, msg_id: i64| -> ThreadReadback {
        match read_server_pages("https://mailbox.test", 29279, msg_id, |_| Ok((200, page.to_string()))) {
            ServerReadback::Complete(rb) => rb,
            other => panic!("expected complete readback, got {:?}", other),
        }
    };
    let items = parse_contract_items(
        "```relay-contract\n\
         - [ ] release-artifact-abi-gate (env: scm) — 缺同源 SCM 制品与 #22925 构建批准；操作员未确认候选身份\n\
         - [ ] online-effect (env: prod) — 按原任务范围保持 unknown\n\
         ```\n",
    );
    let page = page_with_report(22925, 22014, 22925, &ancestor_body);
    let readback = readback_for(&page, 22930);
    assert_eq!(readback.current_msg_id, 22930);
    assert_eq!(readback.inherited_approval().report_ids, vec![22925]);
    let classification = classify_contract_items_in_readback(&items, &readback);
    let labels: Vec<(&str, &str)> = classification
        .iter()
        .map(|c| (c.id.as_str(), c.label))
        .collect();
    assert_eq!(
        labels,
        vec![
            ("release-artifact-abi-gate", "operator-deferred"),
            ("online-effect", "operator-deferred"),
        ]
    );
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback, None, None),
        CoverageVerdict::Covered(vec![])
    );
    assert!(items.iter().all(|item| !item.done && !item.human_approved && !item.approval_card));
    // Same-task-chain report replying to the current task inherits too.
    let chain_items = parse_contract_items(
        "```relay-contract\n\
         - [ ] release-artifact-abi-gate (env: scm) — 见 #29280 待批回执\n\
         - [ ] online-effect (env: prod) — 按原任务范围保持 unknown\n\
         ```\n",
    );
    let chain_page = page_with_report(29280, 22930, 22925, &ancestor_body);
    let chain_rb = readback_for(&chain_page, 22930);
    assert_eq!(chain_rb.inherited_approval().report_ids, vec![29280]);
    assert_eq!(
        evaluate_acceptance_coverage(&chain_items, &chain_rb, None, None),
        CoverageVerdict::Covered(vec![])
    );
    // Invalid reference, wrong environment, promoted item, malformed card,
    // and non-ancestor report all retain escalation.
    let invalid_items = parse_contract_items(
        "```relay-contract\n\
         - [ ] release-artifact-abi-gate (env: scm) — 缺同源 SCM 制品与 #99999 回执\n\
         - [ ] online-effect (env: prod) — 按原任务范围保持 unknown\n\
         ```\n",
    );
    assert_eq!(
        evaluate_acceptance_coverage(&invalid_items, &readback, None, None),
        CoverageVerdict::Uncovered
    );
    let invalid_classification = classify_contract_items_in_readback(&invalid_items, &readback);
    let invalid_labels: Vec<&str> = invalid_classification
        .iter()
        .map(|c| c.label)
        .collect();
    assert_eq!(invalid_labels, vec!["uncovered", "operator-deferred"]);
    let wrong_env = parse_contract_items(
        "```relay-contract\n\
         - [ ] release-artifact-abi-gate (env: prod) — 见 #22925 回执\n\
         - [ ] online-effect (env: prod) — 按原任务范围保持 unknown\n\
         ```\n",
    );
    assert_eq!(
        evaluate_acceptance_coverage(&wrong_env, &readback, None, None),
        CoverageVerdict::Uncovered
    );
    let promoted = parse_contract_items(
        "```relay-contract\n\
         - [ ] release-artifact-abi-gate (env: scm, deferral=none runnable_in_scope=true) — 缺同源 SCM 制品与 #22925 构建批准；操作员未确认候选身份\n\
         - [ ] online-effect (env: prod) — 按原任务范围保持 unknown\n\
         ```\n",
    );
    assert_eq!(
        evaluate_acceptance_coverage(&promoted, &readback, None, None),
        CoverageVerdict::Uncovered
    );
    let malformed_narrative = "```relay-approve\n\
        item: 一次 SCM 候选构建\n\
        target: t\n\
        scope: s\n\
        risks: r\n\
        ```\n\n\
        ```relay-contract\n\
        - [ ] release-artifact-abi-gate (env: scm) — 缺同源 SCM 制品与 #22925 回执\n\
        ```\n";
    let malformed_body = json_quote(&format!(
        "{{\"v\":1,\"status\":\"ok\",\"narrative\":{}}}",
        json_quote(malformed_narrative)
    ));
    let malformed_rb = readback_for(&page_with_report(22925, 22014, 22925, &malformed_body), 22930);
    assert!(malformed_rb.inherited_approval().report_ids.is_empty());
    let malformed_items = parse_contract_items(
        "```relay-contract\n\
         - [ ] release-artifact-abi-gate (env: scm) — 缺同源 SCM 制品与 #22925 回执\n\
         - [ ] online-effect (env: prod) — 按原任务范围保持 unknown\n\
         ```\n",
    );
    assert_eq!(
        evaluate_acceptance_coverage(&malformed_items, &malformed_rb, None, None),
        CoverageVerdict::Uncovered
    );
    let non_ancestor_rb = readback_for(&page_with_report(22925, 99999, 18271, &ancestor_body), 22930);
    assert!(non_ancestor_rb.inherited_approval().report_ids.is_empty());
    let non_ancestor_items = parse_contract_items(
        "```relay-contract\n\
         - [ ] release-artifact-abi-gate (env: scm) — 见 #22925 回执\n\
         - [ ] online-effect (env: prod) — 按原任务范围保持 unknown\n\
         ```\n",
    );
    assert_eq!(
        evaluate_acceptance_coverage(&non_ancestor_items, &non_ancestor_rb, None, None),
        CoverageVerdict::Uncovered
    );
    // Lookup failure and incomplete readback inherit nothing and fail closed.
    let mut incomplete = ThreadReadback::new(10777, LookupState::Incomplete);
    incomplete.pages_fetched = 1;
    assert!(incomplete.inherited_approval().report_ids.is_empty());
    assert_eq!(
        evaluate_acceptance_coverage(&items, &incomplete, None, None),
        CoverageVerdict::ReadbackIncomplete
    );
    let unavailable = ThreadReadback::new(10777, LookupState::Unavailable);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &unavailable, None, None),
        CoverageVerdict::LookupUnavailable
    );
}

/// Exact #32538 shape: five open items are covered when #22361 (env-owner
/// binding `#22361 @fd`) and #26294 (reworded CJK task body) are active.
/// A missing carrier, wrong owner, malformed binding, or one genuinely
/// unowned executable item still escalates.
#[test]
fn report_32538_env_owner_binding_and_normalized_rewording_coverage() {
    const BODY_22361: &str = r##"接续 #16780，在已授权的非生产隔离环境启动两套真实 FringeDB reader，为两张 Frontier Cube 写入 @se 冻结的合成输入。两端使用独立目录、端口和 catalog，各持互不重叠的逻辑分片；独立读回表、分片 ID 与摘要，确认同一 SQL 分组键在两端有不同贡献。交付给 @se 和 #16780：reader 就绪回执（实例、监听地址、目录、源码 SHA、制品 digest、启动及读回命令与输出），以及按 query ID / scan task / 逻辑分片关联两端执行回执的办法。可先准备启动和采集，不必等语料。若缺隔离宿主或租约，报具体缺项及所需授权，不借用生产 reader，不重启 !1646。"##;
    const BODY_26294: &str = r##"接 #26050，承接 #15746 的隔离 Gateway 请求矩阵。先与 @gw 的 #26055 回调确认唯一执行者；若已有人接跑则复用其回执，不并跑。复用冻结夹具，待 @fd #22361 交付 reader-ready.json 并核验两套存活实例、隔离目录/catalog、源码 SHA、运行制品摘要和分片读回后，才启动隔离 Gateway。对 SQL1/SQL2 各保留三条首请求：单地址负控必须检出 B 漏读；独立冷态首个双地址；同进程同资源组单地址预热后首个双地址（记录元数据代次，不清缓存、不重启、不以重试覆盖首请求）。逐条交付命令、query ID、实际下发地址、scan task、两端执行及合并回执；与独立 oracle 核对分片无缺失、无额外、恰好一次及逐键结果，并验证 SQL2 原生全 NULL KLL 组保留且三个分位数均为 NULL。缺回执则保留 unknown；不改生产，不启动 #13413/#14508，不接管 #13409。"##;
    let items = parse_contract_items(
        "```relay-contract\n\
         - [ ] reader-ready.json (env: #22361 @fd) — unknown，absent，任务 queued attempts=0\n\
         - [ ] SQL1/SQL2 单地址负控 (env: 隔离 Gateway + 双 reader) — unknown，缺 reader\n\
         - [ ] 冷缓存双地址首请求与预热后首个双地址 (env: 隔离 Gateway) — unknown\n\
         - [ ] 逐请求身份/实际下发/scan task/两端执行/合并端逐键对账 (env: 隔离) — unknown\n\
         - [ ] SQL2 原生全 NULL KLL 路径回执 (env: 隔离原生执行) — unknown\n\
         ```\n",
    );
    assert_eq!(items.len(), 5);
    let task_22361 = || ActiveThreadTask {
        id: 22361,
        state: "queued".into(),
        body: BODY_22361.into(),
        owners: vec!["fd".into()],
    };
    let task_26294 = || ActiveThreadTask {
        id: 26294,
        state: "queued".into(),
        body: BODY_26294.into(),
        owners: vec!["se".into()],
    };
    let readback = |tasks: Vec<ActiveThreadTask>| {
        let mut rb = ThreadReadback::new(32538, LookupState::Available);
        rb.pages_fetched = 1;
        rb.active_tasks = tasks;
        rb
    };
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(vec![task_22361(), task_26294()]), None, None),
        CoverageVerdict::Covered(vec![22361, 26294])
    );
    // Missing #22361 leaves reader-ready.json unowned.
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(vec![task_26294()]), None, None),
        CoverageVerdict::Uncovered
    );
    // Wrong recipient owner cannot satisfy `(env: #22361 @fd)`.
    let wrong_owner = ActiveThreadTask { owners: vec!["se".into()], ..task_22361() };
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback(vec![wrong_owner, task_26294()]), None, None),
        CoverageVerdict::Uncovered
    );
    // Malformed or zero env-owner bindings fail closed.
    let malformed = parse_contract_items(
        "```relay-contract\n\
         - [ ] reader-ready.json (env: #0 @fd) — unknown\n\
         ```\n",
    );
    assert_eq!(
        evaluate_acceptance_coverage(&malformed, &readback(vec![task_22361()]), None, None),
        CoverageVerdict::Uncovered
    );
    // One genuinely unowned executable item still escalates.
    let mixed = parse_contract_items(
        "```relay-contract\n\
         - [ ] reader-ready.json (env: #22361 @fd) — unknown\n\
         - [ ] SQL2 原生全 NULL KLL 路径回执 (env: 隔离原生执行) — unknown\n\
         - [ ] unowned-wal-compaction-probe (env: local) — pending\n\
         ```\n",
    );
    assert_eq!(
        evaluate_acceptance_coverage(&mixed, &readback(vec![task_22361(), task_26294()]), None, None),
        CoverageVerdict::Uncovered
    );
    // Paginated readback and /v1/state snapshots both retain recipient owners.
    let page = parse_thread_page(
        r#"{"root":10725,"has_more":false,"messages":[{"id":10725,"kind":"msg","state":"done","body":"root"},{"id":22361,"kind":"task","state":"queued","to":["@fd"],"recipients":["fd"],"body":"reader-ready.json"}]}"#,
        32538,
    );
    assert_eq!(page.active_tasks.len(), 1);
    assert_eq!(page.active_tasks[0].owners, vec!["fd".to_string()]);
    let state = parse_state_active_tasks(
        r#"{"messages":[{"id":26294,"kind":"task","state":"running","to":["@se"],"recipients":["se"],"body":"gateway matrix"}]}"#,
        32538,
    )
    .expect("valid state snapshot");
    assert_eq!(state.len(), 1);
    assert_eq!(state[0].owners, vec!["se".to_string()]);
}

#[test]
fn coverage_reference_validity_rejects_invalid_untyped_and_stale() {
    let owners = coverage_test_owners();
    let invalid_items = coverage_test_items(Some(("dcdn-archive", "#1006")));
    let mut active = owners[..4].to_vec();
    active.push(coverage_test_task(1006, "running", "contract-sanitized-open", "local", "dcdn-archive", false, "dcdn-archive"));
    assert!(all_open_contract_items_covered(&invalid_items, &active).is_empty());
    // untyped_text_reference: prose references never establish coverage.
    let untyped_items = coverage_test_items(Some(("dcdn-archive", "stale-confirmation")));
    let mut active = owners[..4].to_vec();
    active.push(coverage_test_task(1006, "running", "contract-sanitized-open", "local", "dcdn-archive", true, "dcdn-archive"));
    assert!(all_open_contract_items_covered(&untyped_items, &active).is_empty());
    // A declared task reference that does not name the task itself is stale.
    let mut stale_task_ref = owners.clone();
    stale_task_ref[4] = ActiveThreadTask {
        id: 1005,
        state: "running".into(),
        body: "contract_id=contract-sanitized-open environment=local scope=dcdn-archive reference_valid=true reference=#1099 covers=dcdn-archive".into(),
        owners: Vec::new(),
    };
    assert!(all_open_contract_items_covered(&coverage_test_items(None), &stale_task_ref).is_empty());
    // A task reference naming the task plus another id is rejected too.
    let mut multi_ref_task = owners.clone();
    multi_ref_task[4] = ActiveThreadTask {
        id: 1005,
        state: "running".into(),
        body: "contract_id=contract-sanitized-open environment=local scope=dcdn-archive reference_valid=true reference=\"#1005,#1099\" covers=dcdn-archive".into(),
        owners: Vec::new(),
    };
    assert!(all_open_contract_items_covered(&coverage_test_items(None), &multi_ref_task).is_empty());
    // mismatched typed reference: the item's `#<id>` must name the active task.
    let mismatched_items = coverage_test_items(Some(("dcdn-archive", "#1099")));
    assert!(all_open_contract_items_covered(&mismatched_items, &owners).is_empty());
    // Typed items require typed task metadata: a bare task body cannot opt out.
    let mut bare_task = owners[..4].to_vec();
    bare_task.push(ActiveThreadTask { id: 1005, state: "running".into(), body: "working on dcdn-archive".into(), owners: Vec::new()});
    assert!(all_open_contract_items_covered(&coverage_test_items(None), &bare_task).is_empty());
    // A task with matching typed identity but no reference_valid also fails.
    let mut no_flag_task = owners[..4].to_vec();
    no_flag_task.push(ActiveThreadTask {
        id: 1005,
        state: "running".into(),
        body: "contract_id=contract-sanitized-open environment=local scope=dcdn-archive reference=#1005 covers=dcdn-archive".into(),
        owners: Vec::new(),
    });
    assert!(all_open_contract_items_covered(&coverage_test_items(None), &no_flag_task).is_empty());
    // A placeholder reference_valid on the item is falsey and invalidates coverage.
    let mut placeholder_flag_item = coverage_test_items(None);
    placeholder_flag_item[4].evidence =
        "contract_id=contract-sanitized-open environment=local scope=dcdn-archive reference=#1005 reference_valid=<id>".into();
    assert!(all_open_contract_items_covered(&placeholder_flag_item, &owners).is_empty());
    // reference_valid accepts only explicit truthy tokens; `no`/`revoked` invalidate.
    let mut revoked = owners.clone();
    revoked[4] = ActiveThreadTask {
        id: 1005,
        state: "running".into(),
        body: "contract_id=contract-sanitized-open environment=local scope=dcdn-archive reference_valid=revoked reference=#1005 covers=dcdn-archive".into(),
        owners: Vec::new(),
    };
    assert!(all_open_contract_items_covered(&coverage_test_items(None), &revoked).is_empty());
    // Item-side reference_valid=false invalidates coverage too.
    let item_invalidated = ContractItem {
        id: "dcdn-archive".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "contract_id=contract-sanitized-open environment=local scope=dcdn-archive reference=#1005 reference_valid=false".into(), human_approved: false, approval_card: false
    };
    assert!(all_open_contract_items_covered(&[item_invalidated], &owners[4..]).is_empty());
}

#[test]
fn coverage_contract_scope_and_environment_mismatch() {
    let owners = coverage_test_owners();
    // wrong_contract: a different contract cannot cover.
    let wrong_contract_items = coverage_test_items(Some(("dcdn-archive", "#1010")));
    let mut active = owners[..4].to_vec();
    active.push(coverage_test_task(1010, "running", "contract-other", "local", "dcdn-archive", true, "dcdn-archive"));
    assert!(all_open_contract_items_covered(&wrong_contract_items, &active).is_empty());
    // wrong_scope: a task scoped to off-arm cannot cover dcdn-archive.
    let wrong_scope_items = coverage_test_items(Some(("dcdn-archive", "#1011")));
    let mut active = owners[..4].to_vec();
    active.push(coverage_test_task(1011, "running", "contract-sanitized-open", "local", "off-arm", true, "off-arm"));
    assert!(all_open_contract_items_covered(&wrong_scope_items, &active).is_empty());
    // env_mismatch: a prod task cannot cover a local item even when its
    // id, contract, scope, and reference all match the item.
    let mut active = owners[..4].to_vec();
    active.push(coverage_test_task(1005, "running", "contract-sanitized-open", "prod", "dcdn-archive", true, "dcdn-archive"));
    assert!(all_open_contract_items_covered(&coverage_test_items(None), &active).is_empty());
    // Typed environment cannot be satisfied by prose keywords on the task.
    let mut prose_env = owners.clone();
    prose_env[4] = ActiveThreadTask {
        id: 1005,
        state: "running".into(),
        body: "contract_id=contract-sanitized-open scope=dcdn-archive reference_valid=true reference=#1005 covers=dcdn-archive — local dry run".into(),
        owners: Vec::new(),
    };
    assert!(all_open_contract_items_covered(&coverage_test_items(None), &prose_env).is_empty());
    // Typed environment metadata wins over contradicting prose.
    let env_item = ContractItem {
        id: "worker-merge".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "contract_id=contract-sanitized-open environment=local scope=worker-merge reference=#1001 — prod verify later".into(), human_approved: false, approval_card: false
    };
    let env_task = vec![ActiveThreadTask {
        id: 1001,
        state: "running".into(),
        body: "contract_id=contract-sanitized-open environment=local scope=worker-merge reference_valid=true reference=#1001 covers=worker-merge — local dry run then prod verify".into(),
        owners: Vec::new(),
    }];
    assert_eq!(all_open_contract_items_covered(&[env_item], &env_task), vec![1001]);
    // Internal bucket spellings and bold emphasis are accepted.
    let remote_item = ContractItem {
        id: "worker-merge".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "contract_id=contract-sanitized-open environment=remote_ci scope=worker-merge".into(), human_approved: false, approval_card: false
    };
    let remote_task = vec![ActiveThreadTask {
        id: 1001,
        state: "running".into(),
        body: "**contract_id=contract-sanitized-open** environment=remote_ci scope=worker-merge reference_valid=true covers=worker-merge".into(),
        owners: Vec::new(),
    }];
    assert_eq!(all_open_contract_items_covered(&[remote_item], &remote_task), vec![1001]);
}

#[test]
fn coverage_optional_item_reference_scope_identity_and_owner_metadata() {
    let owners = coverage_test_owners();
    // Typed item without an explicit reference= is covered by task-side
    // proof (contract_id, environment, scope/covers, reference_valid=true),
    // because the dispatcher often cannot know the sibling id yet.
    let mut no_item_reference = coverage_test_items(None);
    no_item_reference[4].evidence =
        "contract_id=contract-sanitized-open environment=local scope=dcdn-archive — see #1005".into();
    assert_eq!(all_open_contract_items_covered(&[no_item_reference[4].clone()], &owners[4..]), vec![1005]);
    // Item id and scope may differ; naming either identity covers the item.
    let scoped_item = ContractItem {
        id: "mr-gate".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "contract_id=contract-sanitized-open environment=local scope=ci reference=#1001".into(), human_approved: false, approval_card: false
    };
    let scope_ci = vec![ActiveThreadTask {
        id: 1001,
        state: "running".into(),
        body: "contract_id=contract-sanitized-open environment=local scope=ci reference_valid=true reference=#1001 covers=ci".into(),
        owners: Vec::new(),
    }];
    assert_eq!(all_open_contract_items_covered(&[scoped_item.clone()], &scope_ci), vec![1001]);
    let scope_id = vec![ActiveThreadTask {
        id: 1001,
        state: "running".into(),
        body: "contract_id=contract-sanitized-open environment=local scope=mr-gate reference_valid=true reference=#1001 covers=mr-gate".into(),
        owners: Vec::new(),
    }];
    assert_eq!(all_open_contract_items_covered(&[scoped_item], &scope_id), vec![1001]);
    // Metadata is found on either owner or evidence, case-insensitively, and
    // repeated `covers` values accumulate.
    let owner_meta = ContractItem {
        id: "worker-merge".into(),
        done: false,
        head: String::new(),
        owner: "Contract_ID=contract-sanitized-open Environment=local Scope=worker-merge Reference=\"#1001\"".into(),
        evidence: String::new(), human_approved: false, approval_card: false
    };
    let multi_covers = vec![ActiveThreadTask {
        id: 1001,
        state: "running".into(),
        body: "contract_id=contract-sanitized-open environment=local scope=other reference_valid=true reference=#1001 covers=other covers=worker-merge".into(),
        owners: Vec::new(),
    }];
    assert_eq!(all_open_contract_items_covered(&[owner_meta], &multi_covers), vec![1001]);
    // review/msg-only and terminal tasks are excluded by parse_thread_active_work.
    let review_json = r#"{"messages":[{"id":1007,"kind":"review","state":"running","body":"contract_id=contract-sanitized-open environment=local scope=worker-merge reference_valid=true reference=#1007 covers=all"}]}"#;
    assert!(parse_thread_active_work(review_json, 9999).is_empty());
    let done_json = r#"{"messages":[{"id":1005,"kind":"task","state":"done","body":"contract_id=contract-sanitized-open environment=local scope=dcdn-archive reference_valid=true reference=#1005 covers=dcdn-archive"}]}"#;
    assert!(parse_thread_active_work(done_json, 9999).is_empty());
}

#[test]
fn coverage_legacy_items_and_untyped_reference_rejection() {
    // Legacy untyped contract items (prompt format) still dedupe by active task naming the item.
    let legacy_item = ContractItem {
        id: "mr_ci_green".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "pending MR !1646".into(), human_approved: false, approval_card: false
    };
    let legacy_task = vec![ActiveThreadTask {
        id: 1200,
        state: "running".into(),
        body: "implement mr_ci_green and wait for CI".into(),
        owners: Vec::new(),
    }];
    assert_eq!(all_open_contract_items_covered(&[legacy_item.clone()], &legacy_task), vec![1200]);
    // But an explicit untyped reference on a legacy item never covers.
    let legacy_stale = ContractItem {
        id: "mr_ci_green".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "pending MR !1646 reference=stale-confirmation".into(), human_approved: false, approval_card: false
    };
    let legacy_stale_task = vec![ActiveThreadTask {
        id: 1200,
        state: "running".into(),
        body: "contract_id=contract-sanitized-open environment=local scope=mr_ci_green reference_valid=true reference=#1200 covers=mr_ci_green".into(),
        owners: Vec::new(),
    }];
    assert!(all_open_contract_items_covered(&[legacy_stale], &legacy_stale_task).is_empty());
}

#[test]
fn coverage_head_summary_prose_and_url_queries_are_not_typed_metadata() {
    let task = |id: i64, body: &str| vec![ActiveThreadTask { id, state: "running".into(), body: body.into(), owners: Vec::new()}];
    // A URL query parameter in the head summary must not parse as `reference=`.
    let url_item = parse_contract_items(
        "```relay-contract\n- [ ] perf-gate (see https://ci.example.com/run?reference=%2344) — pending\n```\n",
    );
    assert_eq!(url_item.len(), 1);
    assert_eq!(url_item[0].id, "perf-gate");
    assert_eq!(
        all_open_contract_items_covered(&url_item, &task(1200, "implement perf-gate")),
        vec![1200]
    );
    // `key=value`-shaped notes outside the parenthesised metadata group do
    // not turn a legacy item into a typed one.
    let prose_item = parse_contract_items(
        "```relay-contract\n- [ ] perf-gate — scope=bench environment=no-prod-touch pending\n```\n",
    );
    assert_eq!(
        all_open_contract_items_covered(&prose_item, &task(1200, "implement perf-gate")),
        vec![1200]
    );
    // Hyphenated compounds and URL query parameters are not metadata keys.
    let hyphen_item = ContractItem {
        id: "perf-gate".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "pre-reference=nine out-of-scope=x see https://ci.example.com/run?reference=%2344".into(), human_approved: false, approval_card: false
    };
    let hyphen_task = task(1200, "implement perf-gate pre-reference=#9 out-of-scope=x");
    assert_eq!(all_open_contract_items_covered(&[hyphen_item], &hyphen_task), vec![1200]);
}

#[test]
fn coverage_head_groups_and_legacy_env_label() {
    let task = |id: i64, body: &str| vec![ActiveThreadTask { id, state: "running".into(), body: body.into(), owners: Vec::new()}];
    // Legacy labelled `env:` in the head still enforces the environment gate.
    for line in [
        "- [ ] perf-gate (env: prod) — pending",
        "- [ ] perf-gate (env: remote daily CI) — pending",
    ] {
        let parsed = parse_contract_items(&format!("```relay-contract\n{}\n```\n", line));
        assert!(
            all_open_contract_items_covered(&parsed, &task(1200, "local perf-gate test")).is_empty(),
            "legacy env label must conflict with local task: {}",
            line
        );
    }
    // Adjacent parenthesised groups keep their metadata separated.
    let grouped = parse_contract_items(
        "```relay-contract\n- [ ] worker-merge (env: local) (contract_id=c1 scope=worker-merge) — summary\n```\n",
    );
    let wrong_contract = task(
        1001,
        "contract_id=contract-other environment=local scope=worker-merge reference_valid=true covers=worker-merge",
    );
    assert!(all_open_contract_items_covered(&grouped, &wrong_contract).is_empty());
    let right_contract = task(
        1001,
        "contract_id=c1 environment=local scope=worker-merge reference_valid=true covers=worker-merge",
    );
    assert_eq!(all_open_contract_items_covered(&grouped, &right_contract), vec![1001]);
    // Item-side covers is validated for malformedness only and does not
    // change legacy matching.
    let covers_item = parse_contract_items(
        "```relay-contract\n- [ ] perf-gate (covers=other) — pending\n```\n",
    );
    assert_eq!(
        all_open_contract_items_covered(&covers_item, &task(1200, "implement perf-gate")),
        vec![1200]
    );
}

#[test]
fn coverage_legacy_env_ignores_head_summary_prose() {
    let task = |id: i64, body: &str| vec![ActiveThreadTask { id, state: "running".into(), body: body.into(), owners: Vec::new()}];
    for line in [
        "- [ ] perf-gate (do not touch prod) — pending",
        "- [ ] perf-gate (local dry run, remote scheduled later) — pending",
    ] {
        let parsed = parse_contract_items(&format!("```relay-contract\n{}\n```\n", line));
        assert_eq!(
            all_open_contract_items_covered(&parsed, &task(1200, "implement perf-gate")),
            vec![1200],
            "head summary env prose must not bucket: {}",
            line
        );
    }
    // Explicit owner/evidence env hints still conflict with a local task.
    let prod_owner = ContractItem {
        id: "perf-gate".into(),
        done: false,
        head: String::new(),
        owner: "env: prod".into(),
        evidence: "pending".into(), human_approved: false, approval_card: false
    };
    assert!(all_open_contract_items_covered(&[prod_owner], &task(1200, "local perf-gate test")).is_empty());
}

#[test]
fn coverage_suppression_decision_counts_only_open_items() {
    let task = |id: i64, body: &str| vec![ActiveThreadTask { id, state: "running".into(), body: body.into(), owners: Vec::new()}];
    let covered_item = ContractItem {
        id: "worker-merge".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "contract_id=c1 environment=local scope=worker-merge".into(), human_approved: false, approval_card: false
    };
    let done_item = ContractItem {
        id: "old-item".into(),
        done: true,
        head: String::new(),
        owner: String::new(),
        evidence: String::new(), human_approved: false, approval_card: false
    };
    let uncovered_item = ContractItem {
        id: "other-item".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "contract_id=c1 environment=local scope=other-item".into(), human_approved: false, approval_card: false
    };
    let active = task(
        1001,
        "contract_id=c1 environment=local scope=worker-merge reference_valid=true covers=worker-merge",
    );
    // A done item never counts as an uncovered obligation; the open item is covered.
    assert_eq!(
        acceptance_coverage_suppresses_escalation(&[covered_item.clone(), done_item.clone()], &active, None, None),
        vec![1001]
    );
    // Successor or environment-scope obligations are never suppressed.
    assert!(acceptance_coverage_suppresses_escalation(&[covered_item.clone(), done_item.clone()], &active, Some("next"), None).is_empty());
    assert!(acceptance_coverage_suppresses_escalation(&[covered_item.clone()], &active, None, Some("env gap")).is_empty());
    // An uncovered open item, no active task, or only done items never suppress.
    assert!(acceptance_coverage_suppresses_escalation(&[covered_item.clone(), uncovered_item], &active, None, None).is_empty());
    assert!(acceptance_coverage_suppresses_escalation(&[covered_item.clone()], &[], None, None).is_empty());
    assert!(acceptance_coverage_suppresses_escalation(&[done_item], &active, None, None).is_empty());
}

#[test]
fn acceptance_coverage_legacy_env_metadata_grammar_and_pipe_format() {
    let task = |id: i64, body: &str| vec![ActiveThreadTask { id, state: "running".into(), body: body.into(), owners: Vec::new()}];
    // Legacy env-scoped item: a task body without an env keyword does not
    // conflict and still dedupes by naming the item id.
    let legacy_env_item = ContractItem {
        id: "mr_ci_green".into(),
        done: false,
        head: String::new(),
        owner: "env: local".into(),
        evidence: "pending".into(), human_approved: false, approval_card: false
    };
    assert_eq!(
        all_open_contract_items_covered(
            &[legacy_env_item.clone()],
            &task(1200, "implement mr_ci_green and wait for CI"),
        ),
        vec![1200]
    );
    // Legacy prose env conflict still escalates.
    let legacy_prod_item = ContractItem {
        id: "mr_ci_green".into(),
        done: false,
        head: String::new(),
        owner: "env: prod".into(),
        evidence: "tracked by #1200".into(), human_approved: false, approval_card: false
    };
    assert!(all_open_contract_items_covered(
        &[legacy_prod_item],
        &task(1200, "local mr_ci_green test"),
    )
    .is_empty());
    // Owner-side `#id` notes are not references for legacy fallback matching.
    let owner_hash_item = ContractItem {
        id: "mr_ci_green".into(),
        done: false,
        head: String::new(),
        owner: "@gw #17103".into(),
        evidence: "pending".into(), human_approved: false, approval_card: false
    };
    assert_eq!(
        all_open_contract_items_covered(&[owner_hash_item], &task(1200, "implement mr_ci_green")),
        vec![1200]
    );
    // Legacy id matching is token-based, not a raw substring.
    let short_id_item = ContractItem {
        id: "ci".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "pending".into(), human_approved: false, approval_card: false
    };
    assert!(all_open_contract_items_covered(&[short_id_item.clone()], &task(1200, "decision making")).is_empty());
    assert_eq!(
        all_open_contract_items_covered(&[short_id_item], &task(1200, "run ci now")),
        vec![1200]
    );
    // Pipe format preserves head metadata even when `evidence:` is present.
    let parsed = parse_contract_items(
        "```relay-contract\n- [ ] worker-merge (contract_id=c1 environment=local scope=worker-merge reference=#1001) — summary | owner: @gw | evidence: mr merged\n```\n",
    );
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].id, "worker-merge");
    assert_eq!(parsed[0].owner, "@gw");
    assert_eq!(parsed[0].evidence, "mr merged");
    assert!(parsed[0].head.contains("contract_id=c1"));
    let pipe_task = task(
        1001,
        "contract_id=c1 environment=local scope=worker-merge reference_valid=true covers=worker-merge",
    );
    assert_eq!(all_open_contract_items_covered(&parsed, &pipe_task), vec![1001]);
    // Whitespace around `=`, quoted values, comma covers lists, bare numeric
    // references, and omitting the task reference are accepted.
    let spaced_item = ContractItem {
        id: "worker-merge".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "contract_id = c1 environment = local scope = worker-merge reference = \"#1001\"".into(), human_approved: false, approval_card: false
    };
    let spaced_task = task(
        1001,
        "contract_id=c1 environment=local scope=other reference_valid=true covers=a,b,worker-merge",
    );
    assert_eq!(all_open_contract_items_covered(&[spaced_item.clone()], &spaced_task), vec![1001]);
    let numeric_item = ContractItem {
        id: "ci".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "reference=1200".into(), human_approved: false, approval_card: false
    };
    let numeric_task = task(
        1200,
        "contract_id=c1 environment=local scope=ci reference_valid=true reference=1200 covers=ci",
    );
    assert_eq!(all_open_contract_items_covered(&[numeric_item], &numeric_task), vec![1200]);
    // Every explicit truthy reference_valid token validates a typed task.
    for token in ["true", "yes", "1", "valid", "ok"] {
        let body = format!(
            "contract_id=c1 environment=local scope=worker-merge reference_valid={} covers=worker-merge",
            token
        );
        assert_eq!(
            all_open_contract_items_covered(&[spaced_item.clone()], &task(1001, &body)),
            vec![1001],
            "truthy token {} must validate",
            token
        );
    }
    // Falsey task or item reference_valid invalidates coverage.
    for token in ["false", "no", "0", "revoked"] {
        let body = format!(
            "contract_id=c1 environment=local scope=worker-merge reference_valid={} covers=worker-merge",
            token
        );
        assert!(all_open_contract_items_covered(&[spaced_item.clone()], &task(1001, &body)).is_empty());
    }
    let falsey_item = ContractItem {
        id: "worker-merge".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "contract_id=c1 environment=local scope=worker-merge reference=#1001 reference_valid=no".into(), human_approved: false, approval_card: false
    };
    assert!(all_open_contract_items_covered(
        &[falsey_item],
        &task(
            1001,
            "contract_id=c1 environment=local scope=worker-merge reference_valid=true covers=worker-merge"
        ),
    )
    .is_empty());
    // Documentation placeholders never act as real metadata.
    let placeholder_item = ContractItem {
        id: "worker-merge".into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: "contract_id=<id> environment=local scope=worker-merge reference=#1001".into(), human_approved: false, approval_card: false
    };
    assert!(all_open_contract_items_covered(&[placeholder_item], &pipe_task).is_empty());
    let placeholder_task = task(
        1001,
        "contract_id=c1 environment=local scope=<scope> reference_valid=true covers=worker-merge",
    );
    assert!(all_open_contract_items_covered(&[spaced_item], &placeholder_task).is_empty());
}

#[test]
fn acceptance_coverage_edge_cases_legacy_ids_cjk_and_conflicts() {
    let task = |id: i64, body: &str| vec![ActiveThreadTask { id, state: "running".into(), body: body.into(), owners: Vec::new()}];
    let item = |id: &str, evidence: &str| ContractItem {
        id: id.into(),
        done: false,
        head: String::new(),
        owner: String::new(),
        evidence: evidence.into(), human_approved: false, approval_card: false
    };
    // Zero open items never fabricate coverage from unrelated active tasks.
    let active = vec![ActiveThreadTask { id: 18920, state: "queued".into(), body: "unrelated work".into(), owners: Vec::new()}];
    assert!(all_open_contract_items_covered(&[], &active).is_empty());
    let done_item = ContractItem { id: "x".into(), done: true, head: String::new(), owner: String::new(), evidence: String::new(), human_approved: false, approval_card: false };
    assert!(all_open_contract_items_covered(&[done_item], &active).is_empty());
    // Legacy ids with separators still match as contiguous tokens.
    for (id, body) in [
        ("mr!1646", "working on MR!1646 now"),
        ("ci.green", "ci.green is green"),
        ("worker-merge", "`worker-merge` completed"),
        ("e2e/v2", "run e2e/v2"),
    ] {
        assert_eq!(
            all_open_contract_items_covered(&[item(id, "pending")], &task(1200, body)),
            vec![1200],
            "legacy id {} must match",
            id
        );
    }
    // CJK-adjacent keys and fullwidth punctuation parse like ASCII spacing.
    let cjk_item = item(
        "worker-merge",
        "完成contract_id=c1，environment=local，scope=worker-merge（本机）",
    );
    let cjk_task = task(
        1001,
        "contract_id=c1 environment=local scope=worker-merge reference_valid=true covers=worker-merge",
    );
    assert_eq!(all_open_contract_items_covered(&[cjk_item], &cjk_task), vec![1001]);
    // Fullwidth covers list splits into separate item ids.
    let fullwidth_covers = task(
        1001,
        "contract_id=c1 environment=local scope=other reference_valid=true covers=other，worker-merge",
    );
    let plain_item = item("worker-merge", "contract_id=c1 environment=local scope=worker-merge");
    assert_eq!(all_open_contract_items_covered(&[plain_item.clone()], &fullwidth_covers), vec![1001]);
    // Conflicting duplicate scalar declarations are malformed, even when a
    // later occurrence would have matched.
    let conflict_item = ContractItem {
        owner: "reference=#1099".into(),
        ..item(
            "worker-merge",
            "contract_id=c1 environment=local scope=worker-merge reference=#1001",
        )
    };
    assert!(all_open_contract_items_covered(
        &[conflict_item],
        &task(
            1001,
            "contract_id=c1 environment=local scope=worker-merge reference_valid=true reference=#1001 covers=worker-merge",
        ),
    )
    .is_empty());
    // Present-but-empty typed values are malformed and cannot fall back to prose.
    let empty_reference_item = item(
        "worker-merge",
        "contract_id=c1 environment=local scope=worker-merge reference=",
    );
    assert!(all_open_contract_items_covered(
        &[empty_reference_item],
        &task(
            1001,
            "contract_id=c1 environment=local scope=worker-merge reference_valid=true covers=worker-merge",
        ),
    )
    .is_empty());
    // A later falsey reference_valid invalidates an earlier truthy value.
    let multi_flag_task = task(
        1001,
        "contract_id=c1 environment=local scope=worker-merge reference_valid=true reference_valid=false covers=worker-merge",
    );
    assert!(all_open_contract_items_covered(&[plain_item], &multi_flag_task).is_empty());
    // Typed environment values compare by exact allowlist, not substring:
    // `no-prod-touch` must not alias `prod`.
    let prod_item = item(
        "worker-merge",
        "contract_id=c1 environment=prod scope=worker-merge",
    );
    let no_prod_task = task(
        1001,
        "contract_id=c1 environment=no-prod-touch scope=worker-merge reference_valid=true covers=worker-merge",
    );
    assert!(all_open_contract_items_covered(&[prod_item], &no_prod_task).is_empty());
    // A `#N` in the pipe-format head summary is not a legacy reference.
    let pipe_legacy = parse_contract_items(
        "```relay-contract\n- [ ] perf-gate (regression from #24413) — pending | owner: @gw | evidence: mr merged\n```\n",
    );
    assert_eq!(pipe_legacy.len(), 1);
    assert_eq!(pipe_legacy[0].id, "perf-gate");
    assert_eq!(pipe_legacy[0].evidence, "mr merged");
    assert_eq!(
        all_open_contract_items_covered(&pipe_legacy, &task(1200, "implement perf-gate")),
        vec![1200]
    );
    // Non-pipe and pipe-without-evidence head summaries keep `#N` out of
    // the legacy reference scan too.
    for line in [
        "- [ ] perf-gate (regression from #24413) — pending",
        "- [ ] perf-gate (regression from #24413) — pending | owner: @gw",
    ] {
        let parsed = parse_contract_items(&format!("```relay-contract\n{}\n```\n", line));
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "perf-gate");
        assert!(parsed[0].evidence.is_empty(), "head summary must not become evidence");
        assert_eq!(
            all_open_contract_items_covered(&parsed, &task(1200, "implement perf-gate")),
            vec![1200]
        );
    }
    // Present-but-empty `covers=` is malformed, not silently ignored.
    let empty_covers_task = task(1001, "contract_id=c1 environment=local scope=worker-merge reference_valid=true covers=");
    let typed_item = item("worker-merge", "contract_id=c1 environment=local scope=worker-merge");
    assert!(all_open_contract_items_covered(&[typed_item], &empty_covers_task).is_empty());
    // Literal template copies with placeholder item ids or covers never cover.
    let template_item = item("<item-id>", "environment=local");
    let template_task = task(1001, "environment=local covers=<item-id> reference_valid=true");
    assert!(all_open_contract_items_covered(&[template_item], &template_task).is_empty());
    let real_item = item("worker-merge", "environment=local");
    let placeholder_covers_task = task(1001, "environment=local covers=<item-id> reference_valid=true");
    assert!(all_open_contract_items_covered(&[real_item], &placeholder_covers_task).is_empty());
    // Reserved example tokens are placeholders too, never real metadata.
    let example_item = item("item-example", "contract_id=contract-example environment=local");
    let example_task = task(
        1001,
        "contract_id=contract-example environment=local scope=item-example reference_valid=true covers=item-example",
    );
    assert!(all_open_contract_items_covered(&[example_item], &example_task).is_empty());
    // ASCII commas terminate scalar values just like fullwidth punctuation.
    let ascii_comma_item = item(
        "worker-merge",
        "contract_id=c1,environment=local,scope=worker-merge,reference=#1001",
    );
    let ascii_comma_task = task(
        1001,
        "contract_id=c1 environment=local scope=worker-merge reference_valid=true reference=#1001 covers=worker-merge",
    );
    assert_eq!(
        all_open_contract_items_covered(&[ascii_comma_item], &ascii_comma_task),
        vec![1001]
    );
    // Coverage suppresses escalation only when open items are the sole obligation.
    assert!(coverage_suppression_eligible(2, None, None, &[1001]));
    assert!(!coverage_suppression_eligible(2, None, None, &[]));
    assert!(!coverage_suppression_eligible(0, None, None, &[1001]));
    assert!(!coverage_suppression_eligible(2, Some("next"), None, &[1001]));
    assert!(!coverage_suppression_eligible(2, None, Some("env gap"), &[1001]));
}

#[test]
fn feedback_ledger_records_and_reads_back_sanitized_item() {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = env::temp_dir().join(format!("relay-loop-feedback-{}-{}-{}", std::process::id(), nanos, 0));
    fs::create_dir_all(&dir).unwrap();
    let fb = FeedbackSpec {
        category: "protocol".into(),
        severity: "high".into(),
        title: "relay-feedback client must use the maintained ledger".into(),
        body: "The retired /v1/feedback route returns 404. Record structured feedback in the numbered ledger instead.".into(),
    };
    let (id, path) = record_feedback_ledger(dir.to_str().unwrap(), "opencode", &fb).expect("ledger record");
    assert_eq!(id, "0001");
    assert!(path.contains("0001-"));
    let content = fs::read_to_string(&path).expect("readback record");
    assert!(content.contains("id: \"0001\""));
    assert!(content.contains(&fb.title));
    assert!(content.contains(&fb.body));
    assert!(content.contains("- Source: opencode"));
    assert!(fs::read_to_string(dir.join("README.md")).unwrap().contains("[0001]"));
    let missing = record_feedback_ledger(dir.join("missing").to_str().unwrap(), "opencode", &fb);
    assert!(missing.is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn concurrency_is_clamped_to_the_supported_range() {
    let mut cfg = Config::default();
    apply_kv(&mut cfg, "concurrency", "0");
    assert_eq!(cfg.concurrency, 1);
    apply_kv(&mut cfg, "concurrency", "99");
    assert_eq!(cfg.concurrency, 16);
    apply_kv(&mut cfg, "slots", "4");
    assert_eq!(cfg.concurrency, 4);
    apply_kv(&mut cfg, "allow_dispatch", "false");
    assert!(!cfg.allow_dispatch);
}

#[test]
fn runner_in_path_checks_existing_binary() {
    assert!(runner_in_path("sh"));
    assert!(!runner_in_path("definitely-nonexistent-runner-xyz"));
}

#[test]
fn worktree_config_and_prompt_use_task_worktree() {
    let mut cfg = Config::default();
    apply_kv(&mut cfg, "worktree_repo", "/repo/base");
    apply_kv(&mut cfg, "worktree_base", "origin/main");
    apply_kv(&mut cfg, "worktree_root", "/tmp/tasks");
    apply_kv(&mut cfg, "tools_hint", "code-lint, mr-lint, nmem-lint");
    apply_kv(&mut cfg, "post_lint", "true");
    assert_eq!(cfg.worktree_repo, "/repo/base");
    assert_eq!(cfg.worktree_base, "origin/main");
    assert_eq!(cfg.worktree_root, "/tmp/tasks");
    assert!(cfg.post_lint);
    let wt = TaskWorktree {
        repo: "/repo/base".into(),
        path: "/tmp/tasks/task-99".into(),
        base_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        turn_start_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        target_ref: "origin/main".into(),
        reused: false,
    };
    let t = Task {
        id: 99, from: "lead".into(), kind: "task".into(), body: "fix bug".into(),
        reply_to: 0, depth: 0, chain: vec![], cancel: Arc::new(CancelHandle::new()),
    };
    let p = prompt_for(&cfg, &t, Some(&wt));
    assert!(p.contains("Task worktree: /tmp/tasks/task-99"), "{}", p);
    assert!(p.contains("0123456789ab"), "{}", p);
    assert!(p.contains("```relay-dispatch"), "allow_dispatch prompt should include self-orchestration hint: {}", p);
    assert!(p.contains("Harness tools for your role"), "{}", p);
    assert!(p.contains("@flowkit"), "{}", p);
    cfg.allow_dispatch = false;
    let p_no = prompt_for(&cfg, &t, None);
    assert!(!p_no.contains("```relay-dispatch"), "disabled dispatch must omit hint: {}", p_no);
}

#[test]
fn thread_root_resolution_binds_multi_hop_replies_to_same_session() {
    let mut cfg = Config::default();
    cfg.name = format!("troot-{}", std::process::id());
    cfg.session_dir = std::env::temp_dir()
        .join(format!("relay-troot-{}", std::process::id()))
        .to_string_lossy()
        .to_string();
    let _ = fs::remove_dir_all(&cfg.session_dir);
    assert_eq!(resolve_thread_root(&cfg, 100, 0), 100);
    assert_eq!(resolve_thread_root(&cfg, 105, 100), 100);
    assert_eq!(resolve_thread_root(&cfg, 112, 105), 100);
    assert_eq!(resolve_thread_root(&cfg, 200, 0), 200);
    let _ = fs::remove_dir_all(&cfg.session_dir);
}

#[test]
fn cancel_handle_kills_process_group_including_grandchildren_fast() {
    let cancel = Arc::new(CancelHandle::new());
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg("trap '' INT; sleep 30 & wait")
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            setpgid(0, 0);
            Ok(())
        });
    }
    let mut child = cmd.spawn().unwrap();
    let mut out = child.stdout.take().unwrap();
    cancel.set_pgid(child.id() as i32);
    thread::sleep(Duration::from_millis(50));

    let t0 = Instant::now();
    cancel.request_stop();
    // Wait for process exit and verify stdout pipe closes (grandchild dead too).
    let _ = child.wait();
    let mut buf = Vec::new();
    let _ = std::io::Read::read_to_end(&mut out, &mut buf);
    let elapsed = t0.elapsed();
    cancel.clear_pgid();
    assert!(
        elapsed < Duration::from_millis(1000),
        "process group stop took too long: {:?}",
        elapsed
    );
}

/// A harness that starts each tool shell with `setsid()` moves it out of the
/// runner's process group. `kill(-pgid)` then misses it, so a runaway tool
/// subprocess (e.g. `git log --all -S` on a large repo) survives the turn.
#[test]
fn escaped_setsid_tool_subprocess_is_killed_after_runner_exits() {
    let dir = std::env::temp_dir().join(format!("relay-loop-escape-{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let pidfile = dir.join("tool.pid");
    let cancel = Arc::new(CancelHandle::new());
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(format!("setsid sleep 60 & echo $! > {}; wait", pidfile.display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setpgid(0, 0) in the forked child is async-signal-safe and only
    // moves the child into its own group, mirroring build_command's pre_exec.
    unsafe {
        cmd.pre_exec(|| {
            setpgid(0, 0);
            Ok(())
        });
    }
    let mut child = cmd.spawn().unwrap();
    cancel.set_pgid(child.id() as i32);
    thread::sleep(Duration::from_millis(300));
    let tool_pid: i32 = fs::read_to_string(&pidfile)
        .expect("tool pid file")
        .trim()
        .parse()
        .expect("tool pid");
    cancel.note_descendants();
    // Turn-end cleanup, exactly as run_cli performs it.
    cancel.kill_group(SIGTERM);
    thread::sleep(Duration::from_millis(120));
    cancel.kill_group(SIGKILL);
    let _ = child.wait();
    thread::sleep(Duration::from_millis(120));
    let alive = pid_running(tool_pid);
    if alive {
        // SAFETY: best-effort cleanup of the tool pid the child reported.
        unsafe { kill(tool_pid, SIGKILL) };
    }
    let _ = fs::remove_dir_all(&dir);
    assert!(!alive, "setsid'd tool subprocess {} survived turn cleanup", tool_pid);
}

#[test]
fn codex_resume_places_model_option_before_session_id() {
    let mut cfg = Config::default();
    cfg.runner = "traex".into();
    cfg.runner_format = "codex-json".into();
    cfg.model = "DeepSeek-V4.1-Flash-1214".into();
    cfg.session_dir = "/tmp".into();
    let (cmd, stdin) = build_command(&cfg, "t4135", Some("01a289a4-0908"), "continue work");
    assert!(stdin.is_none());
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    let m_idx = args.iter().position(|a| a == "-m").expect("-m flag missing");
    let s_idx = args.iter().position(|a| a == "01a289a4-0908").expect("session id missing");
    assert_eq!(args[0], "exec");
    assert_eq!(args[1], "resume");
    assert_eq!(args[m_idx + 1], "DeepSeek-V4.1-Flash-1214");
    assert!(m_idx < s_idx, "model option must precede session id: {:?}", args);
    assert!(is_noise_stderr("2026-12-19T02:53:54Z ERROR codex_memories_write::phase2: model GPT-5.4 is unavailable"));
    assert!(is_transient_or_auth_error("Your Trae access token has expired and cannot be refreshed."));
}

#[test]
fn agy_json_command_skips_permissions_and_resumes_its_own_conversation() {
    let mut cfg = Config::default();
    cfg.runner = "/Users/bytedance/.local/bin/agy".into();
    cfg.runner_format = String::new();
    cfg.model = "gemini-4-neon-medium".into();
    cfg.session_dir = "/tmp".into();
    // A path runner is classified by its last component, not its whole name.
    assert_eq!(flavor(&cfg), Flavor::AgyJson);
    assert!(supports_resume(Flavor::AgyJson));

    let (cmd, stdin) = build_command(&cfg, "t10785", None, "do the thing");
    assert!(stdin.is_none());
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(args.iter().any(|a| a == "--dangerously-skip-permissions"), "{:?}", args);
    assert!(
        !args.iter().any(|a| a == "--conversation"),
        "the first turn must start a fresh conversation: {:?}",
        args
    );
    let fmt = args.iter().position(|a| a == "--output-format").expect("--output-format missing");
    assert_eq!(args[fmt + 1], "json");
    let mi = args.iter().position(|a| a == "--model").expect("--model missing");
    assert_eq!(args[mi + 1], "gemini-4-neon-medium");

    let (resumed, _) = build_command(&cfg, "t10785", Some("64707c57-fd48-4609"), "next turn");
    let rargs: Vec<String> = resumed.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    let ci = rargs.iter().position(|a| a == "--conversation").expect("resume flag missing");
    assert_eq!(rargs[ci + 1], "64707c57-fd48-4609");
    assert!(
        resumed.get_program().to_string_lossy().ends_with("/agy"),
        "runner path must stay intact: {:?}",
        resumed.get_program()
    );

    // An explicit `lines` format still wins over the basename heuristic.
    cfg.runner_format = "lines".into();
    assert_eq!(flavor(&cfg), Flavor::Lines);
}

#[test]
fn rate_limit_detection_and_backoff_work() {
    assert!(is_rate_limit_error("HTTP 429 Too Many Requests"));
    assert!(is_rate_limit_error("API rate_limit_exceeded, please retry after 42s"));
    assert!(is_rate_limit_error("Model capacity overloaded"));
    assert!(is_rate_limit_error("stream disconnected before completion: Per-minute request or token limit exceeded. Please reduce your request rate or token usage and try again later."));
    assert!(is_rate_limit_error("Trae chat error: stream error: code=4070"));
    assert!(!is_rate_limit_error("syntax error: unexpected token"));
    assert!(!is_rate_limit_error("Your access token has expired"));

    let partial_fail = RunResult {
        output: "I checked MR 3041".into(),
        succeeded: false, timed_out: false, cancelled: false, spawn_error: None,
        error_detail: "Per-minute request or token limit exceeded".into(),
        stderr_tail: String::new(), trace_tail: String::new(),
    };
    let rjson = report_json("flowkit", &partial_fail, &[]);
    assert!(rjson.contains("\"status\":\"error\""), "must not report ok on failed run: {}", rjson);
    assert!(rjson.contains("failed (partial output)"), "{}", rjson);
    assert!(rjson.contains("I checked MR 3041"), "{}", rjson);

    let mut pcfg = Config::default();
    pcfg.name = "flowkit".into();
    pcfg.reply_to = "#byte-devops".into();
    pcfg.tools_hint = "code-lint, mr-lint".into();
    let ptask = Task {
        id: 99, from: "lead".into(), kind: "task".into(), body: "continue".into(),
        reply_to: 1, depth: 0, chain: vec![], cancel: Arc::new(CancelHandle::new()),
    };
    let full_p = prompt_for_mode(&pcfg, &ptask, None, false);
    let res_p = prompt_for_mode(&pcfg, &ptask, None, true);
    assert!(full_p.contains("Harness tools for your role"), "first turn carries tools");
    assert!(!res_p.contains("Harness tools for your role"), "resumed turn skips static boilerplate: {}", res_p);
    assert!(res_p.len() < full_p.len(), "resumed prompt must be smaller than first turn");

    assert_eq!(parse_retry_after_secs("Retry-After: 45"), Some(45));
    assert_eq!(parse_retry_after_secs("please retry after 12s"), Some(12));
    assert_eq!(parse_retry_after_secs("try again in 90 seconds"), Some(90));
    assert_eq!(parse_retry_after_secs("no hint here"), None);

    let w0 = rate_limit_backoff_secs(0, "429", 300, 1);
    let w1 = rate_limit_backoff_secs(1, "429", 300, 1);
    let w4 = rate_limit_backoff_secs(4, "429", 300, 1);
    assert!((30..=35).contains(&w0), "w0={}", w0);
    assert!((60..=70).contains(&w1), "w1={}", w1);
    assert_eq!(w4, 300, "backoff must cap at max_wait_secs");
    let w_ra = rate_limit_backoff_secs(0, "retry after 75s", 300, 0);
    assert!((75..=86).contains(&w_ra), "w_ra={}", w_ra);

    let mut cfg = Config::default();
    apply_kv(&mut cfg, "rate_limit_retries", "4");
    apply_kv(&mut cfg, "rate_limit_max_wait", "180");
    assert_eq!(cfg.rate_limit_retries, 4);
    assert_eq!(cfg.rate_limit_max_wait_secs, 180);
}

#[test]
fn execution_gate_and_sota_escalation_enforce_tla_invariants() {
    let mut cfg = Config::default();
    cfg.name = "fd".into();
    apply_kv(&mut cfg, "agent_tier", "standard");
    apply_kv(&mut cfg, "max_gate_retries", "2");
    apply_kv(&mut cfg, "escalation_agent", "@sota");
    apply_kv(&mut cfg, "join_timeout", "300");
    assert_eq!(cfg.agent_tier, "standard");
    assert_eq!(cfg.max_gate_retries, 2);
    assert_eq!(cfg.escalation_agent, "sota");
    assert_eq!(cfg.join_timeout_secs, 300);

    let empty_ok = RunResult {
        output: "   ".into(), succeeded: true, timed_out: false, cancelled: false,
        spawn_error: None, error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new(),
    };
    let v = evaluate_execution_gate(&cfg, None, &empty_ok);
    assert!(!v.passed, "invNoUnverifiedOk: empty output must fail execution gate");

    let failed = RunResult {
        output: "partial".into(), succeeded: false, timed_out: false, cancelled: false,
        spawn_error: None, error_detail: "execution gate failed".into(), stderr_tail: String::new(), trace_tail: String::new(),
    };
    let task = Task {
        id: 500, from: "lead".into(), kind: "task".into(), body: "fix bug".into(),
        reply_to: 500, depth: 0, chain: vec![], cancel: Arc::new(CancelHandle::new()),
    };
    assert_eq!(escalation_target(&cfg, &task, &["fd".into()], &failed, false), Some("sota".into()));
    // Incomplete report (successor != none) with zero dispatches must also trigger SOTA review.
    let ok_incomplete = RunResult {
        output: "blocked\nsuccessor_id: next-step".into(), succeeded: true, timed_out: false, cancelled: false,
        spawn_error: None, error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new(),
    };
    assert_eq!(escalation_target(&cfg, &task, &["fd".into()], &ok_incomplete, true), Some("sota".into()));
    assert_eq!(escalation_target(&cfg, &task, &["fd".into()], &ok_incomplete, false), None);
    // #11208 regression: failure at leaf depth == max_dispatch_depth with SOTA already in chain
    // MUST still escalate to SOTA for final arbitration (using reserved +1 hop).
    let leaf_task = Task {
        id: 11173, from: "opencode".into(), kind: "msg".into(), body: "verify".into(),
        reply_to: 11172, depth: cfg.max_dispatch_depth as i32, chain: vec!["sota".into(), "opencode".into()],
        cancel: Arc::new(CancelHandle::new()),
    };
    assert_eq!(escalation_target(&cfg, &leaf_task, &["sota".into(), "opencode".into(), "fd".into()], &failed, false), Some("sota".into()));
    // invNoSelfOrSotaEscalation: SOTA tier or review tasks never re-escalate; depth > esc_cap stops.
    let mut sota_cfg = cfg.clone();
    sota_cfg.agent_tier = "sota".into();
    assert_eq!(escalation_target(&sota_cfg, &task, &["fd".into()], &failed, true), None);
    let review_task = Task { kind: "review".into(), ..task.clone() };
    assert_eq!(escalation_target(&cfg, &review_task, &["fd".into()], &failed, true), None);
    let too_deep = Task { depth: 8, ..task.clone() };
    assert_eq!(escalation_target(&cfg, &too_deep, &["fd".into()], &failed, true), None);

    let primary = "## Baton E2E Acceptance Matrix\n\nAll 12 query-selection-cache cases matched TLA+ invariants.";
    let repair = "Both gate failures are fixed.";
    let merged = merge_gate_repair_output(primary, repair);
    assert!(merged.contains("Baton E2E Acceptance Matrix"), "{}", merged);
    assert!(merged.contains("**Gate repair:** Both gate failures are fixed."), "{}", merged);

    assert!(lint_report_style("好的，我已完成修复。").is_some());
    assert!(lint_report_style("Done.\n\n如有任何问题随时告诉我。").is_some());
    assert!(lint_report_style("Happy to help! Here is the fix.").is_some());
    assert!(lint_report_style("已完成 MR !1644 合并，单测 71/71 通过。").is_none());
    assert!(lint_chart_specs("```relay-chart\n{\"type\":\"bar\",\"labels\":[\"CPU 峰值\",\"RSS 峰值 GiB\"],\"series\":[]}\n```").is_some());
    assert!(lint_chart_specs("```relay-chart\n{\"type\":\"bar\",\"labels\":[\"CPU 均值\",\"CPU 峰值\"],\"series\":[]}\n```").is_none());

    let mut pf_cfg = Config::default();
    pf_cfg.tools_hint = "nonexistent-fake-lint, md-lint".into();
    let miss = preflight_missing_tools(&pf_cfg);
    assert!(miss.iter().any(|m| m == "nonexistent-fake-lint"), "must flag missing lint binary: {:?}", miss);
}

/// Replay of report #39149 (se, 2026-12-24). One open contract item
/// (`release-artifact-abi-gate`, env scm) bound by a structured
/// `relay-blocker` must suppress L1 review; the same report without the
/// blocker must still escalate. The stale d2 loops were built before this
/// gate, which is why #39153 escalated a report that was already blocked.
#[test]
fn report_39149_item_bound_human_blocker_suppresses_l1() {
    let report = "Release-artifact ABI gate stays open.\n\n\
        successor_id: none\n\n\
        ```relay-contract\n\
        - [ ] release-artifact-abi-gate (contract_id=release-artifact environment=scm scope=release-artifact-abi-gate) — candidate identity and one SCM 92943 build/publish approval are the operator's to give\n\
        ```\n\n\
        ```relay-blocker\n\
        kind: human-authorization\n\
        target: item:release-artifact-abi-gate\n\
        owner: operator\n\
        reason: candidate identity confirmation and one SCM 92943 build/publish approval need operator authorization\n\
        ```\n";
    let blocked = RunResult {
        output: report.into(), succeeded: true, timed_out: false, cancelled: false,
        spawn_error: None, error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new(),
    };
    let items = parse_contract_items(&blocked.output);
    assert_eq!(items.len(), 1, "one contract item expected: {:?}", items);
    assert_eq!(items[0].id, "release-artifact-abi-gate");
    assert!(!items[0].done);
    assert!(items[0].human_approved, "item-bound blocker must mark the item human-approved");
    assert!(
        is_human_auth_blocked_only(None, &items, None, &blocked),
        "item-bound human-authorization blocker must not escalate to L1"
    );

    // Regression control: without the blocker the same report must escalate,
    // which is the behaviour the pre-`relay-blocker` d2 loops still had.
    let unblocked = RunResult {
        output: report.replace("```relay-blocker", "```text"),
        ..blocked.clone()
    };
    let unblocked_items = parse_contract_items(&unblocked.output);
    assert!(!unblocked_items[0].human_approved);
    assert!(
        !is_human_auth_blocked_only(None, &unblocked_items, None, &unblocked),
        "an unbound open item must still escalate"
    );
}

#[test]
fn fanout_join_barrier_holds_until_all_settle_and_ignores_late_callbacks() {
    assert_eq!(parse_callback_subtask_id("Delegated subtask #10901 finished (report #10905, status=ok)"), Some(10901));
    assert_eq!(parse_callback_subtask_id("@gpt Delegated subtask #11045 finished (report #11067, status=ok) by opencode."), Some(11045));
    assert_eq!(parse_callback_subtask_id("normal message"), None);
    assert!(should_trigger_for_mentions("gpt", "Delegated subtask #11045 finished (report #11067, status=ok) by @opencode.", 2));

    let mut jb = JoinBarrier::default();
    jb.register_fanout(100, &[201, 202], 100, 1, vec!["flowkit".into()]);
    assert_eq!(
        jb.ingest_callback(201, "se", "Delegated subtask #201 finished"),
        JoinAction::Hold { settled: 1, expected: 2 }
    );
    match jb.ingest_callback(202, "fd", "Delegated subtask #202 finished") {
        JoinAction::Release { combined_body, reply_to, .. } => {
            assert_eq!(reply_to, 100);
            assert!(combined_body.contains("#201 (@se)"));
            assert!(combined_body.contains("#202 (@fd)"));
        }
        other => panic!("expected Release, got {:?}", other),
    }
    // invAtMostOnceWake: duplicate/late callback after release is ignored.
    assert_eq!(jb.ingest_callback(201, "se", "late dup"), JoinAction::IgnoreLate);

    // invTimeoutWakesOnce: timeout releases partial progress once, then ignores late child.
    let mut jb2 = JoinBarrier::default();
    jb2.register_fanout(300, &[401, 402], 300, 1, vec!["flowkit".into()]);
    // Activity-aware renewal: active child heartbeat renews idle window so long builds don't time out early.
    let active_set: std::collections::HashSet<i64> = [401].into_iter().collect();
    jb2.touch_active_children(&active_set);
    assert!(jb2.collect_timed_out(Duration::from_secs(60), Duration::from_secs(7200)).is_empty());
    let timed = jb2.collect_timed_out(Duration::from_secs(0), Duration::from_secs(7200));
    assert_eq!(timed.len(), 1);
    assert!(timed[0].1.contains("timed out"));
    assert_eq!(jb2.ingest_callback(401, "se", "late"), JoinAction::IgnoreLate);
}

#[test]
fn codex_cli_and_pi_cli_pass_thinking_and_headless_flags() {
    let mut ccfg = Config::default();
    ccfg.name = "gpt".into();
    ccfg.runner = "codex".into();
    ccfg.runner_format = "codex-json".into();
    ccfg.model = "gpt-6.2-sol".into();
    apply_kv(&mut ccfg, "thinking", "high");
    let (cmd, _) = build_command(&ccfg, "t1", None, "hello");
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(args.iter().any(|a| a == "--dangerously-bypass-approvals-and-sandbox"), "{:?}", args);
    assert!(!args.iter().any(|a| a == "-y"), "real codex must not receive -y: {:?}", args);
    assert!(args.windows(2).any(|w| w[0] == "-c" && w[1] == "model_reasoning_effort=high"), "{:?}", args);
    assert!(args.windows(2).any(|w| w[0] == "-m" && w[1] == "gpt-6.2-sol"), "{:?}", args);

    let mut pcfg = Config::default();
    pcfg.name = "opencode".into();
    pcfg.runner = "pi".into();
    pcfg.runner_format = "pi-json".into();
    pcfg.model = "opencode-go/deepseek-v4.1-flash".into();
    apply_kv(&mut pcfg, "thinking", "high");
    let (pcmd, _) = build_command(&pcfg, "t2", None, "hello");
    let pargs: Vec<String> = pcmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(pargs.windows(2).any(|w| w[0] == "--thinking" && w[1] == "high"), "{:?}", pargs);
    assert!(pargs.windows(2).any(|w| w[0] == "--model" && w[1] == "opencode-go/deepseek-v4.1-flash"), "{:?}", pargs);
}

#[test]
fn relay_wait_and_multi_server_failover_parse_cleanly() {
    let out = "CI is still running.\n```relay-wait\ncheck: curl -sf http://ci/status\ninterval: 20\ntimeout: 900\nresume: Verify green CI and merge\n```\n";
    let w = parse_wait_spec(out).expect("should parse relay-wait");
    assert_eq!(w.check, "curl -sf http://ci/status");
    assert_eq!(w.interval_secs, 20);
    assert_eq!(w.timeout_secs, 900);
    assert_eq!(w.resume, "Verify green CI and merge");

    let timer = parse_wait_spec("```relay-wait\nafter: 120\nresume: Check seed lag\n```").expect("should parse timer");
    assert!(timer.check.is_empty());
    assert_eq!(timer.after_secs, 120);
    assert!(parse_wait_spec("no wait block here").is_none());

    assert_eq!(
        parse_server_urls("https://n1:8791/team/, https://n2:8791/team , https://n3:8791/team"),
        vec!["https://n1:8791/team", "https://n2:8791/team", "https://n3:8791/team"]
    );
    assert_eq!(poll_backoff_secs(1), 1);
    assert_eq!(poll_backoff_secs(2), 2);
    assert_eq!(poll_backoff_secs(3), 4);
    assert_eq!(poll_backoff_secs(4), 8);
    assert_eq!(poll_backoff_secs(9), 10);
}

fn wait_test_cfg(name: &str) -> (Config, Logger, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!(
        "relay-loop-wait-{}-{}.log",
        name,
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut cfg = Config::default();
    cfg.log_file = Some(path.to_string_lossy().into_owned());
    let log = Logger::new(&cfg.log_file);
    (cfg, log, path)
}

fn wait_test_result(output: &str, succeeded: bool, cancelled: bool) -> RunResult {
    RunResult {
        output: output.to_string(),
        succeeded,
        timed_out: false,
        cancelled,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    }
}

fn stop_wait_watcher(
    active_watchers: &Arc<AtomicUsize>,
    cancels: &Arc<Mutex<std::collections::HashMap<i64, Arc<CancelHandle>>>>,
    task_id: i64,
) {
    if let Some(cancel) = cancels.lock().unwrap().get(&task_id).cloned() {
        cancel.request_stop();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while active_watchers.load(Ordering::SeqCst) != 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        active_watchers.load(Ordering::SeqCst),
        0,
        "watcher thread did not stop"
    );
    assert!(cancels.lock().unwrap().is_empty(), "cancel handle leaked");
}

#[test]
fn closure_gate_retry_valid_wait_registers_one_watcher_and_suppresses_escalation() {
    let (cfg, mut log, log_path) = wait_test_cfg("retry-valid-wait");
    let watchers = Arc::new(AtomicUsize::new(0));
    let cancels = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let server_idx = Arc::new(AtomicUsize::new(0));
    let mut notes = Vec::new();
    let output = "Waiting for CI.\n```relay-wait\nafter: 30\nresume: Verify CI and continue\n```\n";
    let gate_res = wait_test_result(output, true, false);
    let consumed = consume_closure_gate_output(
        &gate_res,
        &cfg,
        7001,
        7001,
        1,
        "flowkit".into(),
        std::env::temp_dir().to_string_lossy().into_owned(),
        &watchers,
        &cancels,
        &server_idx,
        &mut log,
        &mut notes,
    );
    assert!(consumed.wait_registered, "valid wait-only retry must register a watcher");
    assert!(consumed.dispatches.is_empty());
    assert!(!consumed.cancelled);
    assert_eq!(watchers.load(Ordering::SeqCst), 1);
    assert!(cancels.lock().unwrap().contains_key(&7001));
    assert!(closure_gate_suppresses_escalation(
        0,
        consumed.wait_registered,
        consumed.cancelled
    ));
    assert!(notes.iter().any(|n| n.contains("async wait scheduled")));
    assert!(notes.iter().any(|n| n == "sota_closure_gate: recovered wait"));
    stop_wait_watcher(&watchers, &cancels, 7001);
    let _ = fs::remove_file(log_path);
}

#[test]
fn closure_gate_retry_invalid_wait_registers_none_and_keeps_escalation() {
    let (cfg, mut log, log_path) = wait_test_cfg("retry-invalid-wait");
    let watchers = Arc::new(AtomicUsize::new(0));
    let cancels = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let server_idx = Arc::new(AtomicUsize::new(0));
    let mut notes = Vec::new();
    let output = "```relay-wait\nresume: no check or after value\n```\n";
    let gate_res = wait_test_result(output, true, false);
    let consumed = consume_closure_gate_output(
        &gate_res,
        &cfg,
        7002,
        7002,
        1,
        "flowkit".into(),
        std::env::temp_dir().to_string_lossy().into_owned(),
        &watchers,
        &cancels,
        &server_idx,
        &mut log,
        &mut notes,
    );
    assert!(!consumed.wait_registered);
    assert!(!consumed.cancelled);
    assert_eq!(watchers.load(Ordering::SeqCst), 0);
    assert!(cancels.lock().unwrap().is_empty());
    assert!(!closure_gate_suppresses_escalation(
        0,
        consumed.wait_registered,
        consumed.cancelled
    ));
    let _ = fs::remove_file(log_path);
}

#[test]
fn closure_gate_retry_cancelled_output_registers_none_and_suppresses_escalation() {
    let (cfg, mut log, log_path) = wait_test_cfg("retry-cancelled");
    let watchers = Arc::new(AtomicUsize::new(0));
    let cancels = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let server_idx = Arc::new(AtomicUsize::new(0));
    let mut notes = Vec::new();
    let output = "```relay-wait\nafter: 30\nresume: continue\n```\n```relay-dispatch\nto: @se\nkind: task\n\nDo work\n```\n";
    let gate_res = wait_test_result(output, true, true);
    let consumed = consume_closure_gate_output(
        &gate_res,
        &cfg,
        7003,
        7003,
        1,
        "flowkit".into(),
        std::env::temp_dir().to_string_lossy().into_owned(),
        &watchers,
        &cancels,
        &server_idx,
        &mut log,
        &mut notes,
    );
    assert!(consumed.cancelled);
    assert!(!consumed.wait_registered);
    assert!(consumed.dispatches.is_empty(), "cancelled retry must not send dispatches");
    assert_eq!(watchers.load(Ordering::SeqCst), 0);
    assert!(cancels.lock().unwrap().is_empty());
    assert!(closure_gate_suppresses_escalation(
        0,
        consumed.wait_registered,
        consumed.cancelled
    ));
    let _ = fs::remove_file(log_path);
}

#[test]
fn closure_gate_retry_dispatch_only_still_dispatches_and_suppresses_escalation() {
    let (cfg, mut log, log_path) = wait_test_cfg("retry-dispatch-only");
    let watchers = Arc::new(AtomicUsize::new(0));
    let cancels = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let server_idx = Arc::new(AtomicUsize::new(0));
    let mut notes = Vec::new();
    let output = "```relay-dispatch\nto: @se\nkind: task\n\nRun the regression\n```\n";
    let gate_res = wait_test_result(output, true, false);
    let consumed = consume_closure_gate_output(
        &gate_res,
        &cfg,
        7004,
        7004,
        1,
        "flowkit".into(),
        std::env::temp_dir().to_string_lossy().into_owned(),
        &watchers,
        &cancels,
        &server_idx,
        &mut log,
        &mut notes,
    );
    assert_eq!(consumed.dispatches.len(), 1);
    assert_eq!(consumed.dispatches[0].to, "@se");
    assert!(!consumed.wait_registered);
    assert!(!consumed.cancelled);
    assert_eq!(watchers.load(Ordering::SeqCst), 0);
    assert!(cancels.lock().unwrap().is_empty());
    assert!(closure_gate_suppresses_escalation(
        consumed.dispatches.len(),
        consumed.wait_registered,
        consumed.cancelled
    ));
    let _ = fs::remove_file(log_path);
}

#[test]
fn closure_gate_retry_wait_and_dispatch_consumes_both() {
    let (cfg, mut log, log_path) = wait_test_cfg("retry-wait-and-dispatch");
    let watchers = Arc::new(AtomicUsize::new(0));
    let cancels = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let server_idx = Arc::new(AtomicUsize::new(0));
    let mut notes = Vec::new();
    let output = "```relay-wait\nafter: 30\nresume: continue\n```\n```relay-dispatch\nto: @se\nkind: task\n\nRun the regression\n```\n";
    let gate_res = wait_test_result(output, true, false);
    let consumed = consume_closure_gate_output(
        &gate_res,
        &cfg,
        7005,
        7005,
        1,
        "flowkit".into(),
        std::env::temp_dir().to_string_lossy().into_owned(),
        &watchers,
        &cancels,
        &server_idx,
        &mut log,
        &mut notes,
    );
    assert_eq!(consumed.dispatches.len(), 1);
    assert!(consumed.wait_registered);
    assert_eq!(watchers.load(Ordering::SeqCst), 1);
    assert!(cancels.lock().unwrap().contains_key(&7005));
    assert!(closure_gate_suppresses_escalation(
        consumed.dispatches.len(),
        consumed.wait_registered,
        consumed.cancelled
    ));
    stop_wait_watcher(&watchers, &cancels, 7005);
    let _ = fs::remove_file(log_path);
}

#[test]
fn closure_gate_escalation_suppression_requires_sent_dispatch_wait_or_cancel() {
    assert!(!closure_gate_suppresses_escalation(0, false, false));
    assert!(closure_gate_suppresses_escalation(1, false, false));
    assert!(closure_gate_suppresses_escalation(0, true, false));
    assert!(closure_gate_suppresses_escalation(0, false, true));
}

#[test]
fn normal_wait_path_registers_one_watcher() {
    let (cfg, mut log, log_path) = wait_test_cfg("normal-valid-wait");
    let watchers = Arc::new(AtomicUsize::new(0));
    let cancels = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let server_idx = Arc::new(AtomicUsize::new(0));
    let mut notes = Vec::new();
    let output = "```relay-wait\nafter: 30\nresume: continue\n```\n";
    let registered = schedule_relay_wait(
        output,
        false,
        &cfg,
        7006,
        7006,
        1,
        "flowkit".into(),
        std::env::temp_dir().to_string_lossy().into_owned(),
        &watchers,
        &cancels,
        &server_idx,
        &mut log,
        &mut notes,
    );
    assert!(registered);
    assert_eq!(watchers.load(Ordering::SeqCst), 1);
    assert!(cancels.lock().unwrap().contains_key(&7006));
    stop_wait_watcher(&watchers, &cancels, 7006);
    let _ = fs::remove_file(log_path);
}

#[test]
fn normal_invalid_or_cancelled_wait_registers_none() {
    let (cfg, mut log, log_path) = wait_test_cfg("normal-invalid-cancelled");
    let watchers = Arc::new(AtomicUsize::new(0));
    let cancels = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let server_idx = Arc::new(AtomicUsize::new(0));
    let mut notes = Vec::new();
    let workdir = std::env::temp_dir().to_string_lossy().into_owned();
    let invalid = schedule_relay_wait(
        "```relay-wait\nresume: missing check and after\n```\n",
        false,
        &cfg,
        7007,
        7007,
        1,
        "flowkit".into(),
        workdir.clone(),
        &watchers,
        &cancels,
        &server_idx,
        &mut log,
        &mut notes,
    );
    assert!(!invalid);
    assert_eq!(watchers.load(Ordering::SeqCst), 0);
    assert!(cancels.lock().unwrap().is_empty());
    let cancelled = schedule_relay_wait(
        "```relay-wait\nafter: 30\nresume: continue\n```\n",
        true,
        &cfg,
        7008,
        7008,
        1,
        "flowkit".into(),
        workdir,
        &watchers,
        &cancels,
        &server_idx,
        &mut log,
        &mut notes,
    );
    assert!(!cancelled);
    assert_eq!(watchers.load(Ordering::SeqCst), 0);
    assert!(cancels.lock().unwrap().is_empty());
    let _ = fs::remove_file(log_path);
}

#[test]
fn relay_contract_and_tiered_l1_l2_review_routing_work() {
    let md = "Summary\n```relay-contract\n- [x] local_e2e | owner: @flowkit | evidence: 8/8 gates\n- [ ] mr_ci_green | owner: @flowkit | evidence: pending MR !1646\n```\n";
    let items = parse_contract_items(md);
    assert_eq!(items.len(), 2);
    assert!(items[0].done);
    assert!(!items[1].done);
    assert_eq!(items[1].id, "mr_ci_green");
    assert_eq!(contract_summary_note(&items), Some("contract: 1/2 closed (open: mr_ci_green)".into()));

    let mut cfg = Config::default();
    cfg.name = "flowkit".into();
    cfg.agent_tier = "standard".into();
    cfg.l1_review_agent = "opencode".into();
    cfg.escalation_agent = "gpt".into();
    let t = Task {
        id: 12000, from: "lead".into(), kind: "task".into(), body: "ship".into(),
        reply_to: 0, depth: 1, chain: vec!["flowkit".into()], cancel: Arc::new(CancelHandle::new()),
    };
    let gate_fail = RunResult {
        succeeded: false, timed_out: false, cancelled: false, output: String::new(),
        trace_tail: String::new(), spawn_error: None,
        error_detail: "execution gate failed: lint".into(), stderr_tail: String::new(),
    };
    // Mechanical gate failure -> L1 (@opencode) first when configured
    assert_eq!(escalation_target(&cfg, &t, &["flowkit".into()], &gate_fail, false), Some("opencode".into()));
    // Once L1 already tried -> escalate to L2 SOTA (@gpt)
    assert_eq!(escalation_target(&cfg, &t, &["flowkit".into(), "opencode".into()], &gate_fail, false), Some("gpt".into()));
    // Simple single-item incomplete or transient timeout -> L1 fast reviewer (@opencode) to save SOTA tokens
    let ok_incomplete = RunResult {
        succeeded: true, timed_out: false, cancelled: false, output: String::new(),
        trace_tail: String::new(), spawn_error: None,
        error_detail: String::new(), stderr_tail: String::new(),
    };
    assert_eq!(escalation_target_tiered(&cfg, &t, &["flowkit".into()], &ok_incomplete, true, 1, false), Some("opencode".into()));
    // Multi-item open contract (>=2) or env_scope_gap -> bypass L1 directly to L2 SOTA (@gpt)
    assert_eq!(escalation_target_tiered(&cfg, &t, &["flowkit".into()], &ok_incomplete, true, 2, false), Some("gpt".into()));
    assert_eq!(escalation_target_tiered(&cfg, &t, &["flowkit".into()], &ok_incomplete, true, 1, true), Some("gpt".into()));
    // Deep stuck chain (depth >= 3) -> bypass L1 directly to L2 SOTA (@gpt)
    let deep_t = Task { depth: 3, ..t.clone() };
    assert_eq!(escalation_target_tiered(&cfg, &deep_t, &["flowkit".into()], &ok_incomplete, true, 1, false), Some("gpt".into()));
    // Routine single timeout at depth <= 2 -> L1 (@opencode) first, L2 (@gpt) if L1 already tried
    let timed = RunResult {
        succeeded: false, timed_out: true, cancelled: false, output: String::new(),
        trace_tail: String::new(), spawn_error: None,
        error_detail: "turn timed out".into(), stderr_tail: String::new(),
    };
    assert_eq!(escalation_target_tiered(&cfg, &t, &["flowkit".into()], &timed, false, 0, false), Some("opencode".into()));
    assert_eq!(escalation_target_tiered(&cfg, &t, &["flowkit".into(), "opencode".into()], &timed, false, 0, false), Some("gpt".into()));
}

#[test]
fn join_barrier_persists_across_drain_restarts() {
    let p = format!("/tmp/relay_jb_test_{}.tsv", std::process::id());
    let _ = fs::remove_file(&p);
    {
        let mut jb = JoinBarrier::load_persistent(p.clone());
        jb.register_fanout(500, &[601, 602], 500, 1, vec!["gpt".into()]);
        assert_eq!(
            jb.ingest_callback(601, "fd", "subtask 601 done"),
            JoinAction::Hold { settled: 1, expected: 2 }
        );
    }
    // Simulated process restart: reloaded barrier still holds 1/2 settled and releases cleanly on #602.
    let mut jb2 = JoinBarrier::load_persistent(p.clone());
    match jb2.ingest_callback(602, "se", "subtask 602 done") {
        JoinAction::Release { combined_body, reply_to, .. } => {
            assert_eq!(reply_to, 500);
            assert!(combined_body.contains("#601 (@fd)"));
            assert!(combined_body.contains("#602 (@se)"));
        }
        other => panic!("expected Release after restart, got {:?}", other),
    }
    let _ = fs::remove_file(&p);
    assert!(is_lease_renewed(1));
    assert!(!is_lease_renewed(0));
    assert!(!is_lease_renewed(-1));
    let mut active_threads = std::collections::HashMap::new();
    active_threads.insert(13089, 10725);
    assert!(has_active_thread_session(&active_threads, 10725));
    assert!(!has_active_thread_session(&active_threads, 4135));

    // First-principles invariant: LeaseKeeper self-fence != operator stop -> SOTA Guard MUST fire
    let ch = CancelHandle::new();
    assert!(!ch.is_fenced() && !ch.is_requested());
    ch.request_fence();
    assert!(ch.is_fenced() && ch.is_requested());
    let mut esc_cfg = Config::default();
    esc_cfg.name = "fd".into();
    esc_cfg.agent_tier = "standard".into();
    esc_cfg.escalation_agent = "gpt".into();
    let esc_task = Task {
        id: 13091, from: "lead".into(), kind: "task".into(), body: "run e2e".into(),
        reply_to: 10777, depth: 0, chain: vec![], cancel: Arc::new(CancelHandle::new()),
    };
    let fenced_res = RunResult {
        succeeded: false, timed_out: false, cancelled: false, output: String::new(),
        trace_tail: String::new(), spawn_error: None,
        error_detail: "lease renewal lost (self-fenced)".into(), stderr_tail: String::new(),
    };
    assert_eq!(escalation_target(&esc_cfg, &esc_task, &["fd".into()], &fenced_res, false), Some("gpt".into()));
    let op_stop_res = RunResult { cancelled: true, ..fenced_res };
    assert_eq!(escalation_target(&esc_cfg, &esc_task, &["fd".into()], &op_stop_res, false), None);

    // Callback coalescing invariant test (mirrors web/spec/callback_coalesce.ts)
    let batch = vec![
        PolledMsg { id: 15301, from: "fd".into(), kind: "msg".into(), body: "@gpt Delegated subtask #13432 finished (report #15300, status=ok)".into(), reply_to: 10777, depth: 1, chain: vec![], absorbed_ids: vec![], recipients: Vec::new() },
        PolledMsg { id: 15305, from: "velox".into(), kind: "msg".into(), body: "@gpt Delegated subtask #13395 finished (report #15304, status=ok)".into(), reply_to: 10777, depth: 1, chain: vec![], absorbed_ids: vec![], recipients: Vec::new() },
        PolledMsg { id: 15309, from: "gw".into(), kind: "msg".into(), body: "@gpt Delegated subtask #13409 finished (report #15308, status=ok)".into(), reply_to: 10725, depth: 1, chain: vec![], absorbed_ids: vec![], recipients: Vec::new() },
        PolledMsg { id: 15343, from: "lead".into(), kind: "task".into(), body: "@gpt follow up daily CI".into(), reply_to: 10777, depth: 0, chain: vec![], absorbed_ids: vec![], recipients: Vec::new() },
    ];
    let coalesced = coalesce_same_thread_callbacks(batch, "gpt", |_id, rep| rep);
    assert_eq!(coalesced.len(), 3, "same-thread callbacks #15301+#15305 must coalesce into 1; other thread & regular task stay separate");
    assert_eq!(coalesced[0].id, 15301);
    assert_eq!(coalesced[0].absorbed_ids, vec![15305]);
    assert!(coalesced[0].body.contains("#13432") && coalesced[0].body.contains("#13395"));
    assert_eq!(coalesced[1].id, 15309);
    assert!(coalesced[1].absorbed_ids.is_empty());
    assert_eq!(coalesced[2].id, 15343);
    assert_eq!(extract_forwarded_report_ids(&coalesced[0].body), vec![15300, 15304]);

    // Thread lead directive extraction invariant: keeps all human directives, skips control & worker msgs
    let sample_thread = r#"{"root":10725,"messages":[{"id":10725,"from":"lead","kind":"task","body":"Root req"},{"id":10800,"from":"flowkit","kind":"report","body":"worker report"},{"id":10966,"from":"lead","kind":"task","body":"忽略旧版本节点，cube ddl 暂缓"},{"id":11019,"from":"lead","kind":"control","body":"stop 10966"},{"id":14846,"from":"se","kind":"task","body":"current"}]}"#;
    let dirs = parse_thread_lead_directives(sample_thread, 14846);
    assert_eq!(dirs.len(), 2);
    assert_eq!(dirs[0], (10725, "Root req".into()));
    assert_eq!(dirs[1], (10966, "忽略旧版本节点，cube ddl 暂缓".into()));

    // #15710 / #15434 regression: human-auth-only open items preserve incomplete without auto-escalation
    let ok_res = RunResult {
        succeeded: true, timed_out: false, cancelled: false, output: String::new(),
        trace_tail: String::new(), spawn_error: None, error_detail: String::new(), stderr_tail: String::new(),
    };
    let auth_only_items = parse_contract_items(
        "```relay-contract\n- [x] audit — done\n- [ ] operator-authorization-final-sha-replay — 等待操作员授权\n```"
    );
    let successor_blocker = "```relay-blocker\nkind: human-authorization\ntarget: successor\nowner: operator\nreason: release stop\n```\n";
    let item_blocker = "```relay-blocker\nkind: human-authorization\ntarget: item:operator-authorization-final-sha-replay\nowner: operator\nreason: authorize rerun\n```\n";
    let ok_with_blockers = RunResult { output: format!("{}{}", successor_blocker, item_blocker), ..ok_res.clone() };
    assert!(is_human_auth_blocked_only(Some("#13424（操作员授权后才可重跑）"), &auth_only_items, None, &ok_with_blockers));
    // Prose wording alone is not a blocker -> MUST still escalate (#18875)
    assert!(!is_human_auth_blocked_only(Some("#13424（操作员授权后才可重跑）"), &auth_only_items, None, &ok_res));
    // Unbound relay-approve card alone is not a blocker -> MUST still escalate
    let approve_only = RunResult { output: "```relay-approve\nitem: approval\n```\n".into(), ..ok_res.clone() };
    assert!(!is_human_auth_blocked_only(Some("#13424（等待操作员授权）"), &[], None, &approve_only));
    // Mixed executable + blocked human item -> MUST still escalate
    let mixed_items = parse_contract_items(
        "```relay-contract\n- [ ] operator-authorization-final-sha-replay — 等待操作员授权\n- [ ] fix_unit_test — pending local fix\n```"
    );
    assert!(!is_human_auth_blocked_only(Some("#13424（等待操作员授权）"), &mixed_items, None, &ok_with_blockers));
    // Unknown kind / malformed / unknown target -> MUST still escalate
    let bad_kind = RunResult { output: "```relay-blocker\nkind: schedule\ntarget: successor\nowner: operator\nreason: next window\n```\n".into(), ..ok_res.clone() };
    assert!(!is_human_auth_blocked_only(Some("#13424（等待操作员授权）"), &[], None, &bad_kind));
    let malformed = RunResult { output: "```relay-blocker\nkind: human-authorization\nowner: operator\nreason: missing target\n```\n".into(), ..ok_res.clone() };
    assert!(!is_human_auth_blocked_only(Some("#13424（等待操作员授权）"), &[], None, &malformed));
    let unknown_target = RunResult { output: "```relay-blocker\nkind: human-authorization\ntarget: item:already-closed\nowner: operator\nreason: r\n```\n".into(), ..ok_res.clone() };
    assert!(!is_human_auth_blocked_only(Some("#13424（等待操作员授权）"), &[], None, &unknown_target));
    // Missing successor blocker -> MUST still escalate
    assert!(!is_human_auth_blocked_only(Some("phase-2-rss"), &[], None, &ok_res));
    // Real execution failure -> MUST still escalate even if blocker present
    let failed_res = RunResult { succeeded: false, error_detail: "exit 1".into(), ..ok_with_blockers };
    assert!(!is_human_auth_blocked_only(Some("#13424（等待操作员授权）"), &auth_only_items, None, &failed_res));
}

#[test]
fn escalation_gate_retains_partial_dispatch_obligations() {
    // #24614 sanitized rollout case: one owner-pending item, one in-flight
    // packaging task, one dependency probe. A partial dispatch must not
    // discharge the remaining unowned item.
    let gate_no_dispatch = escalation_gate_state(false, None, 3, None, 0);
    assert!(gate_no_dispatch.pending_obligation);
    assert!(gate_no_dispatch.incomplete_without_dispatch);
    let gate_partial = escalation_gate_state(false, None, 3, None, 1);
    assert!(gate_partial.pending_obligation, "partial dispatch must keep the pending obligation");
    assert!(!gate_partial.incomplete_without_dispatch, "zero-dispatch-only SOTA continuation stays gated on no dispatch");
    let gate_successor = escalation_gate_state(false, Some("#41011"), 0, None, 1);
    assert!(gate_successor.pending_obligation, "unresolved successor survives partial dispatch");
    assert!(!gate_successor.incomplete_without_dispatch);
    let gate_env_gap = escalation_gate_state(false, None, 0, Some("environment=prod"), 1);
    assert!(gate_env_gap.pending_obligation, "environment-scope gap survives partial dispatch");
    assert!(!gate_env_gap.incomplete_without_dispatch);
    let gate_human = escalation_gate_state(true, None, 3, None, 1);
    assert!(!gate_human.pending_obligation);
    assert!(!gate_human.incomplete_without_dispatch);
    let gate_human_zero = escalation_gate_state(true, None, 3, None, 0);
    assert!(!gate_human_zero.pending_obligation);
    assert!(!gate_human_zero.incomplete_without_dispatch);
    let gate_clean = escalation_gate_state(false, None, 0, None, 1);
    assert!(!gate_clean.pending_obligation);
    assert!(!gate_clean.incomplete_without_dispatch);

    let report = "Report.\n\n```relay-contract\n- [ ] source-host-allocation-receipt (contract_id=contract-sanitized-rollout environment=owner scope=source-host-allocation-receipt) — pending owner decision\n- [ ] final-bundle-sha256 (contract_id=contract-sanitized-rollout environment=d2 scope=final-bundle-sha256) — packaging in flight\n- [ ] candidate-readonly-probe (contract_id=contract-sanitized-rollout environment=source-host scope=candidate-readonly-probe) — probe in flight\n```\n";
    let items = parse_contract_items(report);
    assert_eq!(items.iter().filter(|item| !item.done).count(), 3);
    let page_json = r#"{"root":41000,"has_more":false,"messages":[{"id":41011,"kind":"task","state":"running","body":"contract_id=contract-sanitized-rollout environment=d2 scope=final-bundle-sha256 covers=final-bundle-sha256 reference_valid=true"},{"id":41012,"kind":"task","state":"queued","body":"contract_id=contract-sanitized-rollout environment=source-host scope=candidate-readonly-probe covers=candidate-readonly-probe reference_valid=true"}]}"#;
    let page = parse_thread_page(page_json, 41099);
    let mut readback = ThreadReadback::new(41000, LookupState::Available);
    readback.pages_fetched = 1;
    assert!(merge_thread_page(&mut readback, &page, true));
    // Owner blocker missing: partial dispatch still leaves the owner item unowned.
    let owner_item = items
        .iter()
        .find(|item| item.id == "source-host-allocation-receipt")
        .expect("owner item present");
    assert!(
        readback
            .active_tasks
            .iter()
            .all(|task| !task_covers_contract_item(owner_item, task)),
        "no active carrier matches the owner item"
    );
    assert_eq!(evaluate_acceptance_coverage(&items, &readback, None, None), CoverageVerdict::Uncovered);
    let unowned = unowned_open_contract_items(&items, &readback.active_tasks);
    assert_eq!(
        unowned.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(),
        vec!["source-host-allocation-receipt"]
    );
    // Owner blocker valid: coverage is confirmed only because the gate now
    // runs the readback after a partial dispatch.
    let with_blocker = format!(
        "{}```relay-blocker\nkind: human-authorization\ntarget: item:source-host-allocation-receipt\nowner: resource-owner\nreason: host allocation pending\n```\n",
        report
    );
    let blocked_items = parse_contract_items(&with_blocker);
    match evaluate_acceptance_coverage(&blocked_items, &readback, None, None) {
        CoverageVerdict::Covered(ids) => {
            let set: std::collections::BTreeSet<i64> = ids.into_iter().collect();
            assert_eq!(set, [41011, 41012].into_iter().collect());
        }
        other => panic!("expected covered verdict, got {:?}", other),
    }
    // Resolved successor ids keep coverage; an unresolved successor id or an
    // environment-scope gap retains escalation after a partial dispatch.
    assert!(matches!(
        evaluate_acceptance_coverage(&blocked_items, &readback, Some("#41011, #41012"), None),
        CoverageVerdict::Covered(_)
    ));
    assert_eq!(
        evaluate_acceptance_coverage(&blocked_items, &readback, Some("#41011, #41012, #41013"), None),
        CoverageVerdict::Uncovered
    );
    assert_eq!(
        evaluate_acceptance_coverage(&blocked_items, &readback, None, Some("environment=prod")),
        CoverageVerdict::Uncovered
    );
    // Removing the in-flight packaging task turns coverage back to Uncovered.
    let only_probe = r#"{"root":41000,"has_more":false,"messages":[{"id":41012,"kind":"task","state":"queued","body":"contract_id=contract-sanitized-rollout environment=source-host scope=candidate-readonly-probe covers=candidate-readonly-probe reference_valid=true"}]}"#;
    let mut missing_bundle = ThreadReadback::new(41000, LookupState::Available);
    missing_bundle.pages_fetched = 1;
    assert!(merge_thread_page(&mut missing_bundle, &parse_thread_page(only_probe, 41099), true));
    assert_eq!(evaluate_acceptance_coverage(&blocked_items, &missing_bundle, None, None), CoverageVerdict::Uncovered);
    // SOTA closure gate eligibility: zero-dispatch keeps the gate when lookup
    // is unavailable, a partial dispatch defers on unavailable lookup, and a
    // verified unowned item triggers the gate.
    let ok_res = RunResult {
        succeeded: true,
        timed_out: false,
        cancelled: false,
        output: String::new(),
        trace_tail: String::new(),
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
    };
    assert!(sota_closure_gate_enabled(&gate_no_dispatch, true, true, "sota", &ok_res));
    assert!(!sota_closure_gate_enabled(&gate_partial, true, true, "sota", &ok_res));
    assert!(sota_closure_gate_enabled(&gate_partial, true, false, "sota", &ok_res));
    // Standard-tier dispatch-capable agents also enter the Action-Closure Gate
    // once lookup confirms uncovered open obligations (#100324), while still
    // deferring when lookup is unavailable.
    assert!(!sota_closure_gate_enabled(&gate_partial, true, true, "standard", &ok_res));
    assert!(sota_closure_gate_enabled(&gate_partial, true, false, "standard", &ok_res));
    assert!(sota_closure_gate_enabled(&gate_no_dispatch, true, false, "standard", &ok_res));
    assert!(!sota_closure_gate_enabled(&gate_no_dispatch, true, true, "standard", &ok_res));
}

#[test]
fn issue_100324_standard_closure_gate_review_closure_clause_and_gate_repair_dispatch_preservation() {
    let ok_res = RunResult {
        succeeded: true,
        timed_out: false,
        cancelled: false,
        output: String::new(),
        trace_tail: String::new(),
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
    };
    let gate_no_dispatch = escalation_gate_state(false, Some("dispatched:@fd,@se"), 3, None, 0);
    // Lookup complete -> standard agent gets 1-shot Action-Closure Gate instead of L1 review dead-end.
    assert!(sota_closure_gate_enabled(&gate_no_dispatch, true, false, "standard", &ok_res));
    // Lookup unavailable -> standard agent defers without speculative closure dispatch.
    assert!(!sota_closure_gate_enabled(&gate_no_dispatch, true, true, "standard", &ok_res));
    // No pending escalation -> never triggers.
    assert!(!sota_closure_gate_enabled(&gate_no_dispatch, false, false, "standard", &ok_res));

    // Incomplete/uncovered review requests must instruct the reviewer to FAIL when obligations remain uncovered.
    let inc_review = build_review_request_body(
        "L1 fast review",
        "flowkit",
        "standard",
        99908,
        100324,
        "incomplete (successor=dispatched:@fd,@se) with no relay-dispatch",
        Some("9548f4b1533d"),
    );
    assert!(inc_review.contains("Closure check:"), "{}", inc_review);
    assert!(inc_review.contains("return `VERDICT: FAIL`"), "{}", inc_review);
    let timeout_review = build_review_request_body(
        "L1 fast review",
        "flowkit",
        "standard",
        99908,
        100324,
        "turn timed out",
        None,
    );
    assert!(!timeout_review.contains("Closure check:"), "{}", timeout_review);

    // Full-length gate repair (e.g. relay-chart lint fix) must not drop relay-dispatch / relay-wait blocks from primary.
    let primary = "Initial report with mixed chart.\n\n```relay-dispatch\nto: @fd\nkind: task\n---\n@fd export boundary_* counters\n```\n\n```relay-wait\nafter: 300\nresume: re-check boundary metrics\n```\n";
    let full_repair = "Repaired report with separate CPU and RSS charts and full summary narrative that is longer than half the primary output to trigger replacement branch.";
    let merged = merge_gate_repair_output(primary, full_repair);
    let dispatches = parse_dispatches(&merged);
    assert_eq!(dispatches.len(), 1, "primary relay-dispatch must survive full-length gate repair: {}", merged);
    assert_eq!(dispatches[0].to, "@fd");
    assert_eq!(extract_fenced_blocks(&merged, "relay-wait").len(), 1, "primary relay-wait must survive full-length gate repair");

    // When repair emits its own relay-dispatch, do not duplicate primary's block.
    let repair_with_dispatch = "Repaired report with separate CPU and RSS charts and updated dispatch.\n\n```relay-dispatch\nto: @se\nkind: task\n---\n@se run validation\n```\n";
    let merged_own = merge_gate_repair_output(primary, repair_with_dispatch);
    let own_dispatches = parse_dispatches(&merged_own);
    assert_eq!(own_dispatches.len(), 1, "must not duplicate dispatch when repair already has one: {}", merged_own);
    assert_eq!(own_dispatches[0].to, "@se");
}

/// Report #46657 fixture: two open `external-owner` items in one contract,
/// optionally each bound by a valid `human-authorization` blocker.
fn report_46657_output(blockers: usize) -> String {
    let mut out = String::from(
        "Report: the carrier task is still todo, nothing is dispatchable.\n\n\
         ```relay-contract\n\
         - [ ] original-snapshot (contract_id=contract-dcdn-origin environment=external-owner scope=original-snapshot) — owner has not replied\n\
         - [ ] original-queries (contract_id=contract-dcdn-origin environment=external-owner scope=original-queries) — owner has not replied\n\
         ```\n",
    );
    if blockers >= 1 {
        out.push_str("```relay-blocker\nkind: human-authorization\ntarget: item:original-snapshot\nowner: resource-owner\nreason: original snapshot export is not authorized\n```\n");
    }
    if blockers >= 2 {
        out.push_str("```relay-blocker\nkind: human-authorization\ntarget: item:original-queries\nowner: resource-owner\nreason: query list export is not authorized\n```\n");
    }
    out
}

/// The codex/traex stream behind #46657: one non-fatal hooks-config warning
/// arrives as `item type=error`, the turn still completes.
fn report_46657_stream_state() -> runner::StreamState {
    let mut st = runner::StreamState::new();
    runner::Flavor::CodexJson.parse_line(
        r#"{"type":"thread.started","thread_id":"01a2b3c4"}"#, &mut st);
    runner::Flavor::CodexJson.parse_line(r#"{"type":"turn.started"}"#, &mut st);
    runner::Flavor::CodexJson.parse_line(
        r#"{"type":"item.completed","item":{"id":"e1","type":"error","message":"failed to parse hooks config /work/.trae/cli/hooks.json: unknown field SessionStart, expected one of description, version, hooks"}}"#,
        &mut st);
    runner::Flavor::CodexJson.parse_line(
        r#"{"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"Report."}}"#, &mut st);
    runner::Flavor::CodexJson.parse_line(
        r#"{"type":"turn.completed","usage":{"input_tokens":90000,"cached_input_tokens":0,"output_tokens":900}}"#, &mut st);
    st
}

fn escalation_fixture() -> (Config, Task) {
    let mut cfg = Config::default();
    cfg.name = "flowkit".into();
    cfg.l1_review_agent = "opencode".into();
    cfg.escalation_agent = "gpt".into();
    let t = Task {
        id: 46657, from: "flowkit".into(), kind: "task".into(),
        body: "contract_id=contract-dcdn-origin environment=external-owner scope=original-snapshot covers=original-snapshot reference_valid=true".into(),
        reply_to: 28287, depth: 2, chain: vec!["gpt".into(), "opencode".into()],
        cancel: Arc::new(CancelHandle::new()),
    };
    (cfg, t)
}

/// #46658 red/green: a successful turn that only produced a non-fatal
/// warning must keep `error_detail` empty so the two open items bound by
/// valid `relay-blocker` blocks suppress escalation, as they did before the
/// warning was misread as an execution failure.
#[test]
fn nonfatal_warning_keeps_human_authorized_items_suppressed() {
    let (cfg, t) = escalation_fixture();
    let st = report_46657_stream_state();
    assert!(st.last_error.is_empty(), "warning became last_error: {}", st.last_error);
    assert!(st.warning.contains("failed to parse hooks config"), "{}", st.warning);
    let error_detail = resolve_error_detail(&st.last_error, &st.warning, false, true, false, false, Some(0));
    assert!(error_detail.is_empty(), "clean successful run reported a failure: {}", error_detail);

    let output = report_46657_output(2);
    let items = parse_contract_items(&output);
    assert_eq!(items.iter().filter(|item| !item.done).count(), 2);
    assert!(items.iter().all(|item| item.human_approved), "both items are bound by a valid blocker");
    let res = RunResult {
        output,
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail,
        stderr_tail: String::new(),
        trace_tail: st.trace.join("\n"),
    };
    assert!(is_human_auth_blocked_only(None, &items, None, &res));
    let gate = escalation_gate_state(true, None, 2, None, 0);
    assert!(!gate.pending_obligation);
    assert_eq!(
        human_auth_skip_note(true, 0),
        Some("escalation skipped: awaiting operator authorization")
    );
    assert_eq!(human_auth_skip_note(false, 0), None);
    // The report notes the operator gate and opens no L1 review.
    assert!(escalation_target_tiered(&cfg, &t, &[], &res, gate.incomplete_without_dispatch, 2, false).is_none());
    // The pre-fix state: the same warning in error_detail defeats both gates.
    let poisoned = RunResult { error_detail: "failed to parse hooks config".into(), ..res.clone() };
    assert!(!is_human_auth_blocked_only(None, &items, None, &poisoned));
    assert!(escalation_target_tiered(&cfg, &t, &[], &poisoned, true, 2, false).is_some());
}

/// Missing or partially missing blockers must still escalate: only a fully
/// bound report suppresses the review.
#[test]
fn unbound_or_mixed_items_still_escalate() {
    let (cfg, t) = escalation_fixture();
    let clean = |output: String| RunResult {
        output,
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    for blockers in [0usize, 1] {
        let res = clean(report_46657_output(blockers));
        let items = parse_contract_items(&res.output);
        assert!(!is_human_auth_blocked_only(None, &items, None, &res), "blockers={}", blockers);
        let gate = escalation_gate_state(false, None, 2, None, 0);
        assert!(gate.pending_obligation && gate.incomplete_without_dispatch);
        assert_eq!(human_auth_skip_note(false, 0), None);
        assert!(
            escalation_target_tiered(&cfg, &t, &[], &res, gate.incomplete_without_dispatch, 2, false).is_some(),
            "blockers={} must still reach a reviewer",
            blockers
        );
    }
}

/// A real failure still escalates even when every item carries a valid
/// blocker, and non-fatal warnings never fake one.
#[test]
fn real_failure_still_escalates_but_warnings_do_not() {
    let (cfg, t) = escalation_fixture();
    let mut st = runner::StreamState::new();
    runner::Flavor::CodexJson.parse_line(
        r#"{"type":"item.completed","item":{"id":"e1","type":"error","message":"failed to parse hooks config"}}"#, &mut st);
    runner::Flavor::CodexJson.parse_line(
        r#"{"type":"turn.failed","error":{"message":"provider returned 500 internal error"}}"#, &mut st);
    assert_eq!(st.last_error, "provider returned 500 internal error");
    let error_detail = resolve_error_detail(&st.last_error, &st.warning, false, true, false, false, Some(0));
    assert_eq!(error_detail, "provider returned 500 internal error");
    let res = RunResult {
        output: report_46657_output(2),
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail,
        stderr_tail: String::new(),
        trace_tail: st.trace.join("\n"),
    };
    let items = parse_contract_items(&res.output);
    assert!(!is_human_auth_blocked_only(None, &items, None, &res));
    let gate = escalation_gate_state(false, None, 2, None, 0);
    assert!(gate.pending_obligation);
    assert!(escalation_target_tiered(&cfg, &t, &[], &res, gate.incomplete_without_dispatch, 2, false).is_some());

    // A non-zero exit is a real failure even without `turn.failed`; the last
    // warning is kept as context so rate-limit classification still works.
    let exit = resolve_error_detail("", "429 Too Many Requests", false, false, false, false, Some(1));
    assert!(exit.starts_with("runner exited with status 1"), "{}", exit);
    assert!(is_rate_limit_error(&exit));
    // Operator stop and timeout keep their own routes and are not rewritten.
    assert!(resolve_error_detail("", "warn", false, false, true, false, None).is_empty());
    assert!(resolve_error_detail("", "warn", false, false, false, true, None).is_empty());
    // A self fence always reports its own detail.
    assert_eq!(
        resolve_error_detail("", "warn", true, false, false, false, None),
        "lease renewal lost (self-fenced)"
    );
}

/// Pi-json 402 regression: a provider `message_end` with stopReason=error
/// must become `error_detail` (HTTP 402 + workspace id), not an empty report
/// that triggers gate-repair retries or an L1 review loop. It routes to an
/// operator blocker with a provider-billing narrative and trace.
#[test]
fn pi_json_provider_402_sets_error_detail_skips_repair_and_routes_operator_blocker() {
    let (cfg, t) = escalation_fixture();
    let mut st = runner::StreamState::new();
    runner::Flavor::PiJson.parse_line(
        r#"{"type":"session","version":3,"id":"relay-pi-402"}"#, &mut st);
    runner::Flavor::PiJson.parse_line(r#"{"type":"turn_start"}"#, &mut st);
    runner::Flavor::PiJson.parse_line(
        r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"402: {\"code\":\"insufficient_balance\",\"details\":{\"billingReason\":\"first_recharge_required\",\"workspace_id\":\"ws-sanitized-402\"},\"message\":\"workspace needs recharge (HTTP 402, request id req-sanitized-402)\",\"type\":\"insufficient_balance\"}"}}"#,
        &mut st);
    let expected = "HTTP 402 insufficient_balance (workspace ws-sanitized-402; request id req-sanitized-402)";
    assert_eq!(st.last_error, expected);
    assert!(st.text.trim().is_empty(), "provider rejection produced no text");

    // A pi exit 0 with a terminal provider error is still a failure.
    let succeeded = effective_succeeded(true, &st.last_error);
    assert!(!succeeded, "pi exit 0 with terminal 402 must be succeeded=false");
    let error_detail = resolve_error_detail(
        &st.last_error, &st.warning, false, succeeded, false, false, Some(0));
    assert_eq!(error_detail, expected);
    assert!(error_detail.contains("HTTP 402"), "{}", error_detail);
    assert!(error_detail.contains("ws-sanitized-402"), "{}", error_detail);
    assert!(error_detail.contains("req-sanitized-402"), "{}", error_detail);
    assert!(!error_detail.contains("empty report output"), "{}", error_detail);

    let res = RunResult {
        output: String::new(),
        succeeded,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: error_detail.clone(),
        stderr_tail: String::new(),
        trace_tail: st.trace.join("\n"),
    };
    assert!(is_provider_billing_error(&error_detail));
    assert!(!is_rate_limit_error(&error_detail));
    assert!(is_transient_or_auth_error(&error_detail), "billing failure keeps the bound session");
    assert!(!should_retry_rate_limit(&res), "402 must never enter rate-limit backoff retry");

    // The execution gate sees a failed turn, not "empty report output", and
    // never triggers a repair retry.
    let verdict = evaluate_execution_gate(&cfg, None, &res);
    assert!(!verdict.passed);
    assert!(verdict.failures.is_empty(), "402 must not be reported as a gate failure: {:?}", verdict.failures);
    assert!(!gate_repair_retry_allowed(&res, 0, 2));

    // Even if the succeeded flag regressed to true, the gate-repair guard
    // still blocks a second provider call on 402.
    let regressed = RunResult { succeeded: true, ..res.clone() };
    let regressed_verdict = evaluate_execution_gate(&cfg, None, &regressed);
    assert!(regressed_verdict.failures.iter().any(|f| f == "empty report output"));
    assert!(!gate_repair_retry_allowed(&regressed, 0, 2), "zero gate-repair retry on provider 402");
    // A normal empty report on a clean turn is still repairable.
    let normal_empty = RunResult {
        output: String::new(), succeeded: true, timed_out: false, cancelled: false,
        spawn_error: None, error_detail: String::new(), stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    assert!(gate_repair_retry_allowed(&normal_empty, 0, 2));

    // No L1/SOTA review loop on a provider billing error.
    assert!(escalation_target_tiered(&cfg, &t, &[], &res, true, 0, false).is_none());
    assert!(escalation_target(&cfg, &t, &[], &res, true).is_none());

    // The report carries a provider-billing narrative + trace and a
    // structured operator blocker instead of empty output.
    let report = report_json("flowkit", &res, &[]);
    let narrative = runner::json_str_field(&report, "narrative").unwrap_or_default();
    assert!(narrative.contains("Provider billing error"), "{}", narrative);
    assert!(narrative.contains("HTTP 402"), "{}", narrative);
    assert!(narrative.contains("ws-sanitized-402"), "{}", narrative);
    assert!(narrative.contains("req-sanitized-402"), "{}", narrative);
    assert!(narrative.contains("```relay-blocker"), "{}", narrative);
    assert!(narrative.contains("owner: operator"), "{}", narrative);
    assert_eq!(narrative.matches("Provider billing error").count(), 1, "{}", narrative);
    assert_eq!(narrative.matches("```relay-blocker").count(), 1, "{}", narrative);
    assert!(
        report.contains("provider error: HTTP 402") || report.contains("provider billing error"),
        "{}", report
    );
    assert!(!report.contains("empty report output"), "{}", report);
    assert!(!report.contains("produced no output"), "{}", report);
}

/// Preamble-only / partial output must not hide the provider billing
/// rejection: the narrative keeps the partial text and appends the real
/// 402 reason plus an operator blocker, and the chip carries the request id.
#[test]
fn pi_json_provider_402_preamble_only_output_still_adds_blocker() {
    let detail = "HTTP 402 insufficient_balance (workspace ws-partial-402; request id req-partial-402)";
    let res = RunResult {
        output: "team preamble echoed before the rejection".into(),
        succeeded: false,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: detail.into(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    let report = report_json("opendesign", &res, &[]);
    let narrative = runner::json_str_field(&report, "narrative").unwrap_or_default();
    let chip = runner::json_str_field(&report, "chip").unwrap_or_default();
    assert!(narrative.starts_with("team preamble echoed before the rejection"), "{}", narrative);
    assert!(narrative.contains("Provider billing error stopped agent opendesign"), "{}", narrative);
    assert!(narrative.contains("req-partial-402"), "{}", narrative);
    assert!(narrative.contains("```relay-blocker"), "{}", narrative);
    assert!(narrative.contains("owner: operator"), "{}", narrative);
    assert_eq!(narrative.matches("Provider billing error").count(), 1, "{}", narrative);
    assert_eq!(narrative.matches("```relay-blocker").count(), 1, "{}", narrative);
    assert!(chip.contains("req-partial-402"), "{}", chip);
    assert!(!report.contains("empty report output"), "{}", report);

    // A normal successful turn is unchanged: no billing narrative or blocker.
    let normal = RunResult {
        output: "normal answer".into(),
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    let clean = report_json("opendesign", &normal, &[]);
    let clean_narrative = runner::json_str_field(&clean, "narrative").unwrap_or_default();
    assert_eq!(clean_narrative, "normal answer");
    assert!(clean.contains("\"status\":\"ok\""), "{}", clean);
    assert!(!clean.contains("relay-blocker"), "{}", clean);
}

/// Preamble-only output that contains dispatch/feedback-looking text must
/// not trigger output-derived side effects once a provider billing error is
/// present.
#[test]
fn pi_json_provider_402_preamble_suppresses_output_side_effects() {
    let billing = RunResult {
        output: "```relay-dispatch\nto: @velox\nkind: task\nbody: should not run\n```\n```relay-feedback\ncategory: x\ntitle: preamble feedback\nbody: should not record\n```".into(),
        succeeded: false,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: "HTTP 402 insufficient_balance (workspace ws-side-402)".into(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    assert!(!output_side_effects_allowed(&billing));
    assert_eq!(parse_dispatches(&billing.output).len(), 1, "parser sees the preamble");
    assert_eq!(parse_feedbacks(&billing.output).len(), 1, "parser sees the preamble");

    let normal = RunResult { output: "normal report".into(), succeeded: true, error_detail: String::new(), ..billing.clone() };
    assert!(output_side_effects_allowed(&normal));
    let cancelled = RunResult { cancelled: true, ..normal.clone() };
    assert!(!output_side_effects_allowed(&cancelled));
    let empty = RunResult { output: String::new(), ..normal };
    assert!(!output_side_effects_allowed(&empty));
}

/// Non-fatal pi-json warnings (auto-retry notice, recovered error) never
/// populate error_detail; a clean turn still reports success.
#[test]
fn pi_json_nonfatal_warning_keeps_error_detail_empty() {
    let mut st = runner::StreamState::new();
    runner::Flavor::PiJson.parse_line(
        r#"{"type":"auto_retry_start","attempt":1,"maxAttempts":3,"delayMs":2000,"errorMessage":"529 overloaded"}"#,
        &mut st);
    runner::Flavor::PiJson.parse_line(
        r#"{"type":"auto_retry_end","success":true,"attempt":2}"#, &mut st);
    runner::Flavor::PiJson.parse_line(
        r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"stop"}}"#,
        &mut st);
    assert!(st.last_error.is_empty(), "warning poisoned last_error: {}", st.last_error);
    assert!(st.warning.contains("529 overloaded"), "{}", st.warning);
    let succeeded = effective_succeeded(true, &st.last_error);
    assert!(succeeded);
    let error_detail = resolve_error_detail(
        &st.last_error, &st.warning, false, succeeded, false, false, Some(0));
    assert!(error_detail.is_empty(), "warning became error_detail: {}", error_detail);
}

/// An unavailable thread readback defers a clean incomplete report instead of
/// opening a review, while a complete readback in budget still may review.
#[test]
fn unavailable_lookup_defers_clean_incomplete() {
    let output = report_46657_output(2);
    let items = parse_contract_items(&output);
    let mut readback = ThreadReadback::new(28285, LookupState::Unavailable);
    readback.detail = Some("transport timeout".into());
    assert_eq!(
        evaluate_acceptance_coverage(&items, &readback, None, None),
        CoverageVerdict::LookupUnavailable
    );
    let st = report_46657_stream_state();
    let res = RunResult {
        output,
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: resolve_error_detail(&st.last_error, &st.warning, false, true, false, false, Some(0)),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    let clean_incomplete = res.succeeded && !res.timed_out && !res.cancelled && res.error_detail.is_empty();
    assert!(clean_incomplete, "a warning-only successful turn is clean incomplete work");
    // Defer: keep the existing queue without a new review.
    assert!(!auto_review_permitted(true, false));
    // A complete readback inside budget may review; an exhausted budget never does.
    assert!(auto_review_permitted(false, false));
    assert!(!auto_review_permitted(false, true));
    // No SOTA closure-gate repair dispatch on an unavailable lookup either:
    // a standard-tier report never runs the gate, and a partial dispatch that
    // cannot verify coverage defers rather than re-dispatching.
    let gate = escalation_gate_state(false, None, 2, None, 0);
    assert!(!sota_closure_gate_enabled(&gate, true, true, "standard", &res));
    let gate_partial = escalation_gate_state(false, None, 2, None, 1);
    assert!(!sota_closure_gate_enabled(&gate_partial, true, true, "sota", &res));
    assert!(sota_closure_gate_enabled(&gate_partial, true, false, "sota", &res));
}

#[test]
fn thread_page_pagination_anchor_human_approval_and_successor_resolution() {
    // A paginated response exposes the authoritative root and the cursor for
    // the next page even when the local session anchor differs (#23693).
    let page_json = r#"{"root":10777,"has_more":true,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"},{"id":30001,"kind":"task","state":"done","body":"done"},{"id":30002,"kind":"review","state":"done","body":"r"},{"id":30003,"kind":"msg","state":"queued","body":"m"}]}"#;
    let page = parse_thread_page(page_json, 22589);
    assert_eq!(page.root, Some(10777));
    assert_eq!(page.has_more, Some(true));
    assert_eq!(page.oldest_reply_id, Some(30001));
    assert_eq!(page.review_count, 1);
    assert!(page.active_tasks.is_empty());

    let output = "Report.\n\nsuccessor_id: #20576, #17105\n\n```relay-contract\n- [ ] offline-guards (contract_id=c1 environment=local scope=offline-guards) — pending\n- [ ] effective-controls (contract_id=c1 environment=local scope=effective-controls) — pending\n- [ ] paired-performance (contract_id=c1 environment=local scope=paired-performance) — pending\n- [ ] relay-runner (contract_id=c1 environment=local scope=relay-runner) — pending\n```\n\n```relay-blocker\nkind: human-authorization\ntarget: item:relay-runner\nowner: operator\nreason: rollout awaits operator authorization\n```\n";
    let items = parse_contract_items(output);
    assert_eq!(items.len(), 4);
    assert!(items[3].human_approved);
    assert!(!items[0].human_approved);
    let active = vec![
        ActiveThreadTask { id: 22584, state: "running".into(), body: "contract_id=c1 environment=local scope=offline-guards reference_valid=true reference=#22584 covers=offline-guards".into(), owners: Vec::new()},
        ActiveThreadTask { id: 22147, state: "running".into(), body: "contract_id=c1 environment=local scope=effective-controls reference_valid=true reference=#22147 covers=effective-controls".into(), owners: Vec::new()},
        ActiveThreadTask { id: 20577, state: "running".into(), body: "contract_id=c1 environment=local scope=paired-performance reference_valid=true reference=#20577 covers=paired-performance".into(), owners: Vec::new()},
        ActiveThreadTask { id: 20576, state: "running".into(), body: "follow-up carrier for successor #20576".into(), owners: Vec::new()},
        ActiveThreadTask { id: 17105, state: "running".into(), body: "follow-up carrier for successor #17105".into(), owners: Vec::new()},
    ];
    let covered = acceptance_coverage_suppresses_escalation(&items, &active, Some("#20576, #17105"), None);
    assert!(!covered.is_empty());
    // Missing successor carrier or unparseable successor fails closed.
    assert!(acceptance_coverage_suppresses_escalation(&items, &active, Some("#20576, #99999"), None).is_empty());
    assert!(acceptance_coverage_suppresses_escalation(&items, &active, Some("phase-2"), None).is_empty());
    // Without explicit human approval the remaining item is uncovered.
    let no_approval = parse_contract_items(&output.replace("```relay-blocker\nkind: human-authorization\ntarget: item:relay-runner\nowner: operator\nreason: rollout awaits operator authorization\n```\n", ""));
    assert!(!no_approval[3].human_approved);
    assert!(acceptance_coverage_suppresses_escalation(&no_approval, &active, Some("#20576, #17105"), None).is_empty());
    // A wrong-environment carrier cannot satisfy a local item.
    let prod_active = vec![
        ActiveThreadTask { id: 22584, state: "running".into(), body: "contract_id=c1 environment=prod scope=offline-guards reference_valid=true reference=#22584 covers=offline-guards".into(), owners: Vec::new()},
        ActiveThreadTask { id: 22147, state: "running".into(), body: "contract_id=c1 environment=prod scope=effective-controls reference_valid=true reference=#22147 covers=effective-controls".into(), owners: Vec::new()},
        ActiveThreadTask { id: 20577, state: "running".into(), body: "contract_id=c1 environment=prod scope=paired-performance reference_valid=true reference=#20577 covers=paired-performance".into(), owners: Vec::new()},
        ActiveThreadTask { id: 20576, state: "running".into(), body: "follow-up carrier for successor #20576".into(), owners: Vec::new()},
        ActiveThreadTask { id: 17105, state: "running".into(), body: "follow-up carrier for successor #17105".into(), owners: Vec::new()},
    ];
    assert!(acceptance_coverage_suppresses_escalation(&items, &prod_active, Some("#20576, #17105"), None).is_empty());
    // Successor prose with an incidental id fails closed.
    assert!(acceptance_coverage_suppresses_escalation(&items, &active, Some("#20576（等待操作员授权）"), None).is_empty());
    // Long successor lists must not be truncated at 80 chars or mid-token.
    let long = "successor_id: #22584, #22147, #20577, #21268, #20576, #17105, #18532, #21451, #21460, #21461, #22039, #99999";
    assert_eq!(extract_successor_id(long).map(|v| v.len()), Some(long["successor_id: ".len()..].len()));
    let many: Vec<String> = (0..80).map(|i| format!("#{}", 50000 + i)).collect();
    let long_line = format!("successor_id: {}", many.join(", "));
    let extracted = extract_successor_id(&long_line);
    assert!(extracted.as_ref().map(|v| v.len() > 80 && v.len() <= 512).unwrap_or(false));
    assert!(extracted.as_deref().and_then(successor_hash_ids).is_some());
    // Paginated merge adopts the first root, dedups tasks across pages, and
    // fails closed when a later page reports a different root.
    let mut readback = ThreadReadback::new(0, LookupState::Available);
    assert!(merge_thread_page(&mut readback, &page, true));
    assert_eq!(readback.root, 10777);
    assert_eq!(readback.review_count, 1);
    let page2 = parse_thread_page(r#"{"root":10777,"has_more":false,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"},{"id":22584,"kind":"task","state":"running","body":"carrier"},{"id":22584,"kind":"task","state":"running","body":"duplicate"}]}"#, 22589);
    assert!(merge_thread_page(&mut readback, &page2, false));
    assert_eq!(readback.active_tasks.len(), 1);
    let mismatch = parse_thread_page(r#"{"root":999,"has_more":false,"messages":[{"id":999,"kind":"msg","state":"done","body":"other"}]}"#, 22589);
    assert!(!merge_thread_page(&mut readback, &mismatch, false));
}

#[test]
fn thread_lookup_three_state_and_pagination_boundaries() {
    let page1 = r#"{"root":10777,"has_more":true,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"},{"id":30001,"kind":"task","state":"running","body":"carrier-page1"},{"id":30000,"kind":"msg","state":"done","body":"oldest"}]}"#;
    let page2 = r#"{"root":10777,"has_more":false,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"},{"id":17105,"kind":"task","state":"running","body":"carrier-page2"}]}"#;

    // Transport failure, HTTP 503, non-JSON, and missing messages are all
    // Unavailable and never fabricate "no active tasks".
    let unavailable_cases: Vec<Result<(u16, String), ()>> = vec![
        Err(()),
        Ok((503, "service unavailable".into())),
        Ok((200, "not json".into())),
        Ok((200, r#"{"root":10777}"#.into())),
        Ok((200, r#"{"root":10777,"has_more":false,"messages":[]}"#.into())),
    ];
    for case in unavailable_cases {
        let result = read_server_pages("https://mailbox.example.com", 10777, 22589, |_| case.clone());
        match result {
            ServerReadback::Unavailable(readback) => {
                assert_eq!(readback.lookup_state, LookupState::Unavailable);
                assert!(!readback.is_complete());
                assert!(readback.active_tasks.is_empty());
            }
            _ => panic!("expected unavailable readback"),
        }
    }

    // An empty messages array is unavailable, never an authoritative empty thread.
    let empty_page = parse_thread_page(r#"{"root":10777,"has_more":false,"messages":[]}"#, 22589);
    assert!(!empty_page.has_messages);
    assert_eq!(empty_page.root, None);
    // A valid messages array with missing structural fields is Incomplete
    // (fail closed), while whitespace around the key is tolerated.
    let missing_has_more = r#"{"root":10777,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"}]}"#;
    match read_server_pages("https://mailbox.example.com", 10777, 22589, |_| Ok((200, missing_has_more.into()))) {
        ServerReadback::Incomplete(readback) => assert_eq!(readback.lookup_state, LookupState::Incomplete),
        _ => panic!("expected incomplete readback for missing has_more"),
    }
    let spaced = r#"{"root": 10777, "has_more": false, "messages": [ { "id": 10777, "from": "lead", "kind": "msg", "state": "done", "body": "root" } , { "id": 18920, "kind": "task", "state": "running", "body": "carrier" } ]}"#;
    match read_server_pages("https://mailbox.example.com", 10777, 22589, |_| Ok((200, spaced.into()))) {
        ServerReadback::Complete(readback) => {
            assert!(readback.is_complete());
            assert_eq!(readback.pages_fetched, 1);
            assert_eq!(readback.active_tasks.len(), 1);
            assert_eq!(readback.active_tasks[0].id, 18920);
        }
        _ => panic!("expected complete readback with whitespace-tolerant messages key"),
    }
    let spaced_dirs = parse_thread_lead_directives(spaced, 22589);
    assert_eq!(spaced_dirs, vec![(10777, "root".to_string())]);

    // Pagination follows the oldest reply cursor across pages.
    match read_server_pages("https://mailbox.example.com", 10777, 22589, |url| {
        if url.contains("before=30000") {
            Ok((200, page2.into()))
        } else {
            Ok((200, page1.into()))
        }
    }) {
        ServerReadback::Complete(readback) => {
            assert_eq!(readback.pages_fetched, 2);
            let ids: Vec<i64> = readback.active_tasks.iter().map(|t| t.id).collect();
            assert_eq!(ids, vec![30001, 17105]);
        }
        _ => panic!("expected complete two-page readback"),
    }

    // A later-page transport failure keeps partial evidence and is
    // Unavailable; a root mismatch or repeated cursor is Incomplete.
    match read_server_pages("https://mailbox.example.com", 10777, 22589, |url| {
        if url.contains("before=") {
            Ok((503, "down".into()))
        } else {
            Ok((200, page1.into()))
        }
    }) {
        ServerReadback::Unavailable(readback) => {
            assert_eq!(readback.pages_fetched, 1);
            assert_eq!(readback.active_tasks.len(), 1);
        }
        _ => panic!("expected unavailable on page 2"),
    }
    let wrong_root = r#"{"root":999,"has_more":false,"messages":[{"id":999,"kind":"msg","state":"done","body":"other"}]}"#;
    match read_server_pages("https://mailbox.example.com", 10777, 22589, |url| {
        if url.contains("before=") {
            Ok((200, wrong_root.into()))
        } else {
            Ok((200, page1.into()))
        }
    }) {
        ServerReadback::Incomplete(readback) => assert_eq!(readback.pages_fetched, 1),
        _ => panic!("expected incomplete on root mismatch"),
    }
    let repeated_cursor = r#"{"root":10777,"has_more":true,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"},{"id":30000,"kind":"msg","state":"done","body":"oldest"}]}"#;
    match read_server_pages("https://mailbox.example.com", 10777, 22589, |_| Ok((200, repeated_cursor.into()))) {
        ServerReadback::Incomplete(readback) => assert_eq!(readback.pages_fetched, 2),
        _ => panic!("expected incomplete on repeated cursor"),
    }

    // Three-state coverage verdict: covered, uncovered, unavailable, incomplete.
    let items = parse_contract_items("```relay-contract\n- [ ] offline-guards (contract_id=c1 environment=local scope=offline-guards) — pending\n```\n");
    let mut covered = ThreadReadback::new(10777, LookupState::Available);
    covered.pages_fetched = 1;
    covered.active_tasks.push(ActiveThreadTask {
        id: 22584,
        state: "running".into(),
        body: "contract_id=c1 environment=local scope=offline-guards reference_valid=true reference=#22584 covers=offline-guards".into(),
        owners: Vec::new(),
    });
    assert_eq!(evaluate_acceptance_coverage(&items, &covered, None, None), CoverageVerdict::Covered(vec![22584]));
    let mut empty = ThreadReadback::new(10777, LookupState::Available);
    empty.pages_fetched = 1;
    assert_eq!(evaluate_acceptance_coverage(&items, &empty, None, None), CoverageVerdict::Uncovered);
    // Zero fetched pages can never prove an empty thread.
    let zero_pages = ThreadReadback::new(10777, LookupState::Available);
    assert!(!zero_pages.is_complete());
    assert_eq!(evaluate_acceptance_coverage(&items, &zero_pages, None, None), CoverageVerdict::ReadbackIncomplete);
    let unavailable = ThreadReadback::new(10777, LookupState::Unavailable);
    assert_eq!(evaluate_acceptance_coverage(&items, &unavailable, None, None), CoverageVerdict::LookupUnavailable);
    let incomplete = ThreadReadback::new(10777, LookupState::Incomplete);
    assert_eq!(evaluate_acceptance_coverage(&items, &incomplete, None, None), CoverageVerdict::ReadbackIncomplete);
}

#[test]
fn thread_readback_retries_unavailable_servers_and_stops_on_incomplete() {
    let urls = vec!["https://a.example.com".to_string(), "https://b.example.com".to_string()];
    let page = r#"{"root":10777,"has_more":false,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"},{"id":18920,"kind":"task","state":"running","body":"carrier"}]}"#;
    let mut calls = 0usize;
    let result = read_thread_pages(&urls, 10777, 22589, |url| {
        calls += 1;
        if url.starts_with("https://a.") {
            Ok((503, "down".into()))
        } else {
            Ok((200, page.into()))
        }
    });
    assert_eq!(calls, 2);
    assert!(result.is_complete());
    assert_eq!(result.pages_fetched, 1);
    assert_eq!(result.active_tasks.len(), 1);

    // First reachable server with a structurally incomplete page stops the
    // lookup instead of falling through to another server.
    let mut calls = 0usize;
    let incomplete_page = r#"{"root":10777,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"}]}"#;
    let result = read_thread_pages(&urls, 10777, 22589, |_url| {
        calls += 1;
        Ok((200, incomplete_page.into()))
    });
    assert_eq!(calls, 1);
    assert_eq!(result.lookup_state, LookupState::Incomplete);
    assert!(!result.is_complete());

    // All unavailable retains the attempt that read the most pages.
    let two_pages = r#"{"root":10777,"has_more":true,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"},{"id":30000,"kind":"msg","state":"done","body":"oldest"}]}"#;
    let result = read_thread_pages(&urls, 10777, 22589, |url| {
        if url.starts_with("https://a.") {
            Ok((503, "down".into()))
        } else if url.contains("before=") {
            Ok((503, "down".into()))
        } else {
            Ok((200, two_pages.into()))
        }
    });
    assert_eq!(result.lookup_state, LookupState::Unavailable);
    assert_eq!(result.pages_fetched, 1);
}

#[test]
fn large_thread_pagination_preserves_active_tasks_and_all_lead_directives() {
    let root_id: i64 = 10777;
    let pad = "x".repeat(10_000);
    let lead_ids: std::collections::BTreeSet<i64> = [
        50000, 49990, 49980, 49900, 49890, 49880, 49800, 49790, 49780, 49700, 49690, 49680,
        49600,
    ]
    .into_iter()
    .collect();
    let task_ids = [20409i64, 21722, 24322];
    let mut pages: Vec<String> = Vec::new();
    let mut expected_lead_ids: Vec<i64> = vec![root_id];
    for page_index in 0..5i64 {
        let has_more = page_index < 4;
        let mut messages: Vec<String> = Vec::new();
        messages.push(format!(
            "{{\"id\":{},\"from\":\"lead\",\"kind\":\"msg\",\"state\":\"done\",\"body\":\"root human directive {}\"}}",
            root_id, root_id
        ));
        let newest = 50_000 - page_index * 99;
        for offset in 0..99i64 {
            let (id, from, kind, state, body) = if page_index == 4 && offset < 3 {
                let task_id = task_ids[offset as usize];
                let state = if offset == 2 { "queued" } else { "running" };
                let body = format!(
                    "contract_id=contract-28063 environment=local scope=multi-block-merge reference_valid=true reference=#{} covers=multi-block-merge {}",
                    task_id, pad
                );
                (task_id, "fd", "task", state, body)
            } else {
                let id = newest - offset;
                if lead_ids.contains(&id) {
                    expected_lead_ids.push(id);
                    (id, "lead", "task", "queued", format!("lead directive {}", id))
                } else {
                    (id, "fd", "msg", "done", format!("worker reply {} {}", id, pad))
                }
            };
            messages.push(format!(
                "{{\"id\":{},\"from\":\"{}\",\"kind\":\"{}\",\"state\":\"{}\",\"body\":\"{}\"}}",
                id, from, kind, state, body
            ));
        }
        pages.push(format!(
            "{{\"root\":{},\"has_more\":{},\"messages\":[{}]}}",
            root_id,
            has_more,
            messages.join(",")
        ));
    }
    let total_bytes: usize = pages.iter().map(|page| page.len()).sum();
    assert!(
        total_bytes > 4_600_000,
        "large-thread fixture must exceed 4.6 MB, got {} bytes",
        total_bytes
    );
    assert_eq!(expected_lead_ids.len(), 14);

    let mut calls = 0usize;
    let result = read_server_pages("https://mailbox.example.com", root_id, 9999, |url| {
        assert!(url.contains("limit=100"), "unexpected readback URL: {}", url);
        let body = pages.get(calls).cloned().ok_or(())?;
        calls += 1;
        Ok((200, body))
    });
    assert_eq!(calls, 5, "every has_more page must be fetched");
    match result {
        ServerReadback::Complete(readback) => {
            assert!(readback.is_complete());
            assert_eq!(readback.pages_fetched, 5);
            assert_eq!(readback.root, root_id);
            let task_ids_seen: Vec<i64> = readback.active_tasks.iter().map(|t| t.id).collect();
            for task_id in task_ids {
                assert!(task_ids_seen.contains(&task_id), "missing active task #{}", task_id);
            }
            assert_eq!(readback.lead_directives.len(), 14, "all lead directives must be preserved");
            expected_lead_ids.sort_unstable();
            let directive_ids: Vec<i64> = readback.lead_directives.iter().map(|(id, _)| *id).collect();
            assert_eq!(directive_ids, expected_lead_ids);
            assert_eq!(readback.lead_directives[0].1, format!("root human directive {}", root_id));
            for (id, body) in &readback.lead_directives[1..] {
                assert_eq!(body, &format!("lead directive {}", id));
            }
            let items = parse_contract_items(
                "```relay-contract\n- [ ] multi-block-merge (contract_id=contract-28063 environment=local scope=multi-block-merge) — pending\n```\n",
            );
            assert_eq!(
                evaluate_acceptance_coverage(&items, &readback, None, None),
                CoverageVerdict::Covered(vec![20409])
            );
            let block = render_lead_directive_block(root_id, &readback);
            assert!(!block.contains("UNKNOWN"), "complete readback must not warn: {}", block);
            assert_eq!(block.matches("- [#").count(), 14);
            for id in &expected_lead_ids {
                assert!(block.contains(&format!("[#{}]", id)), "missing directive #{}", id);
            }
        }
        other => panic!("expected complete large-thread readback, got {:?}", other),
    }
}

#[test]
fn lead_prefetch_and_failed_lookup_never_silently_suppress() {
    let items = parse_contract_items(
        "```relay-contract\n- [ ] multi-block-merge (contract_id=contract-28063 environment=local scope=multi-block-merge) — pending\n```\n",
    );
    let partial_page1 = r#"{"root":10777,"has_more":true,"messages":[{"id":10777,"from":"lead","kind":"msg","state":"done","body":"root rule"},{"id":30001,"from":"fd","kind":"task","state":"running","body":"contract_id=contract-28063 environment=local scope=multi-block-merge reference_valid=true reference=#30001 covers=multi-block-merge"},{"id":30000,"from":"fd","kind":"msg","state":"done","body":"oldest"}]}"#;
    let missing_has_more = r#"{"root":10777,"messages":[{"id":10777,"kind":"msg","state":"done","body":"root"}]}"#;

    // A structurally incomplete readback keeps partial evidence but must
    // retain escalation instead of suppressing it as covered.
    match read_server_pages("https://mailbox.example.com", 10777, 9999, |url| {
        if url.contains("before=") {
            Ok((200, missing_has_more.into()))
        } else {
            Ok((200, partial_page1.into()))
        }
    }) {
        ServerReadback::Incomplete(readback) => {
            assert_eq!(readback.lookup_state, LookupState::Incomplete);
            assert_eq!(readback.pages_fetched, 1);
            assert_eq!(readback.active_tasks.len(), 1);
            assert_eq!(readback.lead_directives, vec![(10777, "root rule".to_string())]);
            assert_eq!(
                evaluate_acceptance_coverage(&items, &readback, None, None),
                CoverageVerdict::ReadbackIncomplete
            );
            let block = render_lead_directive_block(10777, &readback);
            assert!(block.contains("UNKNOWN"));
            assert!(block.contains("incomplete"));
            assert!(block.contains("pages read: 1"));
            assert!(block.contains("Partial human"));
            assert!(block.contains("[#10777] root rule"));
        }
        other => panic!("expected incomplete readback, got {:?}", other),
    }

    // A later-page transport failure is lookup-unavailable: it retains the
    // partial evidence, defers escalation, and must not suppress coverage.
    match read_server_pages("https://mailbox.example.com", 10777, 9999, |url| {
        if url.contains("before=") {
            Ok((503, "down".into()))
        } else {
            Ok((200, partial_page1.into()))
        }
    }) {
        ServerReadback::Unavailable(readback) => {
            assert_eq!(readback.lookup_state, LookupState::Unavailable);
            assert_eq!(readback.pages_fetched, 1);
            assert_eq!(readback.active_tasks.len(), 1);
            assert_eq!(
                evaluate_acceptance_coverage(&items, &readback, None, None),
                CoverageVerdict::LookupUnavailable
            );
            let block = render_lead_directive_block(10777, &readback);
            assert!(block.contains("UNKNOWN"));
            assert!(block.contains("unavailable"));
            assert!(block.contains("pages read: 1"));
            assert!(block.contains("[#10777] root rule"));
        }
        other => panic!("expected unavailable readback, got {:?}", other),
    }

    // A first-page failure yields a warning with no partial directives.
    match read_server_pages("https://mailbox.example.com", 10777, 9999, |_| Err(())) {
        ServerReadback::Unavailable(readback) => {
            assert_eq!(readback.pages_fetched, 0);
            assert_eq!(
                evaluate_acceptance_coverage(&items, &readback, None, None),
                CoverageVerdict::LookupUnavailable
            );
            let block = render_lead_directive_block(10777, &readback);
            assert!(block.contains("UNKNOWN"));
            assert!(block.contains("unavailable"));
            assert!(!block.contains("Partial human"));
        }
        other => panic!("expected unavailable readback, got {:?}", other),
    }

    // Only a complete readback with zero directives is an authoritative
    // empty block; zero fetched pages is still unknown.
    let mut empty = ThreadReadback::new(10777, LookupState::Available);
    empty.pages_fetched = 1;
    assert_eq!(render_lead_directive_block(10777, &empty), "");
    let zero_pages = ThreadReadback::new(10777, LookupState::Available);
    let zero_block = render_lead_directive_block(10777, &zero_pages);
    assert!(zero_block.contains("UNKNOWN"));
    assert!(zero_block.contains("no pages fetched"));

    // 14 lead directives on a complete page are all preserved (the old
    // root-plus-latest-11 truncation is removed) and rendered without warning.
    let mut dir_messages = vec![
        "{\"id\":10777,\"from\":\"lead\",\"kind\":\"msg\",\"body\":\"root\"}".to_string(),
    ];
    for i in 0..13i64 {
        let id = 20000 + i;
        dir_messages.push(format!(
            "{{\"id\":{},\"from\":\"lead\",\"kind\":\"task\",\"body\":\"directive {}\"}}",
            id, id
        ));
    }
    let complete_json = format!(
        "{{\"root\":10777,\"has_more\":false,\"messages\":[{}]}}",
        dir_messages.join(",")
    );
    let parsed = parse_thread_lead_directives(&complete_json, 9999);
    assert_eq!(parsed.len(), 14, "directives must not be truncated to 12");
    assert_eq!(parsed[0], (10777, "root".to_string()));
    assert_eq!(parsed[13], (20012, "directive 20012".to_string()));
    match read_server_pages("https://mailbox.example.com", 10777, 9999, |_| {
        Ok((200, complete_json.clone()))
    }) {
        ServerReadback::Complete(readback) => {
            let block = render_lead_directive_block(10777, &readback);
            assert!(!block.contains("UNKNOWN"));
            assert_eq!(block.matches("- [#").count(), 14);
            assert!(block.contains("[#20012] directive 20012"));
        }
        other => panic!("expected complete readback, got {:?}", other),
    }
}

#[test]
fn coverage_error_classes_never_suppress_escalation() {
    let owners = coverage_test_owners();
    let complete = |active: Vec<ActiveThreadTask>| {
        let mut readback = ThreadReadback::new(10777, LookupState::Available);
        readback.pages_fetched = 1;
        readback.active_tasks = active;
        readback
    };
    // #26206 invalid_reference: reference_valid=false cannot cover.
    let mut invalid_reference = owners[..4].to_vec();
    invalid_reference.push(coverage_test_task(
        1006,
        "running",
        "contract-sanitized-open",
        "local",
        "dcdn-archive",
        false,
        "dcdn-archive",
    ));
    assert_eq!(
        evaluate_acceptance_coverage(
            &coverage_test_items(Some(("dcdn-archive", "#1006"))),
            &complete(invalid_reference),
            None,
            None,
        ),
        CoverageVerdict::Uncovered
    );
    // #26206 untyped_text_reference: prose reference cannot establish coverage.
    let mut untyped = owners[..4].to_vec();
    untyped.push(coverage_test_task(
        1006,
        "running",
        "contract-sanitized-open",
        "local",
        "dcdn-archive",
        true,
        "dcdn-archive",
    ));
    assert_eq!(
        evaluate_acceptance_coverage(
            &coverage_test_items(Some(("dcdn-archive", "stale-confirmation"))),
            &complete(untyped),
            None,
            None,
        ),
        CoverageVerdict::Uncovered
    );
    // #26206 wrong_contract: a different contract cannot cover.
    let mut wrong_contract = owners[..4].to_vec();
    wrong_contract.push(coverage_test_task(
        1010,
        "running",
        "contract-other",
        "local",
        "dcdn-archive",
        true,
        "dcdn-archive",
    ));
    assert_eq!(
        evaluate_acceptance_coverage(
            &coverage_test_items(Some(("dcdn-archive", "#1010"))),
            &complete(wrong_contract),
            None,
            None,
        ),
        CoverageVerdict::Uncovered
    );
    // #26206 wrong_scope: a task scoped to off-arm cannot cover dcdn-archive.
    let mut wrong_scope = owners[..4].to_vec();
    wrong_scope.push(coverage_test_task(
        1011,
        "running",
        "contract-sanitized-open",
        "local",
        "off-arm",
        true,
        "off-arm",
    ));
    assert_eq!(
        evaluate_acceptance_coverage(
            &coverage_test_items(Some(("dcdn-archive", "#1011"))),
            &complete(wrong_scope),
            None,
            None,
        ),
        CoverageVerdict::Uncovered
    );
}

#[test]
fn lookup_total_timeout_and_review_count_are_explicit_unknown() {
    let expired = Instant::now() - Duration::from_secs(1);
    let mut fetched = false;
    let readback = read_thread_pages_until(
        &["https://mailbox.example.com".to_string()],
        10777,
        9999,
        expired,
        |_| {
            fetched = true;
            Ok((200, "{}".to_string()))
        },
    );
    assert!(!fetched, "expired deadline must fail before spawning a fetch");
    assert_eq!(readback.lookup_state, LookupState::Unavailable);
    assert_eq!(readback.pages_fetched, 0);
    assert_eq!(readback.detail.as_deref(), Some("total timeout"));
    assert_eq!(readback.reported_review_count(), -1);
    let cfg = Config::default();
    assert!(fetch_http_body_until(&cfg, "https://mailbox.invalid", expired).is_err());
    let future = Instant::now() + Duration::from_secs(30);
    let transport = read_thread_pages_until(
        &["https://mailbox.example.com".to_string()],
        10777,
        9999,
        future,
        |_| Err(()),
    );
    assert_eq!(transport.lookup_state, LookupState::Unavailable);
    assert_eq!(transport.detail.as_deref(), Some("transport error"));
    assert_eq!(transport.reported_review_count(), -1);
    let incomplete = ThreadReadback::new(10777, LookupState::Incomplete);
    assert_eq!(incomplete.reported_review_count(), -1);
    let mut complete = ThreadReadback::new(10777, LookupState::Available);
    complete.pages_fetched = 2;
    complete.review_count = 3;
    assert_eq!(complete.reported_review_count(), 3);
}

#[test]
fn approval_msg_granted_filters_pending_approval_seed() {
    let mut readback = ThreadReadback::new(10777, LookupState::Available);
    readback.pages_fetched = 1;
    readback.queued_lead_msgs.push(QueuedLeadMsg {
        id: 18532,
        reply_to: Some(16691),
        body: "审批申请：候选 bundle 隔离暂存、只读访问及独占测量租约。审批状态：待审批。".into(),
    });
    assert_eq!(readback.pending_approval_msg_ids(), vec![18532]);
    readback.lead_directives.push((
        32984,
        "@opencode [APPROVED #32965 · source-host-allocation-receipt (#18532)] 操作员已批准".into(),
    ));
    assert!(readback.approval_msg_granted(18532));
    assert!(!readback.approval_msg_granted(99999));
    assert!(readback.pending_approval_msg_ids().is_empty());
}

#[test]
fn indirect_known_task_reference_covers_and_invalid_fails_closed() {
    let output = "```relay-contract\n\
- [ ] source-host-allocation-receipt (env: #18532 @lead) — queued attempts=0；四项资源字段仍缺。\n\
- [ ] final-switchable-worker-manifest (env: #24911 @fd) — queued；等待 fd 最终清单。\n\
```\n";
    let items = parse_contract_items(output);
    let item = items.iter().find(|i| i.id == "final-switchable-worker-manifest").expect("item");
    let carrier = ActiveThreadTask {
        id: 32962,
        state: "queued".into(),
        body: "接 #26782/#32053 缺口，沿既有 #20989/#24911 与 MR !1435，不另开任务或 MR。".into(),
        owners: Vec::new(),
    };
    let mut readback = ThreadReadback::new(10777, LookupState::Available);
    readback.pages_fetched = 1;
    readback.active_tasks = vec![carrier.clone()];
    readback.done_task_ids = vec![24911];
    let cross = CrossThreadReadback {
        lookup_state: LookupState::Available,
        active_tasks: vec![ActiveThreadTask {
            id: 40000,
            state: "running".into(),
            body: "cross thread carrier".into(),
            owners: Vec::new(),
        }],
        detail: None,
    };
    assert_eq!(readback.known_task_ids(None), vec![32962, 24911]);
    assert_eq!(readback.known_task_ids(Some(&cross)), vec![32962, 24911, 40000]);
    assert!(task_covers_contract_item_with_known(item, &carrier, &[24911]));
    assert!(!task_covers_contract_item_with_known(item, &carrier, &[]));
    // Invalid head reference fails closed even though the carrier cites a known task.
    let invalid = ContractItem {
        head: format!("{} (env: #99999 @fd)", item.id),
        ..item.clone()
    };
    assert!(!task_covers_contract_item_with_known(&invalid, &carrier, &[24911]));
    // Environment conflict still rejects an otherwise valid indirect reference.
    let prod_item = ContractItem {
        head: format!("{} (env: prod #24911)", item.id),
        ..item.clone()
    };
    let local_carrier = ActiveThreadTask {
        id: 32962,
        state: "queued".into(),
        body: "local offline continuation referencing #24911".into(),
        owners: Vec::new(),
    };
    assert!(!task_covers_contract_item_with_known(&prod_item, &local_carrier, &[24911]));
}

#[test]
fn downstream_and_unrecoverable_defer_only_unowned_untyped_items() {
    let output = "```relay-contract\n\
- [ ] first (env: batch) — 待交付\n\
- [ ] downstream-item (env: batch) — unknown，阻塞于上两项；未计时\n\
- [ ] dcdn (env: snapshot) — 原快照与 26 条查询不可恢复，不用 TLB 替代\n\
- [ ] typed-downstream (contract_id=c1 environment=batch scope=typed-downstream) — 阻塞于上两项\n\
- [ ] typed-dcdn (contract_id=c1 environment=snapshot scope=typed-dcdn) — 原快照不可恢复\n\
```\n";
    let items = parse_contract_items(output);
    let class_of = |items: &[ContractItem], readback: &ThreadReadback, id: &str| {
        classify_contract_items_in_readback(items, readback)
            .into_iter()
            .find(|c| c.id == id)
            .expect("classified item")
            .label
    };
    let mut readback = ThreadReadback::new(10777, LookupState::Available);
    readback.pages_fetched = 1;
    readback.active_tasks = vec![ActiveThreadTask {
        id: 32984,
        state: "running".into(),
        body: "first item carrier".into(),
        owners: Vec::new(),
    }];
    assert_eq!(class_of(&items, &readback, "first"), "covered");
    assert_eq!(class_of(&items, &readback, "downstream-item"), "operator-deferred");
    assert_eq!(class_of(&items, &readback, "dcdn"), "operator-deferred");
    assert_eq!(class_of(&items, &readback, "typed-downstream"), "uncovered");
    assert_eq!(class_of(&items, &readback, "typed-dcdn"), "uncovered");
    // Before prior items are satisfied, downstream prose stays actionable.
    let mut bare = ThreadReadback::new(10777, LookupState::Available);
    bare.pages_fetched = 1;
    assert_eq!(class_of(&items, &bare, "first"), "uncovered");
    assert_eq!(class_of(&items, &bare, "downstream-item"), "uncovered");
    assert_eq!(class_of(&items, &bare, "dcdn"), "operator-deferred");
    // An active carrier that names an untyped unrecoverable item still owns it.
    let mut owned = ThreadReadback::new(10777, LookupState::Available);
    owned.pages_fetched = 1;
    owned.active_tasks = vec![
        ActiveThreadTask {
            id: 32984,
            state: "running".into(),
            body: "first item carrier".into(),
            owners: Vec::new(),
        },
        ActiveThreadTask {
            id: 38089,
            state: "running".into(),
            body: "original DCDN 保持 unknown（外部不可恢复），不派替代样本".into(),
            owners: Vec::new(),
        },
    ];
    assert_eq!(class_of(&items, &owned, "dcdn"), "covered");
    assert_eq!(
        evaluate_acceptance_coverage(&items, &owned, None, None),
        CoverageVerdict::Uncovered,
        "typed items without carriers must still keep escalation"
    );
}

#[test]
fn direct_recipient_requires_single_named_agent() {
    assert!(is_direct_recipient("opencode", &["opencode".to_string()]));
    assert!(!is_direct_recipient("opencode", &["opencode".to_string(), "se".to_string()]));
    assert!(!is_direct_recipient("opencode", &[]));
}

/// report #32739 / L1 review #32741: 9 contract items (3 closed / 6 open),
/// zero `relay-dispatch`/`relay-wait`/`relay-approve`/`relay-blocker`
/// blocks. The default page (201 msgs / 35 reviews / has_more=true) plus
/// `curl -m 3` rc=28 folded into `(active=[], review_count=0)`. Full
/// pagination with MR !1435 matching (#17894/#32924), the queued `@lead`
/// approval chain (#18532/#28035/#32595), and external-owner unrecoverable
/// `original-DCDN` must cover all six open items and suppress L1/SOTA;
/// partial coverage, promoted executable items, default-page omissions, and
/// failed reads must still escalate or stay explicit unknown.
#[test]
fn report_32739_mr_approval_external_coverage_and_timeout_unknown() {
    let items = parse_contract_items(REPORT_32739.body);
    assert_eq!(items.len(), 9);
    let open: Vec<&str> = items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).collect();
    assert_eq!(
        open,
        vec![
            "effective-off-arm-merged",
            "source-host-allocation-receipt",
            "final-switchable-worker-manifest",
            "candidate-process-read-106",
            "paired-performance-and-ablations",
            "original-DCDN",
        ]
    );
    assert_eq!(items.iter().filter(|i| i.done).count(), 3);
    assert!(items.iter().all(|i| !i.human_approved && !i.approval_card));
    assert_eq!(REPORT_32739.body.matches("```relay-contract").count(), 1);
    for tag in ["relay-dispatch", "relay-wait", "relay-approve", "relay-blocker"] {
        assert!(
            !REPORT_32739.body.contains(&format!("```{}", tag)),
            "report #32739 has no {} block",
            tag
        );
    }

    let task_body = |id: i64| -> &'static str {
        REPORT_32739.tasks.iter().find(|(tid, _, _)| *tid == id).expect("fixture task").2
    };
    let lead_body = |id: i64| -> &'static str {
        REPORT_32739.queued_lead.iter().find(|(mid, _, _)| *mid == id).expect("fixture lead").2
    };
    // MR !1435 matching: neither #17894 nor #32924 repeats the item slug.
    let effective = items.iter().find(|i| i.id == "effective-off-arm-merged").expect("effective item");
    for carrier_id in [17894, 32924] {
        let carrier = ActiveThreadTask {
            id: carrier_id,
            state: if carrier_id == 17894 { "running".into() } else { "queued".into() },
            body: task_body(carrier_id).into(),
            owners: Vec::new(),
        };
        assert!(!task_names_item_id(&carrier.body, "effective-off-arm-merged"));
        assert!(task_covers_contract_item_with_known(effective, &carrier, &[17894, 32924]));
    }
    // An invalid cited task id fails closed even when the MR matches.
    let invalid_mr = ContractItem {
        head: format!("{} (MR !1435 / #99999)", effective.id),
        ..effective.clone()
    };
    let fd_carrier = ActiveThreadTask {
        id: 17894,
        state: "running".into(),
        body: task_body(17894).into(),
        owners: Vec::new(),
    };
    assert!(!task_covers_contract_item_with_known(&invalid_mr, &fd_carrier, &[17894, 32924]));
    // Environment conflict still rejects MR matching.
    let prod_mr = ContractItem {
        head: format!("{} (env: prod MR !1435)", effective.id),
        ..effective.clone()
    };
    let local_carrier = ActiveThreadTask {
        id: 17894,
        state: "running".into(),
        body: format!("local offline {}", task_body(17894)),
        owners: Vec::new(),
    };
    assert!(!task_covers_contract_item_with_known(&prod_mr, &local_carrier, &[17894, 32924]));
    // Without the MR citation the two carriers no longer cover the item.
    let no_mr_body = task_body(17894).replace("MR !1435", "待定变更");
    let no_mr_carrier = ActiveThreadTask {
        id: 17894,
        state: "running".into(),
        body: no_mr_body,
        owners: Vec::new(),
    };
    assert!(!task_covers_contract_item_with_known(effective, &no_mr_carrier, &[17894, 32924]));

    let fixture_readback = || {
        let mut rb = ThreadReadback::new(32739, LookupState::Available);
        rb.pages_fetched = 2;
        rb.active_tasks = REPORT_32739
            .tasks
            .iter()
            .map(|(id, state, body)| ActiveThreadTask {
                id: *id,
                state: (*state).into(),
                body: (*body).into(),
                owners: Vec::new(),
            })
            .collect();
        rb.queued_lead_msgs = REPORT_32739
            .queued_lead
            .iter()
            .map(|(id, reply_to, body)| QueuedLeadMsg {
                id: *id,
                reply_to: *reply_to,
                body: (*body).into(),
            })
            .collect();
        rb.done_task_ids = REPORT_32739.done_tasks.to_vec();
        rb.reports = REPORT_32739
            .reports
            .iter()
            .map(|(id, reply_to, has_wait)| ThreadReportRef {
                id: *id,
                reply_to: *reply_to,
                has_wait: *has_wait,
                approval_cards: Vec::new(),
                items: Vec::new(),
            })
            .collect();
        rb
    };
    let full_fixture = fixture_readback();
    assert_eq!(full_fixture.pending_approval_msg_ids(), vec![18532, 28035, 32595]);
    let pending_owner = pending_resource_owner_ids(&items, &full_fixture);
    assert_eq!(pending_owner, vec![18532]);
    assert_eq!(
        resource_owner_pending_note(&pending_owner).as_deref(),
        Some("resource-owner pending (not execution coverage): #18532")
    );
    assert_eq!(
        evaluate_acceptance_coverage(&items, &full_fixture, None, None),
        CoverageVerdict::Covered(vec![17894, 24911, 20989])
    );
    let classes: Vec<(String, &'static str)> = classify_open_contract_items(&items, &full_fixture)
        .into_iter()
        .map(|(id, disposition)| (id, disposition.class))
        .collect();
    let class_of = |id: &str| classes.iter().find(|(item_id, _)| item_id == id).expect("class").1;
    assert_eq!(class_of("effective-off-arm-merged"), "covered");
    assert_eq!(class_of("source-host-allocation-receipt"), "external-owner");
    assert_eq!(class_of("final-switchable-worker-manifest"), "covered");
    assert_eq!(class_of("paired-performance-and-ablations"), "covered");
    assert_eq!(class_of("original-DCDN"), "external-owner");
    let labels = classify_contract_items_in_readback(&items, &full_fixture);
    let label_of = |id: &str| labels.iter().find(|c| c.id == id).expect("label").label;
    assert_eq!(label_of("candidate-process-read-106"), "operator-deferred");
    assert_eq!(label_of("source-host-allocation-receipt"), "operator-deferred");
    assert_eq!(label_of("original-DCDN"), "operator-deferred");

    let mut cfg = Config::default();
    cfg.name = "flowkit".into();
    cfg.agent_tier = "standard".into();
    cfg.l1_review_agent = "opencode".into();
    cfg.escalation_agent = "gpt".into();
    let t = Task {
        id: 31718,
        from: "e2e".into(),
        kind: "task".into(),
        body: "report #32739".into(),
        reply_to: 0,
        depth: 1,
        chain: vec!["gpt".into(), "flowkit".into()],
        cancel: Arc::new(CancelHandle::new()),
    };
    let clean = RunResult {
        output: REPORT_32739.body.to_string(),
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
        error_detail: String::new(),
        stderr_tail: String::new(),
        trace_tail: String::new(),
    };
    let gate = escalation_gate_state(false, None, open.len(), None, 0);
    assert!(gate.pending_obligation);
    assert!(escalation_target_tiered(&cfg, &t, &["gpt".into(), "flowkit".into()], &clean, false, open.len(), false).is_none());
    assert!(escalation_target_tiered(&cfg, &t, &["gpt".into(), "flowkit".into()], &clean, true, open.len(), false).is_some());

    // Default page: 35 reviews, five newer carriers; #24911/#18532/#28035
    // live outside the 201-message page (ids < min_nonroot 25520).
    let task_msg = |id: i64, state: &str| {
        format!(
            r#"{{"id":{},"kind":"task","state":"{}","body":"{}"}}"#,
            id,
            state,
            task_body(id)
        )
    };
    let lead_msg = |id: i64, reply_to: i64| {
        format!(
            r#"{{"id":{},"from":"flowkit","kind":"msg","state":"queued","to":["@lead"],"reply_to":{},"body":"{}"}}"#,
            id,
            reply_to,
            lead_body(id)
        )
    };
    let mut page1_msgs: Vec<String> = vec![r#"{"id":10777,"kind":"msg","state":"done","body":"root"}"#.into()];
    for i in 0..35 {
        page1_msgs.push(format!(
            r#"{{"id":{},"kind":"review","state":"done","body":"prior review"}}"#,
            36000 + i
        ));
    }
    for (id, state) in [(17894, "running"), (32924, "queued"), (20989, "running"), (30658, "queued"), (29077, "queued")] {
        page1_msgs.push(task_msg(id, state));
    }
    let page1 = format!(r#"{{"root":10777,"has_more":true,"messages":[{}]}}"#, page1_msgs.join(","));
    let mut page2_msgs: Vec<String> = vec![r#"{"id":10777,"kind":"msg","state":"done","body":"root"}"#.into()];
    page2_msgs.push(task_msg(24911, "queued"));
    page2_msgs.push(lead_msg(18532, 16691));
    page2_msgs.push(lead_msg(28035, 18532));
    page2_msgs.push(lead_msg(32595, 28035));
    for id in [25251, 17105, 26782, 26947, 20576] {
        page2_msgs.push(format!(r#"{{"id":{},"kind":"task","state":"done","body":"done"}}"#, id));
    }
    page2_msgs.push(r#"{"id":31381,"kind":"report","state":"done","reply_to":25251,"body":"timeout"}"#.into());
    let page2 = format!(r#"{{"root":10777,"has_more":false,"messages":[{}]}}"#, page2_msgs.join(","));

    let urls = vec!["https://mailbox.example.com".to_string()];
    let future = Instant::now() + Duration::from_secs(30);
    let full = read_thread_pages_until(&urls, 10777, 31718, future, |url| {
        if url.contains("before=17894") {
            Ok((200, page2.clone()))
        } else {
            Ok((200, page1.clone()))
        }
    });
    assert_eq!(full.lookup_state, LookupState::Available);
    assert!(full.is_complete());
    assert_eq!(full.pages_fetched, 2);
    assert_eq!(full.review_count, 35);
    assert_eq!(full.reported_review_count(), 35);
    assert_eq!(full.pending_approval_msg_ids(), vec![18532, 28035, 32595]);
    assert_eq!(
        full.active_tasks.iter().map(|task| task.id).collect::<Vec<_>>(),
        vec![17894, 32924, 20989, 30658, 29077, 24911]
    );
    assert_eq!(
        evaluate_acceptance_coverage(&items, &full, None, None),
        CoverageVerdict::Covered(vec![17894, 24911, 20989])
    );
    assert!(!auto_review_permitted(full.is_complete(), full.review_count >= MAX_THREAD_AUTO_REVIEWS));

    // Timeout / transport / non-2xx / non-JSON / truncated reads are
    // explicit unknown and never clear review_count to an authoritative 0.
    let expired = Instant::now() - Duration::from_secs(1);
    let mut fetched = false;
    let timed_out = read_thread_pages_until(&urls, 10777, 31718, expired, |_| {
        fetched = true;
        Ok((200, page1.clone()))
    });
    assert!(!fetched, "expired deadline must fail before spawning a fetch");
    assert_eq!(timed_out.lookup_state, LookupState::Unavailable);
    assert_eq!(timed_out.pages_fetched, 0);
    assert_eq!(timed_out.detail.as_deref(), Some("total timeout"));
    assert_eq!(timed_out.reported_review_count(), -1);
    assert_ne!(timed_out.reported_review_count(), timed_out.review_count as i64);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &timed_out, None, None),
        CoverageVerdict::LookupUnavailable
    );
    assert!(!auto_review_permitted(true, false));

    let partial = read_thread_pages_until(&urls, 10777, 31718, future, |url| {
        if url.contains("before=17894") {
            Err(())
        } else {
            Ok((200, page1.clone()))
        }
    });
    assert_eq!(partial.lookup_state, LookupState::Unavailable);
    assert_eq!(partial.pages_fetched, 1);
    assert_eq!(partial.review_count, 35);
    assert_eq!(partial.reported_review_count(), -1);
    assert_eq!(
        evaluate_acceptance_coverage(&items, &partial, None, None),
        CoverageVerdict::LookupUnavailable
    );

    let truncated_body = page1[..page1.len() / 2].to_string();
    assert!(response_structurally_truncated(&truncated_body));
    for (status, body, expected) in [
        (503u16, "down".to_string(), CoverageVerdict::LookupUnavailable),
        (200u16, "<html>gateway error</html>".to_string(), CoverageVerdict::LookupUnavailable),
        (200u16, truncated_body, CoverageVerdict::ReadbackIncomplete),
    ] {
        let rb = read_thread_pages_until(&urls, 10777, 31718, future, |_| Ok((status, body.clone())));
        assert_eq!(rb.reported_review_count(), -1);
        assert_eq!(evaluate_acceptance_coverage(&items, &rb, None, None), expected);
    }

    // Default-page-only view: approval chain present, #24911 omitted ->
    // manifest item uncovered and the report still escalates.
    let mut default_page = ThreadReadback::new(32739, LookupState::Available);
    default_page.pages_fetched = 1;
    default_page.review_count = 35;
    default_page.active_tasks = full_fixture
        .active_tasks
        .iter()
        .filter(|task| task.id != 24911)
        .cloned()
        .collect();
    default_page.queued_lead_msgs = full_fixture.queued_lead_msgs.clone();
    default_page.done_task_ids = full_fixture.done_task_ids.clone();
    assert_eq!(evaluate_acceptance_coverage(&items, &default_page, None, None), CoverageVerdict::Uncovered);
    assert_eq!(
        unowned_open_contract_items_in_readback(&items, &default_page)
            .iter()
            .map(|i| i.id.as_str())
            .collect::<Vec<_>>(),
        vec!["final-switchable-worker-manifest", "candidate-process-read-106"]
    );

    // Partial coverage: dropping the queued approval chain leaves
    // source-host-allocation-receipt uncovered.
    let mut no_approval = fixture_readback();
    no_approval.queued_lead_msgs.clear();
    assert_eq!(evaluate_acceptance_coverage(&items, &no_approval, None, None), CoverageVerdict::Uncovered);
    assert!(unowned_open_contract_items_in_readback(&items, &no_approval)
        .iter()
        .any(|i| i.id == "source-host-allocation-receipt"));
    // A granted approval no longer defers the resource-owner item.
    let mut granted = fixture_readback();
    granted.lead_directives.push((
        32984,
        "@flowkit [APPROVED #32965 · source-host-allocation-receipt (#18532)] 操作员已批准".into(),
    ));
    assert!(granted.pending_approval_msg_ids().is_empty());
    assert_eq!(evaluate_acceptance_coverage(&items, &granted, None, None), CoverageVerdict::Uncovered);

    // Dropping the MR !1435 carriers leaves effective-off-arm-merged
    // uncovered; terminal carriers stay terminal and cannot cover.
    let mut no_mr = fixture_readback();
    no_mr.active_tasks.retain(|task| task.id != 17894 && task.id != 32924);
    assert_eq!(evaluate_acceptance_coverage(&items, &no_mr, None, None), CoverageVerdict::Uncovered);
    assert!(unowned_open_contract_items_in_readback(&items, &no_mr)
        .iter()
        .any(|i| i.id == "effective-off-arm-merged"));
    let mut terminal_mr = fixture_readback();
    terminal_mr.active_tasks.retain(|task| task.id != 17894 && task.id != 32924);
    terminal_mr.done_task_ids.extend([17894, 32924]);
    assert_eq!(evaluate_acceptance_coverage(&items, &terminal_mr, None, None), CoverageVerdict::Uncovered);

    // A report that drops the MR citation no longer covers the item.
    let no_mr_report = REPORT_32739
        .body
        .replace("effective-off-arm-merged (MR !1435)", "effective-off-arm-merged (env: d2)");
    let no_mr_items = parse_contract_items(&no_mr_report);
    assert_eq!(evaluate_acceptance_coverage(&no_mr_items, &full_fixture, None, None), CoverageVerdict::Uncovered);
    let invalid_ref_report = REPORT_32739
        .body
        .replace("effective-off-arm-merged (MR !1435)", "effective-off-arm-merged (MR !1435 / #99999)");
    assert_eq!(
        evaluate_acceptance_coverage(&parse_contract_items(&invalid_ref_report), &full_fixture, None, None),
        CoverageVerdict::Uncovered
    );

    // A promoted original-DCDN (bare unknown, no unrecoverable/external
    // owner wording) is executable and must escalate.
    let original_line = "- [ ] original-DCDN (env: 原快照) — unknown，原快照与 26 条查询不可恢复；external owner（Lark task 03774c39 todo）。";
    let promoted_line = "- [ ] original-DCDN (env: 原快照) — unknown（Lark task 03774c39 todo）。";
    let promoted_report = REPORT_32739.body.replace(original_line, promoted_line);
    assert_ne!(promoted_report, REPORT_32739.body);
    let promoted_items = parse_contract_items(&promoted_report);
    assert_eq!(evaluate_acceptance_coverage(&promoted_items, &full_fixture, None, None), CoverageVerdict::Uncovered);
    assert!(unowned_open_contract_items_in_readback(&promoted_items, &full_fixture)
        .iter()
        .any(|i| i.id == "original-DCDN"));
    // A structured human-authorization relay-blocker bound to the promoted
    // item still suppresses; an unbound/garbage item does not.
    let blocked_report = format!(
        "{}\n```relay-blocker\nkind: human-authorization\ntarget: item:original-DCDN\nowner: external-owner\nreason: original snapshot is unrecoverable\n```\n",
        promoted_report
    );
    let blocked_items = parse_contract_items(&blocked_report);
    assert!(blocked_items.iter().find(|i| i.id == "original-DCDN").expect("item").human_approved);
    assert_eq!(
        evaluate_acceptance_coverage(&blocked_items, &full_fixture, None, None),
        CoverageVerdict::Covered(vec![17894, 24911, 20989])
    );
    let garbage_report = format!(
        "{}\n```relay-contract\n- [ ] unowned-executable (env: d2) — unknown\n```\n",
        REPORT_32739.body
    );
    let garbage_items = parse_contract_items(&garbage_report);
    assert_eq!(evaluate_acceptance_coverage(&garbage_items, &full_fixture, None, None), CoverageVerdict::Uncovered);
}

#[test]
fn todo_gate_parses_open_items_and_filters_closed_or_review_sla() {
    let out = r#"{"ok":true,"todos":[
        {"id":"61666:ci_mr","category":"ci_mr","priority":"P0","agent":"fd","title":"CI pending","evidence":"build still running","suggestedPrompt":"check CI","lifecycle":"open"},
        {"id":"61666:review_sla","category":"review_sla","priority":"P0","agent":"opencode","title":"SLA","evidence":"late","suggestedPrompt":"escalate","lifecycle":"open"},
        {"id":"61666:done","category":"e2e","priority":"P1","agent":"fd","title":"done","evidence":"ok","suggestedPrompt":"none","lifecycle":"done"},
        {"id":"61666:active","category":"seed_rollout","priority":"P1","agent":"fd","title":"running","evidence":"active","suggestedPrompt":"wait","lifecycle":"running"}
    ]}"#;
    let items = parse_todo_gate_output(out);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "61666:ci_mr");
    assert_eq!(items[0].category, "ci_mr");
    assert_eq!(items[0].suggested_prompt, "check CI");
}

#[test]
fn todo_review_agent_selection_prefers_l1_and_never_self() {
    assert_eq!(pick_todo_review_agent("opencode", "flowkit", "fd"), Some("opencode".into()));
    assert_eq!(pick_todo_review_agent("", "flowkit", "fd"), Some("flowkit".into()));
    assert_eq!(pick_todo_review_agent("fd", "flowkit", "fd"), Some("flowkit".into()));
    assert_eq!(pick_todo_review_agent("", "", "fd"), None);
    assert_eq!(pick_todo_review_agent("fd", "fd", "fd"), None);
}

#[test]
fn report_pending_continuation_catches_waiting_next_step_and_rejects_policy_notes() {
    let r64047 = "基线已完成；新版本安装脚本就绪。\n\n继续等待构建完成，完成后自动继续合并、部署与验证。";
    let ev = report_pending_continuation(r64047).expect("64047 pending wording must trigger continuation");
    assert!(ev.contains("完成后自动继续"), "evidence: {}", ev);
    let r65689 = "- MR 已合并。\n- 待 8482 完成：以 16GiB 部署种子，观测 01:00 整点边界并复核 lag/CPU/RSS，确认不再停滞。";
    assert!(report_pending_continuation(r65689).is_some(), "65689 pending next step must trigger continuation");
    let r64065 = "- Pre-merge CI is running. I will merge once pre-merge checks are green and report the merged SHA.";
    assert!(report_pending_continuation(r64065).is_some(), "English future wait must trigger continuation");
    assert!(report_pending_continuation("- 已合并后删除远端临时分支；无待修复 CI、无部署；按策略不轮询 post-merge 检查。").is_none());
    assert!(report_pending_continuation("全部完成，无下一步。").is_none());
    assert!(report_pending_continuation("```text\n等待构建完成，完成后部署\n```\n代码块里的示例不触发。").is_none());
}

#[test]
fn report_pending_continuation_ignores_clean_completion() {
    let clean = "PASS — 只读复核完成，无待处理动作。";
    assert!(report_pending_continuation(clean).is_none());
    let structured = "等待外部 CI，已注册 relay-wait 并注明 timeout=7200s。";
    assert!(report_pending_continuation(structured).is_none(), "a bare wait note with no future action need not duplicate structured relay-wait");
}

#[test]
fn todo_gate_catches_64047_pending_ci_through_todo_module() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let task = Task {
        id: 61666,
        from: "lead".into(),
        kind: "task".into(),
        body: "@fd 基于 #61436 继续：\n- 及时提交相关mr，默认值要最佳。\n- 然后通过种子节点发布，测试，输出报告。".into(),
        reply_to: 0,
        depth: 0,
        chain: vec![],
        cancel: Arc::new(CancelHandle::new()),
    };
    let narrative = "当前状态：\n\n- FDB MR !1442 已合并（`825cae62`），CI 9 项全部通过。\n- SE pin MR !3166 的 6/7 项 pre-merge 检查通过；`Jenkins Coverage Gate`（build 4952）仍在运行。\n\n继续等待构建完成，完成后自动继续合并、部署与验证。";
    let provisional = format!(
        "{{\"v\":1,\"status\":\"ok\",\"narrative\":{},\"trace\":[],\"notes\":[\"session: t58168 (x)\"]}}",
        json_string(narrative)
    );
    let items = evaluate_todo_gate("fd", &task, &provisional).expect("todo module evaluates #64047 shape");
    assert!(
        items.iter().any(|i| i.id == "61666:ci_mr" && i.category == "ci_mr" && i.lifecycle == "open"),
        "expected open ci_mr Todo from canonical module, got {:?}", items
    );
    let prompt = todo_review_prompt("fd", task.id, 64047, &items);
    assert!(prompt.starts_with("[todo-confirmation review]"));
    assert!(prompt.contains("61666:ci_mr"), "prompt must carry the heuristic todo id: {}", prompt);
    assert!(prompt.contains("VERDICT: PASS") && prompt.contains("VERDICT: FAIL"));
    assert!(prompt.contains("pre-merge CI"));
    assert!(!prompt.contains("automatic continuation"), "todo must be confirmed by review, not auto-continued: {}", prompt);
}

#[test]
fn report_pending_continuation_ignores_evidence_headings_inline_code_and_clean_closures() {
    // Feedback 0027: closure sentence using "待办已完成...收口" is not pending work.
    assert!(report_pending_continuation("**结论：#65886 的 ci_mr 待办已完成验收收口。").is_none());
    // Feedback 0031/0033: evidence/topic headings containing Todo/待办 are not pending headings.
    assert!(report_pending_continuation("## Todo gate 回归探针\n复现通过。").is_none());
    assert!(report_pending_continuation("## 上轮 todo 仍 open 的根因\n已修复并验证。").is_none());
    // Feedback 0034/0035: inline-code `!1664` must not split into a fake `#70504` heading.
    assert!(report_pending_continuation("#70504 的陈旧 ci_mr 待办已闭环：关联 MR `tide/gateway` `!1664` 已 merge。").is_none());
    // Real pending headings and sentences still fire.
    assert!(report_pending_continuation("## 下一步\n部署并观测。").is_some());
    assert!(report_pending_continuation("等待构建完成，完成后部署。").is_some());
}

#[test]
fn report_payload_bounds_trace_and_docs_and_lints_mixed_unit_charts() {
    let big_trace = (0..120).map(|i| format!("+{}s -> bash · step {} {}", i, i, "x".repeat(200))).collect::<Vec<_>>().join("\n");
    let big_doc = worktree::DocAttachment {
        path: "docs/report.md".into(),
        content: "A".repeat(40_000),
        truncated: false,
    };
    let r = RunResult {
        output: "Done.\n```relay-chart\n{\"type\":\"bar\",\"title\":\"CPU vs 16GiB RSS\",\"unit\":\"ratio\"}\n```".into(),
        trace_tail: big_trace,
        stderr_tail: String::new(),
        error_detail: String::new(),
        succeeded: true,
        timed_out: false,
        cancelled: false,
        spawn_error: None,
    };
    let js = report_json_with_diff("flowkit", &r, &[], None, &[big_doc]);
    assert!(js.len() < 20_000, "bounded report must stay compact, got {} bytes", js.len());
    assert!(js.contains("trace trimmed"), "oversized trace must record trim marker");
    assert!(js.contains("\"truncated\":true"), "oversized doc must be marked truncated");
    assert!(js.contains("pre-emit chart-lint"), "mixed CPU/GiB chart must trigger pre-emit lint note");
}

#[test]
fn cross_domain_drift_detects_cdn_tlb_contamination() {
    let tlb_root = "@fd tlb 集群3个区域升级完成，验证 query-selection-cache";
    let cdn_child = "Root-cause and fix the CDN seed 16GiB validation regression";
    assert!(detect_cross_domain_drift(tlb_root, cdn_child).is_some());
    let tlb_child = "Verify TLB rowCache proof-budget accounting";
    assert!(detect_cross_domain_drift(tlb_root, tlb_child).is_none());
}

#[test]
fn wait_policy_parses_checkpoint_tracks_yields_and_guards_thrashing() {
    let out = "Waiting on hourly boundary.\n```relay-wait\ncheck: test -f /tmp/done\ntimeout: 3600\ncheckpoint: branch=fix-cache commit=abc123 next=run bench\nresume: Collect final numbers\n```\n";
    let w = parse_wait_spec(out).expect("parse relay-wait with checkpoint");
    assert_eq!(w.interval_secs, 60, "default interval should be 60s");
    assert_eq!(w.checkpoint, "branch=fix-cache commit=abc123 next=run bench");

    assert_eq!(extract_wait_yield_count("normal task body"), 0);
    assert_eq!(extract_wait_yield_count("@se [relay-wait settled for #90184] ok"), 1);
    assert_eq!(extract_wait_yield_count("@se [relay-wait settled for #90331 (yield #3)] ok"), 3);

    let cold_msg = format_wait_settle_body("se", 90331, "timer elapsed (600s)", &w, 600, 3, 300, 3);
    assert!(cold_msg.contains("(yield #3)"), "{}", cold_msg);
    assert!(cold_msg.contains("context_cache: cold after 600s"), "{}", cold_msg);
    assert!(cold_msg.contains("final yield (3/3)"), "{}", cold_msg);
    assert!(cold_msg.contains("Checkpoint:\nbranch=fix-cache"), "{}", cold_msg);

    let warm_msg = format_wait_settle_body("se", 90331, "check succeeded in 45s", &w, 45, 1, 300, 3);
    assert!(warm_msg.contains("context_cache: warm (45s"), "{}", warm_msg);
    assert!(!warm_msg.contains("final yield"), "{}", warm_msg);

    // Consecutive yield cap refuses to spawn a 2nd watcher when max_consecutive_waits=1 (owner-first).
    let (cfg, mut log, log_path) = wait_test_cfg("yield-cap");
    let watchers = Arc::new(AtomicUsize::new(0));
    let cancels = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let server_idx = Arc::new(AtomicUsize::new(0));
    let mut notes = Vec::new();
    let refused = schedule_relay_wait_with_yields(
        out,
        false,
        &cfg,
        7099,
        7099,
        1,
        1,
        "se".into(),
        std::env::temp_dir().to_string_lossy().into_owned(),
        &watchers,
        &cancels,
        &server_idx,
        &mut log,
        &mut notes,
    );
    assert!(!refused, "must refuse yield once consecutive yield cap is reached");
    assert_eq!(watchers.load(Ordering::SeqCst), 0);
    assert!(notes.iter().any(|n| n.contains("consecutive yield limit (1/1)")), "{:?}", notes);

    // Short yield (<300s) emits a wait_policy note advising in-turn wait.
    let mut short_notes = Vec::new();
    let short_out = "```relay-wait\nafter: 45\nresume: check\n```";
    let ok = schedule_relay_wait_with_yields(
        short_out,
        false,
        &cfg,
        7100,
        7100,
        1,
        0,
        "se".into(),
        std::env::temp_dir().to_string_lossy().into_owned(),
        &watchers,
        &cancels,
        &server_idx,
        &mut log,
        &mut short_notes,
    );
    assert!(ok);
    assert!(short_notes.iter().any(|n| n.contains("short yield (45s < 600s min_yield)")), "{:?}", short_notes);
    stop_wait_watcher(&watchers, &cancels, 7100);
    let _ = fs::remove_file(&log_path);
}

#[test]
fn review_noise_gates_skip_advisory_todos_and_repetitive_readonly_l1_reviews() {
    let mk = |cat: &str, prio: &str| TodoGateItem {
        id: format!("88078:{}", cat),
        category: cat.into(),
        priority: prio.into(),
        agent: "e2e".into(),
        title: "t".into(),
        evidence: "e".into(),
        suggested_prompt: "p".into(),
        lifecycle: "open".into(),
    };
    let items = vec![
        mk("seed_rollout", "P1"),
        mk("knowledge", "P2"),
        mk("context_drift", "P1"),
        mk("ci_mr", "P0"),
        mk("permission", "P0"),
        mk("contract", "P0"),
    ];
    let kept = todo_items_requiring_review(&items);
    let cats: Vec<&str> = kept.iter().map(|i| i.category.as_str()).collect();
    assert_eq!(cats, vec!["permission", "contract"]);

    // Read-only status report (no diff) on a thread that already had >=1 review must skip L1 noise.
    assert!(should_skip_readonly_contract_review(true, None, 1, 1, true));
    assert!(should_skip_readonly_contract_review(true, Some(""), 2, 2, true));
    // First review (prior=0), real code diff, or failed turn must still be eligible for review.
    assert!(!should_skip_readonly_contract_review(true, None, 1, 0, true));
    assert!(!should_skip_readonly_contract_review(true, Some("abc123"), 1, 2, true));
    assert!(!should_skip_readonly_contract_review(false, None, 1, 2, true));
    assert!(!should_skip_readonly_contract_review(true, None, 1, 2, false));
}

#[test]
fn context_fit_vetoes_cross_topic_pollution_and_reuses_high_fit_continuations() {
    let now = 1_798_440_000u64;
    // Simulate @opencode's prior turn on thread #88078 editing nmem-draft.md (knowledge bucket).
    let prior_knowledge = context::build_next_record(
        None,
        false,
        "/repo/flowkit",
        "task",
        "@opencode 复盘 #88078 沉淀到 nmem，修改 nmem-draft.md 并运行 nmem-lint",
        now - 300,
        true,
    );
    assert_eq!(prior_knowledge.topic_bucket, "knowledge");

    // Incoming #95849 seed_rollout task on the SAME thread #88078 MUST NOT reuse knowledge context.
    let d_cross = context::evaluate_context_fit(
        Some(&prior_knowledge),
        "/repo/flowkit",
        "task",
        "@opencode 跟进 #88078 的种子节点部署与持续消费观测（注意重启更换 consume id，回报 lag 与 CPU/Mem 曲线）。[relay-todo-scheduler id=88078:seed_rollout]",
        now,
    );
    assert_eq!(d_cross.action, context::ContextAction::Fresh);
    assert_eq!(d_cross.reason, "topic_bucket_mismatch");

    // Same-topic continuation with shared entities and recent turn SHOULD reuse.
    let prior_seed = context::build_next_record(
        None,
        false,
        "/repo/flowkit",
        "task",
        "@e2e 跟进 #88078 host18 6510 seed job 30731 种子节点部署与持续消费观测 consume id lag",
        now - 180,
        true,
    );
    let d_same = context::evaluate_context_fit(
        Some(&prior_seed),
        "/repo/flowkit",
        "task",
        "@e2e 继续跟进 #88078 host18 6510 seed job 30731 种子节点部署与消费观测 lag 曲线",
        now,
    );
    assert_eq!(d_same.action, context::ContextAction::Reuse, "prob={:.2} reason={}", d_same.prob, d_same.reason);
    assert!(d_same.prob >= context::REUSE_THRESHOLD);

    // Workdir change, expired TTL, prior failure, and review kind all force Fresh.
    let d_wd = context::evaluate_context_fit(Some(&prior_seed), "/repo/other", "task", "host18 6510 seed job 30731", now);
    assert_eq!(d_wd.reason, "workdir_mismatch");

    let d_ttl = context::evaluate_context_fit(Some(&prior_seed), "/repo/flowkit", "task", "host18 6510 seed job 30731", now + 9000);
    assert_eq!(d_ttl.reason, "ttl_expired");

    let mut failed_rec = prior_seed.clone();
    failed_rec.last_succeeded = false;
    let d_fail = context::evaluate_context_fit(Some(&failed_rec), "/repo/flowkit", "task", "host18 6510 seed job 30731", now);
    assert_eq!(d_fail.reason, "prior_turn_failed");

    let d_rev = context::evaluate_context_fit(Some(&prior_seed), "/repo/flowkit", "review", "host18 6510 seed job 30731", now);
    assert_eq!(d_rev.reason, "review_stateless");

    // Unrelated general prompt on same thread/workdir gets low_fit_score -> Fresh (default-fresh).
    let d_low = context::evaluate_context_fit(Some(&prior_seed), "/repo/flowkit", "task", "refactor css button color in navbar", now);
    assert_eq!(d_low.action, context::ContextAction::Fresh);
    assert_eq!(d_low.reason, "low_fit_score");

    // Terse continuation with one shared keyword but no entity anchors still
    // reuses its thread session (trace E2E claude/codex/rotate continuations).
    let prior_generic = context::build_next_record(
        None,
        false,
        "/repo/flowkit",
        "task",
        "claude task one",
        now - 30,
        true,
    );
    let d_generic = context::evaluate_context_fit(
        Some(&prior_generic),
        "/repo/flowkit",
        "task",
        "claude task two",
        now,
    );
    assert_eq!(d_generic.action, context::ContextAction::Reuse, "prob={:.2} reason={}", d_generic.prob, d_generic.reason);
    assert!(d_generic.prob >= context::REUSE_THRESHOLD);
}

#[test]
fn prompt_materializes_inline_image_data_urls_to_scratch_files() {
    const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let mut cfg = Config::default();
    cfg.task_token_cap = 0;
    cfg.name = format!("img-{}", std::process::id());
    cfg.session_dir = std::env::temp_dir()
        .join(format!("relay-inline-prompt-{}", std::process::id()))
        .to_string_lossy()
        .to_string();
    let _ = fs::remove_dir_all(&cfg.session_dir);
    let body = format!("look at this screenshot\n\n![shot.png](data:image/png;base64,{})", PNG_1X1);
    let t = Task {
        id: 5150, from: "lead".into(), kind: "msg".into(), body,
        reply_to: 0, depth: 0, chain: vec![], cancel: Arc::new(CancelHandle::new()),
    };
    let p = prompt_for(&cfg, &t, None);
    assert!(!p.contains(PNG_1X1), "raw base64 must not enter the prompt");
    assert!(p.contains("look at this screenshot"), "typed text must stay: {}", p);
    let expected = std::path::PathBuf::from(&cfg.session_dir)
        .join("relay-images")
        .join(format!("msg-5150-img-{}-0.png", std::process::id()));
    assert!(p.contains(&format!("[image #1: shot.png · 1 KB · saved to {}", expected.display())), "{}", p);
    assert_eq!(fs::read(&expected).unwrap().len(), 70);
    let _ = fs::remove_dir_all(&cfg.session_dir);
}

#[test]
fn slot_guard_releases_slot_and_maps_on_panic_unwind() {
    let active = Arc::new(AtomicUsize::new(1));
    let in_flight = Arc::new(Mutex::new(std::collections::HashSet::from([42i64])));
    let threads = Arc::new(Mutex::new(std::collections::HashMap::from([(42i64, 10i64)])));
    let cancels = Arc::new(Mutex::new(std::collections::HashMap::from([(42i64, Arc::new(CancelHandle::new()))])));

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = SlotGuard {
            task_id: 42,
            active: Arc::clone(&active),
            in_flight: Arc::clone(&in_flight),
            threads: Arc::clone(&threads),
            cancels: Arc::clone(&cancels),
        };
        panic!("simulated worker panic");
    }));
    assert!(res.is_err());
    assert_eq!(active.load(Ordering::SeqCst), 0, "SlotGuard must decrement active on panic");
    assert!(!in_flight.lock().unwrap().contains(&42), "SlotGuard must clear in_flight on panic");
    assert!(!threads.lock().unwrap().contains_key(&42), "SlotGuard must clear threads on panic");
    assert!(!cancels.lock().unwrap().contains_key(&42), "SlotGuard must clear cancels on panic");
}

#[test]
fn parse_discussions_enforces_turn_cap_and_formats_dialogue_header() {
    let out = "Let's explore this.\n```relay-discuss\nto: @opencode, @flowkit\ntopic: context-graph\nmove: challenge\nbody: What if we infer agent dependencies directly from peer dialogues?\n```\n";
    let ds = parse_discussions(out, 2);
    assert_eq!(ds.len(), 2);
    assert_eq!(ds[0].kind, "msg");
    assert_eq!(ds[0].to, "@opencode");
    assert!(ds[0].body.contains("[relay-discuss topic=context-graph turn=3/12 move=challenge]"));
    assert_eq!(extract_dialogue_turn(&ds[0].body), 3);

    // At MAX_DIALOGUE_TURNS (12), further relay-discuss turns are blocked (invBoundedTurns).
    let capped = parse_discussions(out, MAX_DIALOGUE_TURNS);
    assert!(capped.is_empty(), "dialogue turn cap must suppress replies once turn >= MAX_DIALOGUE_TURNS");
}

#[test]
fn report_json_lifts_relay_receipt_block_and_inline_receipt() {
    let receipt = r#"{"receipt_type":"gate_dev","schema_version":1,"source_commit":"c26aa711dc52b4d5f3d9f2c1b7a6e5d4c3b2a190","criteria_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","artifact_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","verification_level":"independently_read","producer_principal":"opendesign","verifier_principal":"e2e","verdict":"pass","scope":"baton-e2e+cf","attestation":"readback:cf#1","checks":{"baton":"pass"}}"#;
    let fenced = format!("Implemented and verified.\n\n```relay-receipt\n{}\n```\n", receipt);
    let res = RunResult {
        output: fenced,
        succeeded: true, timed_out: false, cancelled: false, spawn_error: None,
        error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new(),
    };
    let body = report_json_with_diff("opendesign", &res, &[], None, &[]);
    assert!(body.contains(",\"receipt\":{"), "fenced receipt must be lifted: {}", body);
    assert!(body.contains("\"verification_level\":\"independently_read\""), "{}", body);
    assert!(body.contains("\"verdict\":\"pass\""), "{}", body);

    // A raw report envelope with a receipt field keeps it across unwrapping.
    let inline = format!(
        "{{\"v\":1,\"status\":\"ok\",\"narrative\":\"done\",\"receipt\":{}}}",
        receipt
    );
    let res2 = RunResult {
        output: inline,
        succeeded: true, timed_out: false, cancelled: false, spawn_error: None,
        error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new(),
    };
    let body2 = report_json_with_diff("opendesign", &res2, &[], None, &[]);
    assert!(body2.contains(",\"receipt\":{"), "inline receipt must survive unwrap: {}", body2);
    assert!(body2.contains("\"receipt_type\":\"gate_dev\""), "{}", body2);

    // Partial/prose-only blocks never become a typed receipt.
    let prose = "Status: PASS\n\n```relay-receipt\n{\"receipt_type\":\"gate_dev\"}\n```\n";
    let res3 = RunResult {
        output: prose.into(),
        succeeded: true, timed_out: false, cancelled: false, spawn_error: None,
        error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new(),
    };
    let body3 = report_json_with_diff("opendesign", &res3, &[], None, &[]);
    assert!(!body3.contains("\"receipt\":"), "incomplete receipt block must not be lifted: {}", body3);

    // Syntactically invalid JSON (trailing comma) must not be concatenated into
    // the report body; the fenced block stays narrative text only.
    let malformed = receipt.replace("\"checks\":{\"baton\":\"pass\"}", "\"checks\":{\"baton\":\"pass\",}");
    let res4 = RunResult {
        output: format!("done\n\n```relay-receipt\n{}\n```\n", malformed),
        succeeded: true, timed_out: false, cancelled: false, spawn_error: None,
        error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new(),
    };
    let body4 = report_json_with_diff("opendesign", &res4, &[], None, &[]);
    assert!(!body4.contains("\"receipt\":"), "malformed JSON receipt must not be lifted: {}", body4);

    // A nested `receipt` key inside another object is not a top-level envelope field.
    let nested = format!(
        "{{\"v\":1,\"status\":\"ok\",\"narrative\":\"done\",\"wrapper\":{{\"receipt\":{}}}}}",
        receipt
    );
    let res5 = RunResult {
        output: nested,
        succeeded: true, timed_out: false, cancelled: false, spawn_error: None,
        error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new(),
    };
    let body5 = report_json_with_diff("opendesign", &res5, &[], None, &[]);
    assert!(!body5.contains("\"receipt\":"), "nested receipt key must not be lifted: {}", body5);

    // Failed/timed-out runs never lift a pass receipt from partial output.
    let res6 = RunResult {
        output: format!("partial\n\n```relay-receipt\n{}\n```\n", receipt),
        succeeded: true, timed_out: true, cancelled: false, spawn_error: None,
        error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new(),
    };
    let body6 = report_json_with_diff("opendesign", &res6, &[], None, &[]);
    assert!(!body6.contains("\"receipt\":"), "timed-out report must not lift a receipt: {}", body6);

    // Schema/type/tier validation: wrong schema type, missing scope, missing
    // attestation, and producer_reported pass must all stay narrative text.
    for (label, bad) in [
        ("string schema_version", receipt.replace("\"schema_version\":1", "\"schema_version\":\"1\"")),
        ("missing scope", receipt.replace(",\"scope\":\"baton-e2e+cf\"", "")),
        ("missing attestation", receipt.replace(",\"attestation\":\"readback:cf#1\"", "")),
        ("whitespace attestation", receipt.replace("readback:cf#1", "   ")),
        ("bad hex", receipt.replace("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "zzzz")),
        ("producer pass", receipt
            .replace("\"verification_level\":\"independently_read\"", "\"verification_level\":\"producer_reported\"")
            .replace("\"verifier_principal\":\"e2e\",", "")
            .replace(",\"attestation\":\"readback:cf#1\"", "")),
    ] {
        let res_bad = RunResult {
            output: format!("done\n\n```relay-receipt\n{}\n```\n", bad),
            succeeded: true, timed_out: false, cancelled: false, spawn_error: None,
            error_detail: String::new(), stderr_tail: String::new(), trace_tail: String::new(),
        };
        let out = report_json_with_diff("opendesign", &res_bad, &[], None, &[]);
        assert!(!out.contains("\"receipt\":"), "{} receipt must not be lifted: {}", label, out);
    }
}
