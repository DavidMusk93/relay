// relay-loop: business-side agent loop (mTLS mailbox client -> agent harness).
// Registers with a per-agent client certificate (CN = agent name), long-polls
// the mailbox, invokes the bound agent harness CLI (agy / pi), posts the reply
// back to the team group, acks. Stops on shutdown message or closed (410).
use std::env;
use std::ffi::{CStr, CString};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::raw::{c_char, c_int};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod audit;
mod budget;
mod context;
mod explore;
mod inline_images;
mod obelisk;
mod preflight;
mod prompt;
mod runner;
mod scheduler;
mod sha256;
mod tier;
mod worktree;

use budget::{
    BudgetState, can_dispatch, evaluate_budget, read_budget, read_thread_usage,
    record_thread_usage, rotate_session, rotation_due, usage_telemetry_note, write_budget,
};
use prompt::{
    build_agy_prompt, decorate_task_prompt, full_preamble, mark_seeded, preamble_due,
    preamble_hash, seed_path, seeded_revision, short_revision,
};
use runner::{Flavor, StreamState, format_progress_delta, human_tokens, trace_tail, one_line};
use worktree::TaskWorktree;

#[repr(C)]
struct MbpClient { _private: [u8; 0] }

#[repr(C)]
struct MbpMsg {
    id: i64,
    from: *mut c_char,
    kind: *mut c_char,
    body: *mut c_char,
    ts: i64,
    reply_to: i64,
    recipients: *mut c_char,
    depth: c_int,
    chain: *mut c_char,
}

extern "C" {
    fn mbp_new(base_url: *const c_char, ca: *const c_char, cert: *const c_char, key: *const c_char, server_cn: *const c_char) -> *mut MbpClient;
    fn mbp_free(c: *mut MbpClient);
    fn mbp_register_slots(c: *mut MbpClient, name: *const c_char, harness: *const c_char, caps: *const c_char, groups: *const c_char, topics: *const c_char, slots: c_int) -> c_int;
    fn mbp_send_ex(c: *mut MbpClient, from: *const c_char, to: *const c_char, body: *const c_char, kind: *const c_char, reply_to: i64, depth: c_int, chain: *const c_char) -> i64;
    fn mbp_send(c: *mut MbpClient, from: *const c_char, to: *const c_char, body: *const c_char, kind: *const c_char, reply_to: i64) -> i64;
    fn mbp_poll(c: *mut MbpClient, agent: *const c_char, wait_ms: c_int, max: c_int, out_msgs: *mut *mut MbpMsg, out_n: *mut c_int) -> c_int;
    fn mbp_claim(c: *mut MbpClient, agent: *const c_char, id: i64, lease_ms: i64) -> c_int;
    fn mbp_finish(c: *mut MbpClient, agent: *const c_char, id: i64, ok: c_int) -> c_int;
    fn mbp_release(c: *mut MbpClient, agent: *const c_char, id: i64) -> c_int;
    fn feedback_ledger_record(ledger_dir: *const c_char, from: *const c_char, category: *const c_char, severity: *const c_char, title: *const c_char, body: *const c_char, out_id: *mut c_char, out_id_sz: usize, out_path: *mut c_char, out_path_sz: usize, err: *mut c_char, err_sz: usize) -> c_int;
    fn mbp_msgs_free(msgs: *mut MbpMsg, n: c_int);
    fn mbp_last_error(c: *mut MbpClient) -> *const c_char;
}

#[derive(Clone)]
struct Config {
    name: String,
    harness_name: String,
    harness_file: String,
    server: String,
    ca: String,
    cert: String,
    key: String,
    server_cn: String,
    runner: String,
    runner_format: String,
    runner_args: String,
    claude_permission_mode: String,
    claude_tools: String,
    add_dirs: String,
    preamble_mode: String,
    preamble_profile: String,
    model: String,
    tier_fast_model: String,
    tier_strong_model: String,
    tier_auto_escalate: bool,
    thinking: String,
    caps: String,
    groups: String,
    topics: String,
    reply_to: String,
    workdir: String,
    worktree_repo: String,
    worktree_base: String,
    worktree_root: String,
    feedback_ledger: String,
    sync_repos: String,
    tools_hint: String,
    post_lint: bool,
    session_dir: String,
    obelisk: bool,
    obelisk_cmd: String,
    obelisk_home: String,
    obelisk_pi_root: String,
    obelisk_local: bool,
    obelisk_timeout_secs: u64,
    obelisk_max_chars: usize,
    preamble: String,
    nmem_hint: String,
    trigger_kinds: String,
    concurrency: u32,
    allow_dispatch: bool,
    max_dispatch_depth: u32,
    max_dispatch_per_turn: usize,
    agent_tier: String,
    role: String,
    max_gate_retries: u32,
    l1_review_agent: String,
    escalation_agent: String,
    join_timeout_secs: u64,
    max_turns: i64,
    max_session_turns: u64,
    max_session_tokens: u64,
    task_token_cap: u64,
    thread_token_cap: u64,
    idle_exit_secs: u64,
    wait_kickoff_secs: u64,
    wait_ms: i64,
    turn_timeout_secs: u64,
    turn_silence_kill_secs: u64,
    turn_cap_secs: u64,
    wait_min_yield_secs: u64,
    wait_kv_ttl_secs: u64,
    max_consecutive_waits: u32,
    rate_limit_retries: u32,
    rate_limit_max_wait_secs: u64,
    progress_secs: u64,
    log_file: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: String::new(), harness_name: String::new(), harness_file: String::new(),
            server: String::new(), ca: String::new(), cert: String::new(), key: String::new(),
            server_cn: "mailbox".into(), runner: "pi".into(), runner_format: String::new(),
            runner_args: String::new(), claude_permission_mode: "acceptEdits".into(),
            claude_tools: "Bash,Read,Edit,Write,Glob,Grep,WebSearch,WebFetch".into(),
            add_dirs: String::new(),
            preamble_mode: "first".into(), preamble_profile: "full".into(), model: String::new(),
            tier_fast_model: String::new(), tier_strong_model: String::new(), tier_auto_escalate: true,
            thinking: String::new(),
            caps: String::new(), groups: String::new(), topics: String::new(), reply_to: String::new(),
            workdir: String::new(), worktree_repo: String::new(), worktree_base: String::new(), worktree_root: String::new(),
            feedback_ledger: String::new(),
            sync_repos: String::new(), tools_hint: String::new(), post_lint: true,
            session_dir: String::new(), obelisk: false, obelisk_cmd: "obelisk".into(),
            obelisk_home: String::new(), obelisk_pi_root: String::new(), obelisk_local: true,
            obelisk_timeout_secs: 5, obelisk_max_chars: 1600,
            preamble: String::new(),
            nmem_hint: String::from(
                "Knowledge & search routing: \
                 (1) prior decisions, rationale, architecture history -> nmem first (and record durable findings there); \
                 (2) code structure, symbol definitions, call graphs, module map -> codebase-memory-mcp first when available; \
                 (3) exact literal string/regex/line lookup before edits -> rg/grep (avoid blind grep exploration). \
                 Tooling & workspace rules: \
                 (1) prefer existing scripts/applets (e.g. flowkit/scripts/, code-lint, mr-lint, md-lint, nmem-lint, mr-deliver) over raw bash one-liners; run MR delivery through mr-deliver (branch/body/pre-merge CI/merge/readback) and memory drafts through nmem-lint before memory_add; deterministic applet receipts are attached to your report automatically; \
                 (2) install missing tools promptly; for Python use `uv` + managed Python (shared `.tmp/venvs` across worktrees — do not hardcode per-worktree venv paths); \
                 (3) keep scratch artifacts under `flowkit/.tmp/` and promote durable value to `flowkit/{docs,scripts,src}/`; \
                 (4) use `tla-ts` (`tla <spec.ts>`) for formal verification and store all `tla-ts` specs uniformly in the harness layer (`flowkit`), never scattered in product repos; use LayerFS Workspace on repos that adopt it; \
                 (5) spill tool outputs >10 KB (logs, big JSON, diffs) to `flowkit/.tmp/` and read summaries/grep instead of flooding context; \
                 (6) disk & clone hygiene: ALWAYS use `git clone --depth 1 --single-branch` (or reuse existing repo / `git worktree`) — NEVER full-clone repos into worktrees or workdir; place heavy build/unpack/test scratch under `/data00/.tmp/` when available and delete temporary build/unpack dirs before finishing. \
                 Waiting & reporting: design waits to preserve hot context and avoid frequent yield & resume thrashing — (a) for short waits (<=5m: local build/test, quick CI, short rollout), stay in-turn with condition waits (`wait $pid`, `while kill -0`, `tail -f | grep -m1`) so your KV/prompt cache stays warm (never run bare `sleep N` >=30 just to pace status updates; relay-loop emits progress pulses automatically); (b) only emit a `relay-wait` fenced block (`check:`, `interval:` >=60, `timeout:`, `after:` >=300, `checkpoint:`, `resume:`) for genuine long external waits (>5m), and ALWAYS include a compact self-contained `checkpoint:` (branch/commit/MR, key findings, exact next command) so if the session context expires during the wait, resumption does not re-explore from scratch; avoid chaining repeated yield-resume cycles. \
                 Long-horizon completion & ownership: (1) never declare done (`successor_id: none`) while any requested acceptance item lacks concrete verification evidence; (2) enforce environment-scope closure: local CI/build pass NEVER closes remote/daily/scheduled CI, permission approval, E2E, or prod/seed rollout — track each item explicitly in a ```relay-contract block (`- [ ] item-example (contract_id=contract-example environment=local scope=item-example) — summary` / `- [x] item-example — evidence`; these example values are placeholders, replace them with the real item and contract ids and never copy them), where a covering ```relay-dispatch body carries `contract_id=contract-example environment=local scope=item-example covers=item-example reference_valid=true`; omit `reference=` on an item or dispatch body unless the real sibling/task id is already known (when present it must equal that task's own id, never another task's id and never your own message id); (3) on cross-repo blockers or missing capabilities (missing config switch, hardcoded budget/limit, missing test hook, unmerged MR), immediately `relay-dispatch` an ACTIONABLE IMPLEMENTATION task (code + test + MR) to the owning specialist — NEVER waste a turn sending a passive read-only confirmation ping — and continue parallelizable work; (4) once pre-merge CI is `all_passed`, ignore `review_not_passed` and merge directly — never wait for or poll post-merge CI; (5) drain/stop background probes before emitting the final report so no stale wakeup overwrites it; (6) minimal-approval & action-first principle: your isolated task worktree (`slot-*` / `task-*`) ALREADY has full write/test/commit/MR authority — NEVER claim missing worktree authorization or return a read-only check when assigned an implementation/fix task; implement the code + tests + MR directly. NEVER ask human approval for routine engineering work (isolated worktrees, code edits, local/CI unit tests, `tla-ts`, offline E2E, MR creation/merge after pre-merge green, read-only probes, tmp cleanup); emit a ```relay-approve block (`item:`, `target:`, `scope:`, `risks:`, `constraints:`) ONLY for the 3 irreversible/high-blast-radius gates: (a) mutating/restarting shared online production services or prod metadata/load-bearing hosts, (b) lifting an explicit operator-issued `stopped by operator` halt, or (c) external org/owner access/quota grants; when every remaining open obligation (incomplete `successor_id` and each open `relay-contract` item) is blocked ONLY on human authorization, emit one ```relay-blocker block per obligation (`kind: human-authorization`, `target: successor` or `target: item:<contract-id>`, `owner:`, `reason:`); prose wording and an unbound relay-approve card are not blockers; (7) Relay framework boundary: business agents MUST NOT edit `/root/relay` or wait for Relay worktree write authorization — when you discover any Relay framework defect (scheduler, escalation, rendering, permissions, worktree), emit a ```relay-feedback block (`category:`, `severity:`, `title:`, `body:` with repro/evidence/TLA+ path) so Relay maintainers handle it centrally, and close your own side (`successor_id: none`); (8) lean single-owner execution: one specialist owns a fix/E2E end-to-end — minimize handoffs, NEVER invent offline side-quests or meta-verification tasks when the primary goal is blocked, and NEVER dispatch another agent to re-audit work already merged and passing on `origin/main`."),
            trigger_kinds: "task,msg,review".into(),
            concurrency: 1, allow_dispatch: true, max_dispatch_depth: 5, max_dispatch_per_turn: 6,
            agent_tier: "standard".into(), role: "executor".into(), max_gate_retries: 1, l1_review_agent: String::new(), escalation_agent: String::new(), join_timeout_secs: 1800,
            max_turns: 6, max_session_turns: 0, max_session_tokens: 0,
            task_token_cap: 0, thread_token_cap: 0,
            idle_exit_secs: 180, wait_kickoff_secs: 240, wait_ms: 15000,
            turn_timeout_secs: 900, turn_silence_kill_secs: 1200, turn_cap_secs: 28800,
            wait_min_yield_secs: 600, wait_kv_ttl_secs: 300, max_consecutive_waits: 1,
            rate_limit_retries: 6, rate_limit_max_wait_secs: 300,
            progress_secs: 15, log_file: None,
        }
    }
}

struct Logger { file: Option<std::fs::File> }
impl Logger {
    fn new(path: &Option<String>) -> Self {
        let file = path.as_ref().and_then(|p| {
            if let Some(parent) = Path::new(p).parent() { let _ = fs::create_dir_all(parent); }
            OpenOptions::new().create(true).append(true).open(p).ok()
        });
        Logger { file }
    }
    fn log(&mut self, msg: &str) {
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let line = format!("[{}] {}", ts, msg);
        eprintln!("{}", line);
        if let Some(f) = self.file.as_mut() { let _ = writeln!(f, "{}", line); }
    }
}

fn usage() -> ! {
    eprintln!(
        "usage: relay-loop --harness FILE | (--name NAME --server URL --ca CA --cert CRT --key KEY ...)\n\
         config keys (file or flags): name, harness, runner, runner_format, runner_args,\n\
         claude_permission_mode, claude_tools, add_dirs, preamble_mode, model, caps, groups, topics,\n\
         concurrency, allow_dispatch, max_dispatch_depth, max_dispatch_per_turn,\n\
         reply_to, workdir, worktree_repo, worktree_base, worktree_root, feedback_ledger, sync_repos, tools_hint, post_lint, session_dir, preamble_file, nmem_hint, max_turns,
         obelisk, obelisk_cmd, obelisk_home, obelisk_pi_root, obelisk_local, obelisk_timeout_secs, obelisk_max_chars,
         max_session_turns, max_session_tokens, idle_exit,\n\
         wait_kickoff, wait_ms, turn_timeout, turn_silence_kill, turn_cap, progress_secs, log_file,\n\
         server, ca, cert, key, server_cn\n\
         runner_format: pi-json | claude-json | codex-json | lines
         (default: pi for runner=pi, claude for runner=claude*, codex for runner=codex*/traex,
         lines otherwise); add_dirs: extra writable roots for the codex flavour\n\
         preamble_mode: first (inject team preamble only when the session is new) | every | never\n\
         max_session_turns / max_session_tokens rotate the runner session (0 = never): a
         rotation drops the stored session id so the next turn starts clean and re-injects
         the preamble; max_session_tokens compares the *last* turn's input size, which is
         what a resumed session actually costs;
         turn_timeout is the *silence* limit (no stdout/tool event) that flags a stalled turn;\n\
         turn_silence_kill is the hard silence limit that gracefully stops a stalled turn (0 = warn only);\n\
         turn_cap is the hard wall-clock cap that gracefully stops the runner.\n\
         flags use dashes: --reply-to --workdir --feedback-ledger --session-dir --system-file --log-file\n\
         --turn-timeout --turn-silence-kill --turn-cap --progress-secs"
    );
    std::process::exit(2);
}

fn apply_kv(cfg: &mut Config, key: &str, val: &str) {
    let v = val.trim().trim_matches('"').to_string();
    match key.trim() {
        "name" => cfg.name = v,
        "harness" => cfg.harness_name = v,
        "runner" => cfg.runner = v,
        "runner_format" | "runner-format" => cfg.runner_format = v,
        "runner_args" | "runner-args" => cfg.runner_args = v,
        "claude_permission_mode" | "claude-permission-mode" => cfg.claude_permission_mode = v,
        "claude_tools" | "claude-tools" => cfg.claude_tools = v,
        "add_dirs" | "add-dirs" | "codex_add_dirs" | "codex-add-dirs" => cfg.add_dirs = v,
        "preamble_mode" | "preamble-mode" => cfg.preamble_mode = v,
        "preamble_profile" | "preamble-profile" => {
            let p = v.trim().to_ascii_lowercase();
            if matches!(p.as_str(), "full" | "compact") { cfg.preamble_profile = p; }
        }
        "model" => cfg.model = v,
        "tier_fast_model" | "tier-fast-model" => cfg.tier_fast_model = v,
        "tier_strong_model" | "tier-strong-model" => cfg.tier_strong_model = v,
        "tier_auto_escalate" | "tier-auto-escalate" => cfg.tier_auto_escalate = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        "thinking" | "reasoning_effort" | "reasoning-effort" => cfg.thinking = v.trim().to_ascii_lowercase(),
        "caps" => cfg.caps = v,
        "groups" => cfg.groups = v,
        "topics" => cfg.topics = v,
        "reply_to" | "reply-to" => cfg.reply_to = v,
        "workdir" => cfg.workdir = v,
        "worktree_repo" | "worktree-repo" => cfg.worktree_repo = v,
        "worktree_base" | "worktree-base" => cfg.worktree_base = v,
        "worktree_root" | "worktree-root" => cfg.worktree_root = v,
        "feedback_ledger" | "feedback-ledger" => cfg.feedback_ledger = v,
        "sync_repos" | "sync-repos" => cfg.sync_repos = v,
        "tools_hint" | "tools-hint" => cfg.tools_hint = v,
        "post_lint" | "post-lint" => cfg.post_lint = !matches!(v.trim(), "0" | "false" | "no" | ""),
        "session_dir" | "session-dir" => cfg.session_dir = v,
        "preamble_file" | "preamble-file" | "system_file" | "system-file" => {
            if let Ok(s) = fs::read_to_string(&v) { cfg.preamble = format!("{}\n{}", cfg.preamble, s); }
        }
        "preamble" => cfg.preamble = format!("{}\n{}", cfg.preamble, v),
        "nmem_hint" | "nmem-hint" => cfg.nmem_hint = v,
        "obelisk" | "obelisk_enabled" | "obelisk-enabled" => {
            cfg.obelisk = matches!(val.trim().trim_matches('"').to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
        }
        "obelisk_cmd" | "obelisk-cmd" => cfg.obelisk_cmd = v,
        "obelisk_home" | "obelisk-home" => cfg.obelisk_home = v,
        "obelisk_pi_root" | "obelisk-pi-root" => cfg.obelisk_pi_root = v,
        "obelisk_local" | "obelisk-local" => {
            cfg.obelisk_local = !matches!(val.trim().trim_matches('"').to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off")
        }
        "obelisk_timeout_secs" | "obelisk-timeout-secs" | "obelisk_timeout" | "obelisk-timeout" => {
            cfg.obelisk_timeout_secs = v.parse().unwrap_or(cfg.obelisk_timeout_secs).clamp(1, 60)
        }
        "obelisk_max_chars" | "obelisk-max-chars" => {
            cfg.obelisk_max_chars = v.parse().unwrap_or(cfg.obelisk_max_chars).clamp(200, 8000)
        }
        "trigger_kinds" | "trigger-kinds" => cfg.trigger_kinds = v,
        "server" => cfg.server = v,
        "ca" => cfg.ca = v,
        "cert" => cfg.cert = v,
        "key" => cfg.key = v,
        "server_cn" | "server-cn" => cfg.server_cn = v,
        "concurrency" | "slots" => cfg.concurrency = v.parse().unwrap_or(cfg.concurrency).clamp(1, 16),
        "allow_dispatch" | "allow-dispatch" => cfg.allow_dispatch = !matches!(v.trim(), "0" | "false" | "no"),
        "max_dispatch_depth" | "max-dispatch-depth" => cfg.max_dispatch_depth = v.parse().unwrap_or(cfg.max_dispatch_depth).min(12),
        "max_dispatch_per_turn" | "max-dispatch-per-turn" => cfg.max_dispatch_per_turn = v.parse().unwrap_or(cfg.max_dispatch_per_turn).min(16),
        "agent_tier" | "agent-tier" | "tier" => {
            let t = v.trim().to_ascii_lowercase();
            if matches!(t.as_str(), "standard" | "sota" | "specialist") { cfg.agent_tier = t; }
        }
        "role" => {
            let r = v.trim().to_ascii_lowercase();
            if matches!(r.as_str(), "executor" | "reviewer" | "self_iterator" | "self-iterator") { cfg.role = r; }
        }
        "max_gate_retries" | "max-gate-retries" => cfg.max_gate_retries = v.parse().unwrap_or(cfg.max_gate_retries).min(3),
        "l1_review_agent" | "l1-review-agent" => cfg.l1_review_agent = v.trim().trim_start_matches('@').to_string(),
        "escalation_agent" | "escalation-agent" => cfg.escalation_agent = v.trim().trim_start_matches('@').to_string(),
        "join_timeout" | "join-timeout" | "join_timeout_secs" => cfg.join_timeout_secs = v.parse().unwrap_or(cfg.join_timeout_secs).clamp(30, 7200),
        "max_turns" | "max-turns" => cfg.max_turns = v.parse().unwrap_or(cfg.max_turns),
        "max_session_turns" | "max-session-turns" => cfg.max_session_turns = v.parse().unwrap_or(cfg.max_session_turns),
        "max_session_tokens" | "max-session-tokens" => cfg.max_session_tokens = v.parse().unwrap_or(cfg.max_session_tokens),
        "task_token_cap" | "task-token-cap" => cfg.task_token_cap = v.parse().unwrap_or(cfg.task_token_cap),
        "thread_token_cap" | "thread-token-cap" => cfg.thread_token_cap = v.parse().unwrap_or(cfg.thread_token_cap),
        "idle_exit" | "idle-exit" => cfg.idle_exit_secs = v.parse().unwrap_or(cfg.idle_exit_secs),
        "wait_kickoff" | "wait-kickoff" => cfg.wait_kickoff_secs = v.parse().unwrap_or(cfg.wait_kickoff_secs),
        "wait_ms" | "wait-ms" => cfg.wait_ms = v.parse().unwrap_or(cfg.wait_ms),
        "turn_timeout" | "turn-timeout" => cfg.turn_timeout_secs = v.parse().unwrap_or(cfg.turn_timeout_secs),
        "turn_silence_kill" | "turn-silence-kill" => cfg.turn_silence_kill_secs = v.parse().unwrap_or(cfg.turn_silence_kill_secs),
        "turn_cap" | "turn-cap" => cfg.turn_cap_secs = v.parse().unwrap_or(cfg.turn_cap_secs),
        "wait_min_yield_secs" | "wait-min-yield-secs" => cfg.wait_min_yield_secs = v.parse().unwrap_or(cfg.wait_min_yield_secs).clamp(10, 3600),
        "wait_kv_ttl_secs" | "wait-kv-ttl-secs" => cfg.wait_kv_ttl_secs = v.parse().unwrap_or(cfg.wait_kv_ttl_secs).clamp(30, 3600),
        "max_consecutive_waits" | "max-consecutive-waits" => cfg.max_consecutive_waits = v.parse().unwrap_or(cfg.max_consecutive_waits).min(20),
        "rate_limit_retries" | "rate-limit-retries" => cfg.rate_limit_retries = v.parse().unwrap_or(cfg.rate_limit_retries).min(20),
        "rate_limit_max_wait" | "rate-limit-max-wait" => cfg.rate_limit_max_wait_secs = v.parse().unwrap_or(cfg.rate_limit_max_wait_secs).clamp(5, 1800),
        "progress_secs" | "progress-secs" => cfg.progress_secs = v.parse().unwrap_or(cfg.progress_secs),
        "log_file" | "log-file" => cfg.log_file = Some(v),
        _ => {}
    }
}

/// Strip a trailing ` # comment` from a manifest value. A value that *starts*
/// with `#` (e.g. `reply_to = #chatroom`) is kept as-is.
fn strip_value_comment(v: &str) -> &str {
    let bytes = v.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'#' && bytes[i - 1].is_ascii_whitespace() && !v[..i].trim().is_empty() {
            return v[..i].trim();
        }
    }
    v.trim()
}

fn load_harness(cfg: &mut Config, path: &str) {
    if let Ok(s) = fs::read_to_string(path) {
        for line in s.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') || l.starts_with("//") { continue; }
            if let Some(eq) = l.find('=') {
                apply_kv(cfg, &l[..eq], strip_value_comment(&l[eq + 1..]));
            }
        }
        if cfg.harness_name.is_empty() {
            cfg.harness_name = Path::new(path).file_stem().and_then(|s| s.to_str()).unwrap_or("harness").to_string();
        }
    } else {
        eprintln!("cannot read harness file: {}", path);
        std::process::exit(2);
    }
}

fn parse_args() -> Config {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut cfg = Config::default();
    // First pass: load harness file if provided, so CLI flags can override it.
    for i in 0..args.len() {
        if args[i] == "--harness" || args[i] == "--harness-file" {
            if i + 1 < args.len() {
                cfg.harness_file = args[i + 1].clone();
                load_harness(&mut cfg, &args[i + 1]);
            }
        }
        if args[i] == "-h" || args[i] == "--help" { usage(); }
    }
    let mut i = 0;
    while i < args.len() {
        let k = args[i].as_str();
        if k == "--harness" || k == "--harness-file" { i += 2; continue; }
        let val = || -> String {
            if i + 1 >= args.len() { usage(); }
            args[i + 1].clone()
        };
        let key = match k {
            "--name" => "name", "--concurrency" => "concurrency", "--allow-dispatch" => "allow-dispatch",
            "--max-dispatch-depth" => "max-dispatch-depth", "--max-dispatch-per-turn" => "max-dispatch-per-turn",
            "--runner" => "runner", "--runner-format" => "runner-format",
            "--runner-args" => "runner-args", "--claude-permission-mode" => "claude-permission-mode",
            "--claude-tools" => "claude-tools", "--preamble-mode" => "preamble-mode", "--model" => "model", "--caps" => "caps",
            "--groups" => "groups", "--topics" => "topics", "--reply-to" => "reply-to",
            "--workdir" => "workdir", "--worktree-repo" => "worktree-repo",
            "--worktree-base" => "worktree-base", "--worktree-root" => "worktree-root",
            "--feedback-ledger" => "feedback-ledger",
            "--sync-repos" => "sync-repos", "--tools-hint" => "tools-hint", "--post-lint" => "post-lint",
            "--session-dir" => "session-dir",
            "--system-file" | "--preamble-file" => "system-file", "--preamble" => "preamble",
            "--nmem-hint" => "nmem-hint", "--trigger-kinds" => "trigger-kinds", "--server" => "server", "--ca" => "ca", "--cert" => "cert",
            "--obelisk" => "obelisk", "--obelisk-cmd" => "obelisk-cmd", "--obelisk-home" => "obelisk-home",
            "--obelisk-pi-root" => "obelisk-pi-root", "--obelisk-local" => "obelisk-local",
            "--obelisk-timeout" => "obelisk-timeout", "--obelisk-max-chars" => "obelisk-max-chars",
            "--key" => "key", "--server-cn" => "server-cn", "--max-turns" => "max-turns",
            "--idle-exit" => "idle-exit", "--wait-kickoff" => "wait-kickoff", "--wait-ms" => "wait-ms",
            "--turn-timeout" => "turn-timeout", "--turn-silence-kill" => "turn-silence-kill", "--turn-cap" => "turn-cap",
            "--progress-secs" => "progress-secs", "--log-file" => "log-file",
            _ => { eprintln!("unknown arg: {}", k); usage(); }
        };
        let v = val();
        apply_kv(&mut cfg, key, &v);
        i += 2;
    }
    if cfg.name.is_empty() || cfg.server.is_empty() || cfg.ca.is_empty() || cfg.cert.is_empty() || cfg.key.is_empty() {
        usage();
    }
    if cfg.harness_name.is_empty() { cfg.harness_name = cfg.runner.clone(); }
    if cfg.reply_to.is_empty() {
        let g = cfg.groups.split(',').next().unwrap_or("general").trim().to_string();
        cfg.reply_to = format!("#{}", if g.is_empty() { "general".to_string() } else { g });
    }
    if cfg.workdir.is_empty() { cfg.workdir = format!(".tmp/agents/{}", cfg.name); }
    if cfg.feedback_ledger.trim().is_empty() {
        if let Ok(v) = env::var("RELAY_FEEDBACK_LEDGER") { cfg.feedback_ledger = v.trim().to_string(); }
    }
    if !cfg.worktree_repo.is_empty() && cfg.worktree_root.is_empty() {
        cfg.worktree_root = format!("{}/tasks", cfg.workdir);
    }
    if cfg.session_dir.is_empty() { cfg.session_dir = format!(".tmp/sessions/{}", cfg.name); }
    cfg
}

fn cstr(s: &str) -> CString { CString::new(s.replace('\0', " ")).unwrap() }
fn last_err(c: *mut MbpClient) -> String {
    unsafe { let p = mbp_last_error(c); if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().to_string() } }
}

fn retry_send_ex(c: *mut MbpClient, from: &str, to: &str, body: &str, kind: &str, reply_to: i64, depth: i32, chain: &str, log: &mut Logger) -> Option<i64> {
    let cfrom = cstr(from); let cto = cstr(to); let cbody = cstr(body); let ckind = cstr(kind); let cchain = cstr(chain);
    for attempt in 1..=10 {
        let id = unsafe { mbp_send_ex(c, cfrom.as_ptr(), cto.as_ptr(), cbody.as_ptr(), ckind.as_ptr(), reply_to, depth, cchain.as_ptr()) };
        if id > 0 { return Some(id); }
        log.log(&format!("send failed (attempt {}): {}", attempt, last_err(c)));
        thread::sleep(Duration::from_millis(500));
    }
    None
}
fn retry_send(c: *mut MbpClient, from: &str, to: &str, body: &str, kind: &str, reply_to: i64, log: &mut Logger) -> Option<i64> {
    let cfrom = cstr(from); let cto = cstr(to); let cbody = cstr(body); let ckind = cstr(kind);
    for attempt in 1..=10 {
        let id = unsafe { mbp_send(c, cfrom.as_ptr(), cto.as_ptr(), cbody.as_ptr(), ckind.as_ptr(), reply_to) };
        if id > 0 { return Some(id); }
        log.log(&format!("send failed (attempt {}): {}", attempt, last_err(c)));
        thread::sleep(Duration::from_millis(500));
    }
    None
}
/// Short heartbeat-backed lease (3 minutes): long enough to survive brief
/// network hiccups, short enough that a crashed or restarted worker hands the
/// task back automatically within <=3 minutes instead of creating an 8-hour zombie.
const LEASE_MS: i64 = 180_000;
const LEASE_RENEW_INTERVAL_SECS: u64 = 60;

fn claim_lease_ms(_cfg: &Config) -> i64 {
    LEASE_MS
}

fn maybe_renew_lease(c: *mut MbpClient, agent: &str, task_id: i64) {
    if task_id <= 0 || agent.is_empty() {
        return;
    }
    static LAST_RENEW: std::sync::OnceLock<Mutex<std::collections::HashMap<i64, Instant>>> = std::sync::OnceLock::new();
    let map = LAST_RENEW.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let should_renew = {
        let mut g = map.lock().unwrap();
        let now = Instant::now();
        match g.get(&task_id) {
            Some(prev) if now.duration_since(*prev).as_secs() < LEASE_RENEW_INTERVAL_SECS => false,
            _ => {
                g.insert(task_id, now);
                if g.len() > 256 {
                    g.retain(|_, ts| now.duration_since(*ts).as_secs() < 600);
                }
                true
            }
        }
    };
    if should_renew {
        let cname = cstr(agent);
        unsafe { let _ = mbp_claim(c, cname.as_ptr(), task_id, LEASE_MS); }
    }
}

/// Take the execution lease. 1 = ours, 0 = someone else owns it (skip, do not
/// run), -1 = transport/API failure (retry briefly, then skip).
fn has_active_thread_session(threads: &std::collections::HashMap<i64, i64>, thread_root: i64) -> bool {
    thread_root > 0 && threads.values().any(|&r| r == thread_root)
}

fn claim_task(c: *mut MbpClient, name: &str, id: i64, lease_ms: i64, log: &mut Logger) -> bool {
    let cname = cstr(name);
    for attempt in 1..=5 {
        let rc = unsafe { mbp_claim(c, cname.as_ptr(), id, lease_ms) };
        if rc == 1 { return true; }
        if rc == 0 {
            log.log(&format!("skip message #{} (lease held elsewhere or terminal)", id));
            return false;
        }
        log.log(&format!("claim {} failed (attempt {}): {}", id, attempt, last_err(c)));
        thread::sleep(Duration::from_millis(400));
    }
    false
}

/// Terminal state for a task this worker owns.
fn finish_task(c: *mut MbpClient, name: &str, id: i64, ok: bool, log: &mut Logger) -> bool {
    let cname = cstr(name);
    for attempt in 1..=10 {
        let rc = unsafe { mbp_finish(c, cname.as_ptr(), id, if ok { 1 } else { 0 }) };
        if rc == 0 { return true; }
        log.log(&format!("finish {} failed (attempt {}): {}", id, attempt, last_err(c)));
        thread::sleep(Duration::from_millis(400));
    }
    false
}

/// Give a task back instead of failing it: the work did not run, so another
/// worker (or the next poll) must be able to pick it up.
fn release_task(c: *mut MbpClient, name: &str, id: i64, log: &mut Logger) -> bool {
    let cname = cstr(name);
    for attempt in 1..=5 {
        let rc = unsafe { mbp_release(c, cname.as_ptr(), id) };
        if rc == 0 { return true; }
        log.log(&format!("release {} failed (attempt {}): {}", id, attempt, last_err(c)));
        thread::sleep(Duration::from_millis(400));
    }
    false
}

/// A message this agent will not run (a report, a mention for someone else, a
/// control note) still has to leave the queue, so it is claimed and finished in
/// one step.
/// Remember a skipped message id; returns true when it was already logged.
fn note_skip(skipped: &Arc<Mutex<std::collections::HashSet<i64>>>, id: i64) -> bool {
    let mut set = skipped.lock().unwrap();
    if set.len() > 4096 { set.clear(); }
    !set.insert(id)
}

fn consume(c: *mut MbpClient, cfg: &Config, id: i64, log: &mut Logger) {
    if claim_task(c, &cfg.name, id, claim_lease_ms(cfg), log) {
        finish_task(c, &cfg.name, id, true, log);
    }
}

/// Supervision deadline for an auto-update drain. A binary update puts this
/// process into a one-way drain: claiming stops on the first detection and the
/// image on disk is already the replacement. The 180s deadline exists to report
/// a stuck drain, not to hand new work back to the outdated image (see the
/// RelayPromotionHandoff model); the process keeps waiting and exits when every
/// running slot and async watcher is idle, which is what lets the supervisor
/// start the replacement.
const MAX_AUTO_DRAIN_SECS: u64 = 180;

/// What the supervisor loop may do with new work on this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrainAction {
    /// Not draining: poll and claim normally.
    Claim,
    /// Draining: leave new work queued for the replacement image.
    HoldPaused,
    /// Binary-update drain past its 180s deadline while still busy: same pause,
    /// plus one escalation line so a stuck drain is visible.
    PausedOverdue,
}

fn drain_action(
    drain_claim_paused: bool,
    drain_is_sigusr1: bool,
    drain_elapsed: Option<Duration>,
    max_auto_drain: Duration,
    overdue_logged: bool,
) -> DrainAction {
    if !drain_claim_paused {
        return DrainAction::Claim;
    }
    let deadline_passed = drain_elapsed
        .map(|elapsed| elapsed >= max_auto_drain)
        .unwrap_or(false);
    // A binary update is one-way: the image on disk is already the replacement,
    // so this process never claims again. The 180s deadline only escalates a
    // stuck drain; it must not reopen claiming on the outdated image.
    if !drain_is_sigusr1 && deadline_passed && !overdue_logged {
        return DrainAction::PausedOverdue;
    }
    DrainAction::HoldPaused
}

/// Bounded rolling successor: after the 180s auto-update drain deadline the
/// outdated process spawns the on-disk executable at most
/// `MAX_ROLLING_SPAWN_ATTEMPTS` times while it keeps draining its own in-flight
/// turns and leases.
const MAX_ROLLING_SPAWN_ATTEMPTS: u32 = 3;
const ROLLING_SPAWN_RETRY_SECS: u64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RollingAction {
    None,
    Spawn,
}

fn rolling_successor_action(
    drain_is_sigusr1: bool,
    overdue: bool,
    spawn_attempts: u32,
    last_attempt: Option<Duration>,
) -> RollingAction {
    if drain_is_sigusr1 || !overdue {
        return RollingAction::None;
    }
    if spawn_attempts >= MAX_ROLLING_SPAWN_ATTEMPTS {
        return RollingAction::None;
    }
    if let Some(elapsed) = last_attempt {
        if elapsed < Duration::from_secs(ROLLING_SPAWN_RETRY_SECS) {
            return RollingAction::None;
        }
    }
    RollingAction::Spawn
}

fn drain_marker_removable(drain_step: DrainAction, is_rolling_successor: bool) -> bool {
    drain_step == DrainAction::Claim && !is_rolling_successor
}

fn spawn_rolling_successor(
    exe_path: &Path,
    args: &[std::ffi::OsString],
) -> std::io::Result<std::process::Child> {
    Command::new(exe_path)
        .args(args)
        // The child must not clear the outdated parent's drain marker; the
        // marker stays until the old image exits.
        .env("RELAY_ROLLING_SUCCESSOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
}

fn self_exit_due(
    turns: i64,
    max_turns: i64,
    last_activity: Instant,
    first_started: Option<Instant>,
    idle_exit_secs: u64,
    wait_kickoff_secs: u64,
) -> bool {
    if max_turns > 0 && turns >= max_turns { return true; }
    let Some(fs) = first_started else { return false; };
    if turns > 0 && idle_exit_secs > 0 && last_activity.elapsed().as_secs() > idle_exit_secs { return true; }
    if turns == 0 && wait_kickoff_secs > 0 && fs.elapsed().as_secs() > wait_kickoff_secs { return true; }
    false
}

#[derive(Debug, PartialEq, Eq)]
enum TurnState { Running, Stalled, SilenceExceeded, CapExceeded }

/// Two-tier heartbeat + hard wall-clock ceiling (Temporal/Codex/Claude style):
/// - emitting events keeps a long turn alive past `idle` and `silence_kill`;
/// - silence >= `idle` flags the turn as stalled (warn-only);
/// - silence >= `silence_kill` (when non-zero) gracefully interrupts it;
/// - wall-clock elapsed >= `cap` gracefully stops it even if still chatty.
fn turn_state(start: Instant, last_event: Instant, idle: Duration, silence_kill: Duration, cap: Duration) -> TurnState {
    let now = Instant::now();
    if now.saturating_duration_since(start) >= cap { return TurnState::CapExceeded; }
    let silent = now.saturating_duration_since(last_event);
    if !silence_kill.is_zero() && silent >= silence_kill { return TurnState::SilenceExceeded; }
    if silent >= idle { return TurnState::Stalled; }
    TurnState::Running
}

/// Best-effort diagnostic snapshot of a runner process (CPU ticks and open
/// sockets). Strictly informational for stall logs — never used as a kill rule.
fn proc_diag(pid: u32) -> String {
    let mut parts = Vec::new();
    if let Ok(stat) = fs::read_to_string(format!("/proc/{}/stat", pid)) {
        if let Some(after_comm) = stat.rsplit_once(')').map(|(_, s)| s) {
            let fields: Vec<&str> = after_comm.split_whitespace().collect();
            // After ')': state is [0], utime is [11], stime is [12] (in clock ticks, usually 100 Hz).
            if fields.len() > 12 {
                let ut: u64 = fields[11].parse().unwrap_or(0);
                let st: u64 = fields[12].parse().unwrap_or(0);
                parts.push(format!("cpu {:.1}s", (ut + st) as f64 / 100.0));
            }
        }
    }
    if let Ok(rd) = fs::read_dir(format!("/proc/{}/fd", pid)) {
        let socks = rd.flatten().filter(|e| {
            fs::read_link(e.path()).map(|t| t.to_string_lossy().starts_with("socket:")).unwrap_or(false)
        }).count();
        parts.push(format!("sock {}", socks));
    }
    // Descendant tree: a harness spawns one shell per tool call, so runaway
    // tools (`git log --all -S` on a large repo) are grandchildren, not the
    // runner itself. Anonymous RSS is the part that can OOM a swap-less host.
    let tree = descendant_pids(pid as i32);
    if !tree.is_empty() {
        parts.push(format!("tree {} procs {} MiB anon", tree.len(), anon_mb(&tree)));
    }
    if parts.is_empty() { String::new() } else { format!(" · pid {} {}", pid, parts.join(" ")) }
}

/// Every live descendant of `root`, discovered by one /proc scan of parent pids.
/// Used because a harness may start each tool shell in a new session, which puts
/// it outside the runner's process group.
fn descendant_pids(root: i32) -> Vec<i32> {
    if root <= 0 { return Vec::new(); }
    let mut edges: Vec<(i32, i32)> = Vec::new();
    if let Ok(rd) = fs::read_dir("/proc") {
        for e in rd.flatten() {
            let name = e.file_name();
            let pid = match name.to_str().and_then(|s| s.parse::<i32>().ok()) {
                Some(p) if p > 0 && p != root => p,
                _ => continue,
            };
            if let Ok(stat) = fs::read_to_string(format!("/proc/{}/stat", pid)) {
                if let Some((_, after)) = stat.rsplit_once(')') {
                    let ppid = after.split_whitespace().nth(1).and_then(|s| s.parse::<i32>().ok());
                    if let Some(ppid) = ppid { edges.push((pid, ppid)); }
                }
            }
        }
    }
    let mut out: Vec<i32> = Vec::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for (pid, ppid) in &edges {
            if *ppid == parent && !out.contains(pid) {
                out.push(*pid);
                frontier.push(*pid);
            }
        }
    }
    out
}

/// Anonymous (non-file-backed) RSS of a pid set in MiB. Packfile-backed mmap of
/// a runaway `git` is reclaimable; anonymous growth is what can OOM the host.
fn anon_mb(pids: &[i32]) -> u64 {
    pids.iter().filter_map(|pid| fs::read_to_string(format!("/proc/{}/status", pid)).ok())
        .filter_map(|s| s.lines().find(|l| l.starts_with("RssAnon:"))
            .and_then(|l| l.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok())))
        .sum::<u64>() / 1024
}

/// True when the pid exists and is not a zombie (kill(pid, 0) reports zombies).
fn pid_running(pid: i32) -> bool {
    match fs::read_to_string(format!("/proc/{}/stat", pid)) {
        Ok(stat) => stat.rsplit_once(')')
            .map(|(_, after)| !after.trim_start().starts_with('Z'))
            .unwrap_or(false),
        Err(_) => false,
    }
}

#[derive(Clone)]
struct RunResult {
    output: String,
    succeeded: bool,
    timed_out: bool,
    cancelled: bool,
    spawn_error: Option<String>,
    error_detail: String,
    stderr_tail: String,
    trace_tail: String,
}

/// Final failure detail for one runner invocation (`RunResult.error_detail`).
///
/// A non-fatal warning is never a failure. `error_detail` being non-empty
/// disables both the `human-authorization` gate (`is_human_auth_blocked_only`)
/// and the clean-incomplete deferral (`clean_incomplete`), so recording a
/// harness notice here escalates a report whose open items are already bound by
/// valid `relay-blocker` blocks (#46658). Only a real `turn.failed`, a self
/// fence, or a non-zero runner exit may populate it; warnings stay in the trace
/// and in `StreamState.warning`.
fn resolve_error_detail(
    last_error: &str,
    warning: &str,
    fenced: bool,
    succeeded: bool,
    cancelled: bool,
    timed_out: bool,
    exit_code: Option<i32>,
) -> String {
    let mut detail = last_error.trim().to_string();
    if fenced && detail.is_empty() {
        detail = "lease renewal lost (self-fenced)".to_string();
    }
    // A non-zero runner exit is a real failure even when the CLI printed no
    // `turn.failed` event. The trailing warning is context: it often carries the
    // provider/limit cause the retry classification looks for.
    if detail.is_empty() && !succeeded && !cancelled && !timed_out {
        detail = match exit_code {
            Some(0) => String::new(),
            Some(code) => format!("runner exited with status {}", code),
            None => "runner exited without a status".to_string(),
        };
        let context = warning.trim();
        if !detail.is_empty() && !context.is_empty() {
            detail = format!("{}: {}", detail, one_line(context, 180));
        }
    }
    detail
}

fn runner_binary(cfg: &Config) -> &str {
    cfg.runner.as_str()
}

fn runner_in_path(bin: &str) -> bool {
    let p = Path::new(bin);
    if p.components().count() > 1 { return p.is_file(); }
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            if dir.join(bin).is_file() { return true; }
        }
    }
    false
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Summarize search/knowledge tool usage from the execution trace so operators
/// can see whether agents use nmem/codebase-memory-mcp or fall back to grep.
fn tool_usage_note(trace: &str) -> Option<String> {
    let (mut nmem, mut cbm, mut grep, mut total) = (0usize, 0usize, 0usize, 0usize);
    for line in trace.lines() {
        let Some(("->", rest)) = runner::trace_tag_and_body(line) else { continue };
        total += 1;
        let low = rest.to_ascii_lowercase();
        let (tool, detail) = low.split_once(" · ").unwrap_or((low.as_str(), ""));
        let tool = tool.trim();
        if tool.contains("nowledge-mem") || tool.contains("nmem")
            || ((tool == "bash" || tool == "shell" || tool == "exec") && detail.contains("nmem ")) {
            nmem += 1;
        } else if tool.contains("codebase-memory") || tool.contains("codebase_memory") {
            cbm += 1;
        } else if tool == "grep" || tool == "rg"
            || ((tool == "bash" || tool == "shell" || tool == "exec")
                && detail.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|w| w == "grep" || w == "rg")) {
            grep += 1;
        }
    }
    if total == 0 { return None; }
    Some(format!("tools: nmem={} cbm={} grep={} total={}", nmem, cbm, grep, total))
}

/// Unwrap a leading (or multi-level) Relay report JSON envelope
/// (`{"v":1,"status":"...","narrative":"..."}`) that an agent occasionally
/// echoes as its own CLI text output, preserving any trailing turn text
/// (e.g. `\n\n---\n...`) after the closing brace.
fn unwrap_nested_report_json(raw: &str) -> String {
    let mut current = raw.to_string();
    for _ in 0..3 {
        let trimmed = current.trim_start();
        if !trimmed.starts_with('{') {
            break;
        }
        let prefix: String = trimmed.chars().take(128).collect();
        if !prefix.contains("\"narrative\"") && !(prefix.contains("\"v\"") && prefix.contains("\"status\"")) {
            break;
        }
        let mut depth: i32 = 0;
        let mut in_str = false;
        let mut esc = false;
        let mut end_idx: Option<usize> = None;
        for (i, b) in trimmed.bytes().enumerate() {
            if in_str {
                if esc {
                    esc = false;
                } else if b == b'\\' {
                    esc = true;
                } else if b == b'"' {
                    in_str = false;
                }
                continue;
            }
            match b {
                b'"' => in_str = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end_idx = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end_idx else { break };
        let head = &trimmed[..=end];
        let tail = trimmed[end + 1..].trim();
        if !(head.contains("\"v\"") && head.contains("\"status\"")) {
            break;
        }
        let Some(narrative) = runner::json_str_field(head, "narrative") else {
            break;
        };
        if tail.is_empty() {
            current = narrative;
        } else if narrative.trim().is_empty() {
            current = tail.to_string();
        } else {
            current = format!("{}\n\n{}", narrative.trim_end(), tail);
        }
    }
    current
}

/// One report, structured: the web layer renders fields, it never parses
/// markers out of a body. `status` and `chip` say why a run ended the way it
/// did, `narrative` is the agent's own text, `trace` is the tail of its
/// execution trace and `notes` are the loop's dispatch/limits notes.
fn report_json(name: &str, result: &RunResult, notes: &[String]) -> String {
    report_json_with_diff(name, result, notes, None, &[])
}

/// Report narrative for a provider billing failure (HTTP 402 /
/// `insufficient_balance`). The provider rejected the turn before it completed,
/// so the report explains the non-retryable billing error, records what was
/// skipped, and binds an operator blocker instead of leaving an empty report
/// that would wake a new L1 review loop. `partial` keeps any preamble/text that
/// arrived before the rejection and marks it as partial output.
fn provider_billing_narrative(name: &str, detail: &str, partial: bool) -> String {
    let why = one_line(detail.trim(), 240);
    let lead = if partial {
        format!(
            "Provider billing error stopped agent {name} before the turn completed; the text above is partial output.\n\n"
        )
    } else {
        format!("Provider billing error blocked agent {name}; no model turn completed.\n\n")
    };
    format!(
        "{lead}\
         - error: {why}\n\
         - retry: non-retryable provider error; automatic rate-limit retry and execution-gate repair were skipped.\n\
         - next action: operator must resolve the workspace billing/recharge state, then re-run the task.\n\n\
         ```relay-blocker\n\
         kind: human-authorization\n\
         target: successor\n\
         owner: operator\n\
         reason: provider billing error ({why}) requires operator workspace recharge before retry\n\
         ```\n"
    )
}

const MAX_REPORT_TRACE_BYTES: usize = 8 * 1024;
const MAX_REPORT_DOC_BYTES: usize = 4 * 1024;
const MAX_REPORT_DOCS_TOTAL_BYTES: usize = 8 * 1024;

/// Bound the trace array committed to Raft while preserving warning (`!!`) lines
/// and the newest execution tail so one verbose turn cannot bloat Raft snapshots.
fn bound_report_trace(lines: Vec<String>, max_bytes: usize) -> Vec<String> {
    let total: usize = lines.iter().map(|l| l.len() + 4).sum();
    if total <= max_bytes { return lines; }
    let mut kept_rev: Vec<String> = Vec::new();
    let mut used = 0usize;
    for line in lines.iter().rev() {
        let cost = line.len() + 4;
        if used + cost > max_bytes && !kept_rev.is_empty() { break; }
        kept_rev.push(line.clone());
        used += cost;
    }
    kept_rev.reverse();
    let dropped = lines.len().saturating_sub(kept_rev.len());
    if dropped > 0 {
        kept_rev.insert(0, format!("+0s :: trace trimmed ({} older lines omitted to bound Raft payload)", dropped));
    }
    kept_rev
}

/// Pre-emit chart lint: flag any `relay-chart` block that mixes memory units
/// (GiB/MiB/RSS) with CPU/ratio/latency units in the same chart.
fn lint_report_charts(narrative: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut in_chart = false;
    let mut buf = String::new();
    for line in narrative.lines() {
        let t = line.trim();
        if !in_chart && t.starts_with("```relay-chart") {
            in_chart = true;
            buf.clear();
            continue;
        }
        if in_chart && t.starts_with("```") {
            in_chart = false;
            let low = buf.to_ascii_lowercase();
            let has_mem = low.contains("gib") || low.contains("mib") || low.contains("rss") || low.contains("\"mb\"");
            let has_cpu_or_ratio = low.contains("cpu") || low.contains("\"ratio\"") || low.contains("\"%\"");
            if has_mem && has_cpu_or_ratio {
                warnings.push("pre-emit chart-lint: mixed physical units in relay-chart; split CPU and memory into separate charts".to_string());
            }
            buf.clear();
            continue;
        }
        if in_chart {
            buf.push_str(line);
            buf.push('\n');
        }
    }
    warnings
}

/// Detect cross-domain contamination between a root thread and a child dispatch
/// (for example, CDN 1h jitter work injected into a TLB query-cache root).
fn detect_cross_domain_drift(root_body: &str, child_body: &str) -> Option<String> {
    let r = root_body.to_ascii_lowercase();
    let c = child_body.to_ascii_lowercase();
    let r_tlb = r.contains("tlb") || r.contains("query-selection-cache") || r.contains("query-cache") || r.contains("rowcache");
    let r_cdn = r.contains("cdn") && (r.contains("抖动") || r.contains("hourly") || r.contains("1h") || r.contains("1小时"));
    let c_tlb = c.contains("tlb") || c.contains("query-selection-cache") || c.contains("query-cache") || c.contains("rowcache");
    let c_cdn = c.contains("cdn") && (c.contains("抖动") || c.contains("hourly") || c.contains("1h") || c.contains("1小时") || c.contains("cdn seed"));
    if r_tlb && !r_cdn && c_cdn && !c_tlb {
        return Some("domain-drift: CDN hourly/seed work dispatched under a TLB query-cache root; open an independent root task".into());
    }
    if r_cdn && !r_tlb && c_tlb && !c_cdn {
        return Some("domain-drift: TLB query-cache work dispatched under a CDN root; open an independent root task".into());
    }
    None
}

/// Minimal strict JSON scanner (std-only) used to validate lifted receipts.
struct JsonScan<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
}

impl<'a> JsonScan<'a> {
    fn skip_ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() { self.i += 1; }
    }
    fn lit(&mut self, t: &str) -> bool {
        if self.s[self.i..].starts_with(t) { self.i += t.len(); true } else { false }
    }
    fn parse_string(&mut self) -> bool {
        if self.i >= self.b.len() || self.b[self.i] != b'"' { return false; }
        self.i += 1;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c == b'"' { self.i += 1; return true; }
            if c == b'\\' {
                self.i += 1;
                if self.i >= self.b.len() { return false; }
                match self.b[self.i] {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => self.i += 1,
                    b'u' => {
                        self.i += 1;
                        for _ in 0..4 {
                            if self.i >= self.b.len() || !self.b[self.i].is_ascii_hexdigit() {
                                return false;
                            }
                            self.i += 1;
                        }
                    }
                    _ => return false,
                }
                continue;
            }
            if c < 0x20 { return false; }
            match self.s[self.i..].chars().next() {
                Some(ch) => self.i += ch.len_utf8(),
                None => return false,
            }
        }
        false
    }
    fn parse_number(&mut self) -> bool {
        if self.i < self.b.len() && self.b[self.i] == b'-' { self.i += 1; }
        if self.i >= self.b.len() || !self.b[self.i].is_ascii_digit() { return false; }
        if self.b[self.i] == b'0' {
            self.i += 1;
        } else {
            while self.i < self.b.len() && self.b[self.i].is_ascii_digit() { self.i += 1; }
        }
        if self.i < self.b.len() && self.b[self.i] == b'.' {
            self.i += 1;
            if self.i >= self.b.len() || !self.b[self.i].is_ascii_digit() { return false; }
            while self.i < self.b.len() && self.b[self.i].is_ascii_digit() { self.i += 1; }
        }
        if self.i < self.b.len() && (self.b[self.i] == b'e' || self.b[self.i] == b'E') {
            self.i += 1;
            if self.i < self.b.len() && (self.b[self.i] == b'+' || self.b[self.i] == b'-') {
                self.i += 1;
            }
            if self.i >= self.b.len() || !self.b[self.i].is_ascii_digit() { return false; }
            while self.i < self.b.len() && self.b[self.i].is_ascii_digit() { self.i += 1; }
        }
        true
    }
    fn parse_value(&mut self, depth: usize) -> bool {
        if depth > 32 { return false; }
        self.skip_ws();
        if self.i >= self.b.len() { return false; }
        match self.b[self.i] {
            b'"' => self.parse_string(),
            b'{' => {
                self.i += 1;
                self.skip_ws();
                if self.i < self.b.len() && self.b[self.i] == b'}' { self.i += 1; return true; }
                loop {
                    self.skip_ws();
                    if !self.parse_string() { return false; }
                    self.skip_ws();
                    if self.i >= self.b.len() || self.b[self.i] != b':' { return false; }
                    self.i += 1;
                    if !self.parse_value(depth + 1) { return false; }
                    self.skip_ws();
                    if self.i >= self.b.len() { return false; }
                    match self.b[self.i] {
                        b',' => self.i += 1,
                        b'}' => { self.i += 1; return true; }
                        _ => return false,
                    }
                }
            }
            b'[' => {
                self.i += 1;
                self.skip_ws();
                if self.i < self.b.len() && self.b[self.i] == b']' { self.i += 1; return true; }
                loop {
                    if !self.parse_value(depth + 1) { return false; }
                    self.skip_ws();
                    if self.i >= self.b.len() { return false; }
                    match self.b[self.i] {
                        b',' => self.i += 1,
                        b']' => { self.i += 1; return true; }
                        _ => return false,
                    }
                }
            }
            b't' => self.lit("true"),
            b'f' => self.lit("false"),
            b'n' => self.lit("null"),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => false,
        }
    }
}

fn is_valid_json(s: &str) -> bool {
    let mut sc = JsonScan { s, b: s.as_bytes(), i: 0 };
    if !sc.parse_value(0) { return false; }
    sc.skip_ws();
    sc.i == sc.b.len()
}

/// Parse top-level fields of a JSON object starting at `s`, returning each
/// key with its value byte range. Trailing text after the closing brace is
/// allowed so an echoed report envelope can be scanned before unwrapping.
fn top_level_object_fields(s: &str) -> Option<Vec<(String, (usize, usize))>> {
    let b = s.as_bytes();
    if b.first() != Some(&b'{') { return None; }
    let mut i = 1usize;
    let mut out = Vec::new();
    let skip_ws = |i: &mut usize| {
        while *i < b.len() && b[*i].is_ascii_whitespace() { *i += 1; }
    };
    skip_ws(&mut i);
    if i < b.len() && b[i] == b'}' { return Some(out); }
    loop {
        skip_ws(&mut i);
        if i >= b.len() || b[i] != b'"' { return None; }
        let key_start = i + 1;
        let mut j = key_start;
        let mut esc = false;
        let mut key_end = None;
        while j < b.len() {
            if esc { esc = false; j += 1; continue; }
            match b[j] {
                b'\\' => { esc = true; j += 1; }
                b'"' => { key_end = Some(j); j += 1; break; }
                _ => j += 1,
            }
        }
        let ke = key_end?;
        let key = s[key_start..ke].to_string();
        i = j;
        skip_ws(&mut i);
        if i >= b.len() || b[i] != b':' { return None; }
        i += 1;
        skip_ws(&mut i);
        let val_start = i;
        let mut sc = JsonScan { s, b, i };
        if !sc.parse_value(0) { return None; }
        let val_end = sc.i;
        out.push((key, (val_start, val_end)));
        i = val_end;
        skip_ws(&mut i);
        if i >= b.len() { return None; }
        match b[i] {
            b',' => i += 1,
            b'}' => { i += 1; break; }
            _ => return None,
        }
    }
    Some(out)
}

fn top_field<'a>(s: &'a str, fields: &[(String, (usize, usize))], key: &str) -> Option<&'a str> {
    fields.iter().find(|(k, _)| k == key).map(|(_, (a, b))| s[*a..*b].trim())
}
fn json_string_content(v: &str) -> Option<&str> {
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        if inner.contains('\\') { return None; }
        Some(inner)
    } else {
        None
    }
}
fn is_lower_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn is_commit_hex(s: &str) -> bool { is_lower_hex(s, 40) || is_lower_hex(s, 64) }
fn valid_principal_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'@'))
}
fn valid_scope_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'/' | b'=' | b'+' | b'@'))
}
fn valid_attestation_text(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && !s.trim().is_empty()
        && !s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

/// A receipt envelope is only lifted when it is valid JSON carrying the full
/// typed evidence schema at top level; malformed/partial blocks stay narrative.
fn is_receipt_json_object(s: &str) -> bool {
    if !is_valid_json(s) { return false; }
    let Some(fields) = top_level_object_fields(s) else { return false; };
    let str_field = |k: &str| -> Option<&str> { top_field(s, &fields, k).and_then(json_string_content) };
    if top_field(s, &fields, "schema_version") != Some("1") { return false; }
    let Some(rt) = str_field("receipt_type") else { return false; };
    if !matches!(rt, "gate_dev" | "gate_release" | "test" | "deploy" | "soak"
        | "review" | "readback" | "audit" | "benchmark" | "verification") { return false; }
    let Some(sc) = str_field("source_commit") else { return false; };
    if !is_commit_hex(sc) { return false; }
    if let Some(ts) = top_field(s, &fields, "target_sha") {
        if let Some(t) = json_string_content(ts) {
            if !t.is_empty() && !is_commit_hex(t) { return false; }
        } else if ts != "null" {
            return false;
        }
    }
    let Some(crit) = str_field("criteria_sha256") else { return false; };
    if !is_lower_hex(crit, 64) { return false; }
    let Some(dig) = str_field("artifact_digest") else { return false; };
    if !is_lower_hex(dig, 64) { return false; }
    let Some(level) = str_field("verification_level") else { return false; };
    if !matches!(level, "producer_reported" | "service_attested" | "independently_read") { return false; }
    let Some(producer) = str_field("producer_principal") else { return false; };
    if !valid_principal_token(producer) { return false; }
    let Some(verdict) = str_field("verdict") else { return false; };
    if !matches!(verdict, "pass" | "fail" | "warn" | "waiting" | "unknown") { return false; }
    let Some(scope) = str_field("scope") else { return false; };
    if !valid_scope_token(scope) { return false; }
    if let Some(w) = top_field(s, &fields, "window") {
        if let Some(wv) = json_string_content(w) {
            if !wv.is_empty() && !valid_scope_token(wv) { return false; }
        } else if w != "null" {
            return false;
        }
    }
    if let Some(e) = top_field(s, &fields, "expires_ts").or_else(|| top_field(s, &fields, "expires_at")) {
        if e != "null" && (e.is_empty() || !e.bytes().all(|b| b.is_ascii_digit())) { return false; }
    }
    let verifier = str_field("verifier_principal").unwrap_or("");
    if level == "producer_reported" {
        if !verifier.is_empty() || verdict == "pass" { return false; }
    } else {
        if !valid_principal_token(verifier) || verifier == producer { return false; }
        let att = str_field("attestation")
            .or_else(|| str_field("readback"))
            .or_else(|| str_field("signature"))
            .or_else(|| str_field("evidence_ref"))
            .unwrap_or("");
        if !valid_attestation_text(att) { return false; }
    }
    true
}

/// Lift a top-level `receipt` object already embedded in an agent-echoed
/// report JSON envelope before `unwrap_nested_report_json` strips that envelope.
fn extract_inline_receipt_json(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start();
    if !trimmed.starts_with('{') { return None; }
    let fields = top_level_object_fields(trimmed)?;
    let (start, end) = fields.into_iter().find(|(k, _)| k == "receipt")?.1;
    let obj = &trimmed[start..end];
    if is_receipt_json_object(obj) { Some(obj.to_string()) } else { None }
}

/// Extract a fenced ```relay-receipt JSON block from the report narrative.
fn extract_relay_receipt(narrative: &str) -> Option<String> {
    let mut in_block = false;
    let mut buf = String::new();
    for line in narrative.lines() {
        let t = line.trim();
        if !in_block {
            if let Some(lang) = t.strip_prefix("```") {
                if lang.trim().eq_ignore_ascii_case("relay-receipt") {
                    in_block = true;
                    buf.clear();
                }
            }
            continue;
        }
        if t == "```" {
            let candidate = buf.trim().to_string();
            if is_receipt_json_object(&candidate) {
                return Some(candidate);
            }
            in_block = false;
            buf.clear();
            continue;
        }
        buf.push_str(line);
        buf.push('\n');
    }
    None
}

fn report_json_with_diff(
    name: &str,
    result: &RunResult,
    notes: &[String],
    diff: Option<&worktree::DiffSummary>,
    docs: &[worktree::DocAttachment],
) -> String {
    let unwrapped = unwrap_nested_report_json(&result.output);
    let output = unwrapped.trim();
    let billing_detail = provider_billing_detail(result);
    let auth_detail = provider_auth_detail(result);
    let (status, chip, narrative): (&str, String, String) = if result.cancelled {
        if output.is_empty() {
            ("stopped", "stopped by operator".into(), String::new())
        } else {
            ("stopped", "stopped by operator — partial output".into(), output.to_string())
        }
    } else if result.timed_out {
        if !output.is_empty() {
            ("timeout", "timed out — partial output".into(), output.to_string())
        } else if !result.stderr_tail.trim().is_empty() {
            ("timeout", format!("agent {} timed out; last log: {}", name, result.stderr_tail.trim()), String::new())
        } else {
            ("timeout", format!("agent {} timed out before producing output", name), String::new())
        }
    } else if let Some(detail) = billing_detail.as_deref() {
        let why = one_line(detail, 180);
        let narrative = if output.is_empty() {
            provider_billing_narrative(name, detail, false)
        } else {
            // A preamble-only or partial turn still hit the provider billing
            // wall; keep the text and append the blocker so the operator sees
            // the real 402 reason and a gate instead of a plain ok report.
            format!("{}\n\n{}", output, provider_billing_narrative(name, detail, true))
        };
        ("error", format!("agent {} blocked: provider billing error ({})", name, why), narrative)
    } else if let Some(detail) = auth_detail.as_deref() {
        let why = one_line(detail, 180);
        let blocker = format!(
            "Provider authentication expired (`401 Unauthorized`): `{}`.\n\n\
             ```relay-blocker\n\
             owner: operator\n\
             kind: auth\n\
             summary: Refresh runner login on host (e.g. `traex login`), then re-run this task.\n\
             ```",
            why
        );
        let narrative = if output.is_empty() {
            blocker
        } else {
            format!("{}\n\n{}", output, blocker)
        };
        ("error", format!("agent {} blocked: provider auth expired (401) — run traex login on host", name), narrative)
    } else if !result.succeeded && !output.is_empty() {
        let why = if !result.error_detail.trim().is_empty() {
            one_line(result.error_detail.trim(), 140)
        } else if !result.stderr_tail.trim().is_empty() {
            one_line(result.stderr_tail.trim(), 140)
        } else {
            "runner exited non-zero".into()
        };
        ("error", format!("failed (partial output): {}", why), output.to_string())
    } else if !output.is_empty() {
        ("ok", String::new(), output.to_string())
    } else if !result.error_detail.trim().is_empty() {
        ("error", format!("agent {} failed: {}", name, result.error_detail.trim()), String::new())
    } else if !result.stderr_tail.trim().is_empty() {
        ("error", format!("agent {} failed: {}", name, result.stderr_tail.trim()), String::new())
    } else {
        ("error", format!("agent {} produced no output", name), String::new())
    };
    let mut trace: Vec<String> = result.trace_tail.lines()
        .map(|l| l.trim_end())
        .filter(|l| !l.is_empty())
        .map(|l| {
            let cap = if matches!(runner::trace_tag_and_body(l), Some((">>", _))) { 1224 } else { 400 };
            if l.chars().count() > cap { l.chars().take(cap).collect::<String>() } else { l.to_string() }
        })
        .collect();
    if let Some(detail) = billing_detail.as_deref() {
        let low_trace = trace.join("\n").to_ascii_lowercase();
        if !low_trace.contains("402") && !low_trace.contains("insufficient_balance") {
            trace.push(format!("+0s !! provider billing error: {}", one_line(detail, 300)));
        }
    }
    let trace = bound_report_trace(trace, MAX_REPORT_TRACE_BYTES);
    // A failed/cancelled/timed-out turn is never evidence of a pass: only lift
    // receipts from successful reports so partial output cannot attest a gate.
    let receipt = if status == "ok" {
        extract_inline_receipt_json(&result.output)
            .or_else(|| extract_relay_receipt(&narrative))
    } else {
        None
    };
    let mut merged_notes: Vec<String> = notes.to_vec();
    for w in lint_report_charts(&narrative) {
        if !merged_notes.iter().any(|n| n == &w) {
            merged_notes.push(w);
        }
    }
    let mut out = String::from("{\"v\":1,\"status\":");
    out.push_str(&json_string(status));
    if !chip.is_empty() { out.push_str(",\"chip\":"); out.push_str(&json_string(&chip)); }
    out.push_str(",\"narrative\":"); out.push_str(&json_string(&narrative));
    out.push_str(",\"trace\":[");
    for (i, line) in trace.iter().enumerate() { if i > 0 { out.push(','); } out.push_str(&json_string(line)); }
    out.push_str("],\"notes\":[");
    for (i, note) in merged_notes.iter().enumerate() {
        if i > 0 { out.push(','); }
        out.push_str(&json_string(truncate_reply(note.trim(), 300).as_str()));
    }
    out.push_str("]");
    if let Some(receipt) = receipt {
        out.push_str(",\"receipt\":");
        out.push_str(&receipt);
    }
    if let Some(d) = diff {
        out.push_str(&format!(",\"diff\":{{\"sha256\":{},\"adds\":{},\"dels\":{},\"truncated\":{},\"files\":[",
            json_string(&d.hash), d.adds, d.dels, if d.truncated { "true" } else { "false" }));
        for (i, f) in d.files.iter().enumerate() {
            if i > 0 { out.push(','); }
            out.push_str(&format!("{{\"path\":{},\"adds\":{},\"dels\":{}}}",
                json_string(&f.path), f.adds, f.dels));
        }
        out.push_str("],\"patch\":");
        out.push_str(&json_string(&d.patch));
        out.push('}');
    }
    if !docs.is_empty() {
        out.push_str(",\"docs\":[");
        let mut docs_used = 0usize;
        for (i, doc) in docs.iter().enumerate() {
            if i > 0 { out.push(','); }
            let rem = MAX_REPORT_DOCS_TOTAL_BYTES.saturating_sub(docs_used);
            let cap = rem.min(MAX_REPORT_DOC_BYTES);
            let trimmed = doc.content.len() > cap;
            let body = if trimmed { truncate_reply(&doc.content, cap) } else { doc.content.clone() };
            docs_used += body.len();
            out.push_str(&format!("{{\"path\":{},\"content\":{},\"truncated\":{}}}",
                json_string(&doc.path),
                json_string(&body),
                if doc.truncated || trimmed { "true" } else { "false" }));
        }
        out.push(']');
    }
    out.push('}');
    out
}

fn post_progress(c: *mut MbpClient, from: &str, to: &str, body: &str, reply_to: i64) {
    let cfrom = cstr(from); let cto = cstr(to); let cbody = cstr(body); let ckind = cstr("progress");
    unsafe { let _ = mbp_send(c, cfrom.as_ptr(), cto.as_ptr(), cbody.as_ptr(), ckind.as_ptr(), reply_to); }
    maybe_renew_lease(c, from, reply_to);
}

fn extract_mentions(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_' | b'.')) {
                j += 1;
            }
            if j > start {
                let m = body[start..j].to_string();
                if !out.contains(&m) { out.push(m); }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// Return the on-disk path of our own executable, stripping Linux's ` (deleted)`
/// suffix when the running binary was atomically replaced via rename/unlink.
fn self_exe_path() -> Option<std::path::PathBuf> {
    let p = env::current_exe().ok()?;
    let s = p.to_string_lossy();
    if let Some(clean) = s.strip_suffix(" (deleted)") {
        Some(std::path::PathBuf::from(clean))
    } else {
        Some(p)
    }
}

/// Fingerprint of a binary on disk: (inode, size, mtime_ms).
/// Uses Unix metadata so atomic `mv` replacements are detected even with same size/mtime.
#[cfg(unix)]
fn binary_fingerprint(path: &Path) -> Option<(u64, u64, u128)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 { return None; }
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis();
    Some((meta.ino(), meta.len(), mtime))
}

#[cfg(unix)]
fn binary_is_settled(path: &Path, settle: Duration) -> bool {
    let Ok(meta) = fs::metadata(path) else { return false };
    let Ok(mtime) = meta.modified() else { return false };
    mtime.elapsed().map(|age| age >= settle).unwrap_or(false)
}

/// Return true if the binary on disk differs from `start_fp` and has been
/// untouched for at least `settle` (avoids restarting mid-build/mid-copy).
#[cfg(unix)]
fn binary_update_ready(path: &Path, start_fp: (u64, u64, u128), settle: Duration) -> bool {
    match binary_fingerprint(path) {
        Some(cur) if cur != start_fp => binary_is_settled(path, settle),
        _ => false,
    }
}

fn is_direct_recipient(agent: &str, recipients: &[String]) -> bool {
    recipients.len() == 1 && recipients[0] == agent
}

fn should_trigger_for_mentions(self_name: &str, body: &str, depth: i32) -> bool {
    // Delegated dispatches / escalations / callbacks (depth > 0) are explicitly
    // addressed via `to: ["@agent"]` by relayd; body text frequently references
    // collaborating agents (@flowkit, @e2e, etc.) and must never be skipped.
    if depth > 0 || parse_callback_subtask_id(body).is_some() {
        return true;
    }
    let mentions = extract_mentions(body);
    if mentions.is_empty() { return true; }
    if mentions.iter().any(|m| m == "all" || m == "everyone" || m == self_name) {
        return true;
    }
    false
}
/// Strip ANSI escape sequences (CSI, OSC, and 2-byte ESC codes) so colored
/// tool output (e.g. `jq -C`, compiler diagnostics) neither wastes byte
/// budgets nor splits secret patterns across color codes.
fn strip_ansi(s: &str) -> String {
    if !s.contains('\x1b') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    // CSI: ESC [ [0-?]* [ -/]* [@-~]
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' => {
                    // OSC: ESC ] ... (BEL | ESC \), bounded to avoid eating whole output on unterminated OSC
                    i += 1;
                    let osc_start = i;
                    let mut closed = false;
                    while i < bytes.len() && i - osc_start < 512 && bytes[i] != b'\n' {
                        if bytes[i] == 0x07 {
                            i += 1;
                            closed = true;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            closed = true;
                            break;
                        }
                        i += 1;
                    }
                    if !closed {
                        // Advance to a UTF-8 char boundary safely
                        while i < bytes.len() && !s.is_char_boundary(i) {
                            i += 1;
                        }
                    }
                }
                _ => {
                    // 2-byte ESC sequence: advance by a full UTF-8 char so `"\x1bé"` never panics
                    let step = s[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                    i += step;
                }
            }
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_env_var_ref(v: &str) -> bool {
    if let Some(inner) = v.strip_prefix("${").and_then(|x| x.strip_suffix('}')) {
        return !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    if let Some(name) = v.strip_prefix('$') {
        return !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    }
    false
}

fn is_secret_placeholder(val: &str) -> bool {
    let v = val.trim();
    if v.is_empty() || v.len() < 8 {
        return true;
    }
    if is_env_var_ref(v) || (v.starts_with('<') && v.ends_with('>')) {
        return true;
    }
    let low = v.to_ascii_lowercase();
    low.starts_with("your_")
        || low.starts_with("your-")
        || low.starts_with("process.env.")
        || matches!(
            low.as_str(),
            "redacted"
                | "[redacted]"
                | "credentials"
                | "changeme"
                | "authentication"
                | "authorization"
                | "header"
                | "scheme"
                | "token"
                | "placeholder"
        )
}

fn is_secret_delim(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}')
}

/// Mask bearer/token credentials and common API key prefixes after ANSI
/// stripping, while leaving documentation placeholders (`$API_KEY`,
/// `${API_KEY}`, `<your-token>`, `YOUR_API_KEY`, `process.env.KEY`) untouched.
fn redact_secrets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let prev_word_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        // 1. Bearer <val> (any horizontal whitespace + optional quote) or Authorization ... token <val>
        let mut kw_len: Option<usize> = None;
        if prev_word_boundary {
            if bytes.get(i..i + 6).map(|b| b.eq_ignore_ascii_case(b"bearer")).unwrap_or(false) {
                kw_len = Some(6);
            } else if bytes.get(i..i + 5).map(|b| b.eq_ignore_ascii_case(b"token")).unwrap_or(false) {
                let mut start = out.len().saturating_sub(32);
                while start < out.len() && !out.is_char_boundary(start) {
                    start += 1;
                }
                let before = out[start..].to_ascii_lowercase();
                if before.contains("authorization") {
                    kw_len = Some(5);
                }
            }
        }
        if let Some(klen) = kw_len {
            let mut ws_end = i + klen;
            while ws_end < bytes.len() && matches!(bytes[ws_end], b' ' | b'\t') {
                ws_end += 1;
            }
            if ws_end > i + klen {
                let quote_len = if ws_end < bytes.len() && matches!(bytes[ws_end], b'"' | b'\'') { 1 } else { 0 };
                let val_start = ws_end + quote_len;
                let starts_brace_env = bytes.get(val_start..val_start + 2) == Some(b"${");
                let mut val_end = val_start;
                while val_end < bytes.len() && !is_secret_delim(bytes[val_end]) {
                    val_end += 1;
                }
                if starts_brace_env && bytes.get(val_end) == Some(&b'}') {
                    val_end += 1;
                }
                while val_end > val_start && !s.is_char_boundary(val_end) {
                    val_end -= 1;
                }
                let val = &s[val_start..val_end];
                if !is_secret_placeholder(val) {
                    out.push_str(&s[i..val_start]);
                    out.push_str("[REDACTED]");
                    i = val_end;
                    continue;
                }
            }
        }

        // 2. High-confidence vendor key prefixes (sk-..., ghp_..., gho_..., github_pat_..., AKIA...)
        if prev_word_boundary {
            let rem = &s[i..];
            let prefix_match = ["sk-", "ghp_", "gho_", "github_pat_", "AKIA"]
                .iter()
                .find(|p| rem.starts_with(*p));
            if let Some(pfx) = prefix_match {
                let mut val_end = i + pfx.len();
                while val_end < bytes.len() && !is_secret_delim(bytes[val_end]) {
                    val_end += 1;
                }
                while val_end > i && !s.is_char_boundary(val_end) {
                    val_end -= 1;
                }
                let val = &s[i..val_end];
                if val.len() >= pfx.len() + 12 && !is_secret_placeholder(val) {
                    out.push_str("[REDACTED]");
                    i = val_end;
                    continue;
                }
            }
        }

        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Collapse carriage-return progress bars (`\r`) so each line keeps only the
/// final terminal frame (Oppi trajectory optimization: prevents progress bars
/// from wasting context tokens). Preserves `\r\n` line endings as `\n`.
fn collapse_carriage_returns(s: &str) -> String {
    if !s.contains('\r') {
        return s.to_string();
    }
    let norm = s.replace("\r\n", "\n");
    norm.split('\n')
        .map(|line| {
            line.rsplit('\r')
                .find(|part| !part.is_empty())
                .unwrap_or("")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Clean runner/report output in canonical order: strip ANSI colors first
/// (so colors cannot hide secrets or bloat budgets), collapse `\r` progress
/// bars, then redact secrets.
fn clean_output_text(s: &str) -> String {
    let no_ansi = strip_ansi(s);
    let no_cr = collapse_carriage_returns(&no_ansi);
    redact_secrets(&no_cr)
}

const OVERFLOW_FILE_CAP_BYTES: usize = 4 * 1024 * 1024;
const OVERFLOW_DIR_CAP_BYTES: u64 = 100 * 1024 * 1024;
const OVERFLOW_MAX_FILES: usize = 256;

static OVERFLOW_SEQ: AtomicU64 = AtomicU64::new(0);

/// Spill redacted, unclipped output to a `0600` file in a verified `0700`
/// non-symlink directory before middle-truncation. Caps per-file size at 4 MiB,
/// total directory bytes at `dir_cap`, and file count at `OVERFLOW_MAX_FILES`.
/// Returns `(path, archive_clipped)`.
fn spill_overflow_archive(
    dir: &Path,
    tag: &str,
    cleaned_full: &str,
    dir_cap: u64,
) -> Option<(std::path::PathBuf, bool)> {
    if cleaned_full.is_empty() {
        return None;
    }
    // Fail closed if `dir` is an existing symlink (prevents chmod/write redirection)
    if let Ok(md) = fs::symlink_metadata(dir) {
        if md.file_type().is_symlink() || !md.is_dir() {
            return None;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut db = fs::DirBuilder::new();
        db.recursive(true).mode(0o700);
        db.create(dir).ok()?;
        let md = fs::symlink_metadata(dir).ok()?;
        if md.file_type().is_symlink() || !md.is_dir() {
            return None;
        }
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).ok()?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir).ok()?;
    }

    let safe_tag: String = tag
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(24)
        .collect();
    let safe_tag = if safe_tag.is_empty() { "out".to_string() } else { safe_tag };

    let archive_clipped = cleaned_full.len() > OVERFLOW_FILE_CAP_BYTES;
    let to_write = if archive_clipped {
        let mut end = OVERFLOW_FILE_CAP_BYTES;
        while end > 0 && !cleaned_full.is_char_boundary(end) {
            end -= 1;
        }
        &cleaned_full[..end]
    } else {
        cleaned_full
    };

    let pid = std::process::id();
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = OVERFLOW_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("relay-ovf-{}-{}-{}-{}.log", safe_tag, ms, pid, seq));

    #[cfg(unix)]
    let file_res = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
    };
    #[cfg(not(unix))]
    let file_res = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path);

    let mut f = file_res.ok()?;
    if f.write_all(to_write.as_bytes()).is_err() {
        let _ = fs::remove_file(&path);
        return None;
    }

    // Ring eviction: drop oldest `relay-ovf-*.log` files when exceeding dir_cap or file count cap.
    if let Ok(rd) = fs::read_dir(dir) {
        let mut entries: Vec<(std::time::SystemTime, String, u64, std::path::PathBuf)> = Vec::new();
        let mut total: u64 = 0;
        for ent in rd.flatten() {
            let p = ent.path();
            let fname = ent.file_name().to_string_lossy().to_string();
            if !fname.starts_with("relay-ovf-") || !fname.ends_with(".log") {
                continue;
            }
            if let Ok(md) = ent.metadata() {
                if md.is_file() {
                    let sz = md.len();
                    total = total.saturating_add(sz);
                    let mtime = md.modified().unwrap_or(std::time::UNIX_EPOCH);
                    entries.push((mtime, fname, sz, p));
                }
            }
        }
        if total > dir_cap || entries.len() > OVERFLOW_MAX_FILES {
            entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            let mut remaining = entries.len();
            for (_, _, sz, p) in entries {
                if total <= dir_cap && remaining <= OVERFLOW_MAX_FILES {
                    break;
                }
                if p == path {
                    continue;
                }
                if fs::remove_file(&p).is_ok() {
                    total = total.saturating_sub(sz);
                    remaining = remaining.saturating_sub(1);
                }
            }
        }
    }

    Some((path, archive_clipped))
}

/// Truncate long runner/report output using Oppi's empirically optimal
/// 1/3 head + 2/3 tail strategy on UTF-8 line boundaries (66% of errors and
/// final verdicts appear in the tail, 33% in the head). When `spill_dir` is
/// provided and truncation occurs with enough budget for the path note, spills
/// the unclipped redacted output to a `0600` file and includes its path in the
/// omission marker.
fn truncate_reply_with_spill(
    s: &str,
    max_bytes: usize,
    spill_dir: Option<&Path>,
    tag: &str,
) -> String {
    let clean = clean_output_text(s);
    if clean.len() <= max_bytes {
        return clean;
    }
    if max_bytes < 128 {
        let mut end = max_bytes;
        while end > 0 && !clean.is_char_boundary(end) {
            end -= 1;
        }
        let mut out = clean[..end].to_string();
        out.push_str("\n...[truncated by relay-loop]");
        return out;
    }
    let spilled = spill_dir
        .and_then(|d| spill_overflow_archive(d, tag, &clean, OVERFLOW_DIR_CAP_BYTES));
    let mut full_note = spilled
        .as_ref()
        .map(|(p, clipped)| {
            if *clipped {
                format!(" Archive (first 4 MiB): {}.", p.display())
            } else {
                format!(" Full: {}.", p.display())
            }
        })
        .unwrap_or_default();

    // If a very long path leaves insufficient room for head+tail, omit the path note rather than dropping the marker.
    if max_bytes.saturating_sub(72 + full_note.len()) < 24 {
        full_note.clear();
    }
    let marker_reserve = 72 + full_note.len();
    let content_budget = max_bytes.saturating_sub(marker_reserve);
    let head_budget = content_budget / 3;
    let tail_budget = content_budget - head_budget;

    let mut head_lim = head_budget.min(clean.len());
    while head_lim > 0 && !clean.is_char_boundary(head_lim) {
        head_lim -= 1;
    }
    let head_end = match clean[..head_lim].rfind('\n') {
        Some(pos) if pos >= head_lim / 2 => pos + 1,
        _ => head_lim,
    };

    let mut tail_lim = clean.len().saturating_sub(tail_budget);
    while tail_lim < clean.len() && !clean.is_char_boundary(tail_lim) {
        tail_lim += 1;
    }
    let tail_start = match clean[tail_lim..].find('\n') {
        Some(rel) if rel <= tail_budget / 2 => tail_lim + rel + 1,
        _ => tail_lim,
    };

    let head = &clean[..head_end];
    let tail = &clean[tail_start..];
    let total_lines = clean.lines().count().max(1);
    let first_omitted = (head.bytes().filter(|&b| b == b'\n').count() + 1).min(total_lines);
    let last_idx = tail_start.saturating_sub(1).max(head_end);
    let last_omitted = (clean[..last_idx].bytes().filter(|&b| b == b'\n').count() + 1)
        .clamp(first_omitted, total_lines);
    let omitted_bytes = tail_start.saturating_sub(head_end);
    let lead_nl = if head.is_empty() || head.ends_with('\n') { "" } else { "\n" };
    format!(
        "{}{}[... {} bytes omitted (lines {}-{} of {}).{} ...]\n{}",
        head, lead_nl, omitted_bytes, first_omitted, last_omitted, total_lines, full_note, tail
    )
}

fn truncate_reply(s: &str, max_bytes: usize) -> String {
    truncate_reply_with_spill(s, max_bytes, None, "reply")
}

fn is_noise_stderr(line: &str) -> bool {
    let l = line.trim();
    l.is_empty()
        || l.starts_with("[tok-speed]")
        || l.starts_with("[nmem-memory]")
        || l.starts_with("[clipvault-session]")
        || l.starts_with("Warning: No project session found")
        || l.contains("codex_memories_write::")
}

/// True for a provider billing/credit rejection (HTTP 402,
/// `insufficient_balance`, `first_recharge_required`). This is a non-retryable
/// provider error: rate-limit backoff and execution-gate repair retries cannot
/// fix it, and it needs an operator blocker rather than a new review loop.
fn is_provider_billing_error(detail: &str) -> bool {
    let low = detail.to_ascii_lowercase();
    low.contains("insufficient_balance")
        || low.contains("insufficient balance")
        || low.contains("first_recharge_required")
        || low.contains("http 402")
        || low.starts_with("402:")
        || low.contains("status 402")
        || low.contains("(402")
}

/// Billing failure detail carried by a failed run, preferring `error_detail`
/// and falling back to `stderr_tail` for runners that reported it there.
fn provider_billing_detail(res: &RunResult) -> Option<String> {
    if is_provider_billing_error(&res.error_detail) {
        Some(res.error_detail.trim().to_string())
    } else if is_provider_billing_error(&res.stderr_tail) {
        Some(res.stderr_tail.trim().to_string())
    } else {
        None
    }
}

/// Provider authentication failure (HTTP 401 / expired login / forbidden key):
/// retries and L1 code review bounces cannot fix it; route straight to an
/// operator auth blocker instead of wasting `@opencode` review slots.
fn is_provider_auth_error(detail: &str) -> bool {
    let low = detail.to_ascii_lowercase();
    low.contains("401 unauthorized")
        || low.contains("status 401")
        || low.contains("http 401")
        || low.contains("forbidden_api_key")
        || low.contains("invalid_api_key")
        || low.contains("get_detail_param returned status 401")
}

/// Auth failure detail carried by a failed run, preferring `stderr_tail` when
/// `error_detail` is generic (`runner exited with status 1`).
fn provider_auth_detail(res: &RunResult) -> Option<String> {
    if is_provider_auth_error(&res.error_detail) {
        Some(res.error_detail.trim().to_string())
    } else if is_provider_auth_error(&res.stderr_tail) {
        Some(res.stderr_tail.trim().to_string())
    } else {
        None
    }
}

/// Output-derived task side effects (dispatch, feedback, contract items, waits)
/// are only parsed for a non-cancelled turn with no provider billing/auth failure.
/// Preamble-only text from a rejected 401/402 turn must not trigger mutations.
fn output_side_effects_allowed(res: &RunResult) -> bool {
    !res.cancelled
        && !res.output.trim().is_empty()
        && provider_billing_detail(res).is_none()
        && provider_auth_detail(res).is_none()
}

/// A terminal failure event in the runner stream (for example a pi-json
/// assistant `message_end` with `stopReason=error`, or a codex `turn.failed`)
/// is a real failure even when the CLI exits 0; otherwise the empty output is
/// misread as a repairable execution-gate failure.
fn effective_succeeded(exit_ok: bool, last_error: &str) -> bool {
    exit_ok && last_error.trim().is_empty()
}

fn is_transient_or_auth_error(detail: &str) -> bool {
    let low = detail.to_ascii_lowercase();
    is_rate_limit_error(detail)
        || is_provider_billing_error(detail)
        || low.contains("access token")
        || low.contains("sign in again")
        || low.contains("unauthorized")
        || low.contains("timed out")
        || low.contains("connection refused")
        || low.contains("502")
        || low.contains("503")
}

/// Detect API rate-limit / capacity errors that are safe to retry with backoff.
fn is_rate_limit_error(detail: &str) -> bool {
    let low = detail.to_ascii_lowercase();
    low.contains("429")
        || low.contains("code=4070")
        || low.contains("rate limit")
        || low.contains("rate_limit")
        || low.contains("ratelimit")
        || low.contains("too many requests")
        || low.contains("request limit")
        || low.contains("token limit")
        || low.contains("limit exceeded")
        || low.contains("limit reached")
        || low.contains("per-minute")
        || low.contains("reduce your request rate")
        || low.contains("try again later")
        || low.contains("quota")
        || low.contains("throttl")
        || low.contains("overloaded")
        || low.contains("capacity")
}

/// Extract a retry delay in seconds from messages like `retry after 42s`,
/// `retry-after: 42`, or `try again in 15 seconds`.
fn parse_retry_after_secs(detail: &str) -> Option<u64> {
    let low = detail.to_ascii_lowercase();
    for pat in ["retry-after:", "retry-after ", "retry after ", "try again in "] {
        if let Some(idx) = low.find(pat) {
            let rest = low[idx + pat.len()..].trim_start();
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u64>() {
                if n > 0 { return Some(n); }
            }
        }
    }
    None
}

/// Exponential backoff (30s -> 60s -> 120s -> 240s -> cap) with up to ~15%
/// deterministic jitter so concurrent slots do not wake up in lockstep.
fn rate_limit_backoff_secs(attempt: u32, detail: &str, max_wait_secs: u64, jitter_seed: u64) -> u64 {
    let cap = max_wait_secs.max(5);
    let base = if let Some(ra) = parse_retry_after_secs(detail) {
        ra.max(10).min(cap)
    } else {
        let shift = attempt.min(5);
        30u64.saturating_mul(1u64 << shift).min(cap)
    };
    let jitter_max = (base / 7).max(1);
    let jitter = (jitter_seed.wrapping_mul(2654435761) >> 16) % (jitter_max + 1);
    base.saturating_add(jitter).min(cap)
}

/// Process-wide cooldown deadline (unix epoch seconds) shared across all slots
/// so a 429 on one slot slows down sibling slots sharing the same API quota.
static RATE_LIMIT_UNTIL_EPOCH_S: AtomicU64 = AtomicU64::new(0);

fn now_epoch_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn bump_rate_limit_cooldown(wait_secs: u64) -> u64 {
    let target = now_epoch_secs().saturating_add(wait_secs);
    let mut cur = RATE_LIMIT_UNTIL_EPOCH_S.load(Ordering::Relaxed);
    while target > cur {
        match RATE_LIMIT_UNTIL_EPOCH_S.compare_exchange_weak(
            cur, target, Ordering::AcqRel, Ordering::Relaxed,
        ) {
            Ok(_) => return target,
            Err(v) => cur = v,
        }
    }
    cur
}

fn remaining_rate_limit_cooldown_secs() -> u64 {
    let until = RATE_LIMIT_UNTIL_EPOCH_S.load(Ordering::Relaxed);
    until.saturating_sub(now_epoch_secs())
}

/// Sleep until `until_epoch_s` in 1s ticks, honoring operator cancel and
/// posting periodic live progress updates. Returns `false` if cancelled.
fn wait_rate_limit_cooldown(
    c: *mut MbpClient, cfg: &Config, msg_id: i64, cancel: &CancelHandle,
    label: &str, until_epoch_s: u64, log: &mut Logger,
) -> bool {
    let mut last_post = Instant::now() - Duration::from_secs(60);
    loop {
        if cancel.is_requested() {
            return false;
        }
        let rem = until_epoch_s.saturating_sub(now_epoch_secs());
        if rem == 0 {
            return true;
        }
        if cfg.progress_secs > 0 && last_post.elapsed().as_secs() >= cfg.progress_secs.max(10) {
            let note = format!("#{} · rate limited · {} ({}s left)\n!! {}", msg_id, label, rem, label);
            post_progress(c, &cfg.name, &cfg.reply_to, &note, msg_id);
            last_post = Instant::now();
            log.log(&format!("task #{} waiting for rate-limit cooldown: {} ({}s left)", msg_id, label, rem));
        }
        thread::sleep(Duration::from_secs(1));
    }
}

// ---- runner adapters: format + session ownership ----------------------------

fn flavor(cfg: &Config) -> Flavor {
    if !cfg.runner_format.trim().is_empty() {
        if let Some(f) = Flavor::parse_name(&cfg.runner_format) {
            return f;
        }
    }
    // `runner` may be a bare name or a path (`/usr/local/bin/agy`), so classify by
    // its last component.
    let base = cfg.runner.rsplit('/').next().unwrap_or(&cfg.runner);
    match base {
        "pi" => Flavor::PiJson,
        "claude" | "claude-code" => Flavor::ClaudeJson,
        "codex" | "codex-cli" | "traex" | "traecli" => Flavor::CodexJson,
        // agy 1.5+ (Gemini desktop CLI / Antigravity CLI) speaks `--output-format json`.
        "agy" | "gemini" => Flavor::AgyJson,
        _ => Flavor::Lines,
    }
}

fn runner_bin(cfg: &Config) -> String {
    // `runner` may be a bare binary name or a path.
    cfg.runner.clone()
}

/// Resolve a message (id, reply_to) to its thread root id, persisting the
/// mapping under `<session_dir>/<name>.threads` so multi-hop replies across
/// daemon restarts still land on the same bound session and worktree.
fn resolve_thread_root(cfg: &Config, msg_id: i64, reply_to: i64) -> i64 {
    let map_path = format!("{}/{}.threads", cfg.session_dir, cfg.name);
    let mut map = std::collections::HashMap::<i64, i64>::new();
    if let Ok(raw) = fs::read_to_string(&map_path) {
        for line in raw.lines() {
            let mut it = line.split_whitespace().filter_map(|s| s.parse::<i64>().ok());
            if let (Some(k), Some(v)) = (it.next(), it.next()) {
                map.insert(k, v);
            }
        }
    }
    let root = if reply_to <= 0 {
        msg_id
    } else {
        let mut cur = reply_to;
        for _ in 0..32 {
            match map.get(&cur).copied() {
                Some(parent) if parent != cur => cur = parent,
                _ => break,
            }
        }
        cur
    };
    if map.get(&msg_id).copied() != Some(root) {
        let _ = fs::create_dir_all(&cfg.session_dir);
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&map_path) {
            let _ = writeln!(f, "{} {}", msg_id, root);
        }
    }
    root
}

fn thread_session_key(thread_root: i64) -> String {
    format!("t{}", thread_root)
}

fn session_id_path(cfg: &Config, key: &str) -> String {
    format!("{}/{}.{}.session", cfg.session_dir, cfg.name, key)
}

fn supports_resume(f: Flavor) -> bool {
    matches!(f, Flavor::ClaudeJson | Flavor::CodexJson | Flavor::AgyJson)
}
/// Three-state successor declaration from assistant text. An explicit `none`
/// is distinct from a missing field so a completed report never falls back to
/// scanning historical trace output (#23683 / #23679).
#[derive(Debug, Clone, PartialEq, Eq)]
enum SuccessorDeclaration {
    Undeclared,
    ExplicitNone,
    Incomplete(String),
}

/// Return the trace tag of a `+<secs>s <tag> ...` line, if the line has that
/// producer shape. The body is deliberately not parsed here so callers can
/// filter on the tag before reading any text (#23683 / #23679 / #36484).
fn successor_trace_tag(line: &str) -> Option<&str> {
    let (prefix, rest) = line.split_once(' ')?;
    if !prefix.starts_with('+') || !prefix.ends_with('s') {
        return None;
    }
    let secs = &prefix[1..prefix.len() - 1];
    if secs.is_empty() || !secs.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    rest.split_whitespace().next()
}

fn strip_successor_numbered_marker(s: &str) -> Option<&str> {
    let mut digits = 0usize;
    for (idx, c) in s.char_indices() {
        if c.is_ascii_digit() {
            digits += 1;
            continue;
        }
        if digits > 0 && (c == '.' || c == ')') {
            let rest = &s[idx + c.len_utf8()..];
            if rest.chars().next().map(|ch| ch.is_whitespace()).unwrap_or(true) {
                return Some(rest);
            }
        }
        return None;
    }
    None
}

/// Match an explicit `successor_id:` field only at line start or after a list
/// marker / decoration. Mid-line prose mentions and quoted tool output are
/// not declarations (#36484).
fn explicit_successor_field_value(line: &str) -> Option<&str> {
    let mut rest = line.trim();
    if let Some(body) = rest.strip_prefix('{') {
        rest = body.trim_start();
    }
    loop {
        let before = rest;
        if let Some(body) = rest
            .strip_prefix("- ")
            .or_else(|| rest.strip_prefix("* "))
            .or_else(|| rest.strip_prefix("+ "))
            .or_else(|| rest.strip_prefix("• "))
        {
            rest = body.trim_start();
        } else if let Some(body) = strip_successor_numbered_marker(rest) {
            rest = body.trim_start();
        }
        rest = rest.trim_start_matches(|c: char| {
            matches!(
                c,
                '`' | '"' | '\'' | '“' | '”' | '‘' | '’' | '*' | '[' | ']' | ' ' | '\t'
            )
        });
        if rest == before {
            break;
        }
    }
    let lower = rest.to_ascii_lowercase();
    if !lower.starts_with("successor_id") {
        return None;
    }
    let after = rest["successor_id".len()..].trim_start();
    after.strip_prefix(':')
}

/// Parse the last explicit `successor_id:` declaration in assistant text.
fn parse_successor_declaration(text: &str) -> SuccessorDeclaration {
    let mut found = SuccessorDeclaration::Undeclared;
    let mut in_fence = false;
    for raw in text.lines() {
        let trimmed = raw.trim();
        let body = if let Some(tag) = successor_trace_tag(trimmed) {
            if tag != ">>" {
                continue;
            }
            trimmed
                .split_once(">>")
                .map(|(_, body)| body.trim())
                .unwrap_or("")
        } else {
            trimmed
        };
        if body.starts_with("```") || body.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || body.starts_with('>') {
            continue;
        }
        let line = body
            .replace(['`', '"', '“', '”'], "")
            .replace("**", "")
            .replace('：', ":");
        let Some(value) = explicit_successor_field_value(&line) else { continue };
        let val = value
            .trim()
            .trim_end_matches(|c: char| matches!(c,
                ',' | ';' | '.' | ')' | '}' | '!' | '?' | '。' | '，' | '；' | '：' | '）' | '、' | '！' | '？' |
                '*' | ']' | '】' | '」' | '』' | '"' | '\'' | '“' | '”' | '‘' | '’'))
            .trim_start_matches(|c: char| matches!(c,
                '(' | '（' | '[' | '【' | '「' | '『' | '—' | '–' | '*' | '…' | '-' | '"' | '\'' | '“' | '”' | '‘' | '’'))
            .trim();
        if val.is_empty() {
            // The key is present but carries no value after decoration strip
            // (`successor_id: —`, `successor_id: ()`): treat it as terminal
            // none rather than falling back to historical trace lines.
            found = SuccessorDeclaration::ExplicitNone;
            continue;
        }
        let vlow = val.to_ascii_lowercase();
        let head = vlow
            .split(|c: char| {
                c.is_whitespace()
                    || matches!(c,
                        '(' | '（' | ')' | '）' | '[' | '【' | ']' | '】' | '{' | '}' |
                        '—' | '–' | ':' | '：' | ',' | '，' | ';' | '；' | '.' | '。' |
                        '"' | '\'' | '“' | '”' | '‘' | '’' | '*' | '!' | '！' | '?' | '？' | '、' | '|')
            })
            .next()
            .unwrap_or("");
        let cjk_none = ["无", "暂无", "无需", "没有"].iter().any(|prefix| val.starts_with(prefix));
        if matches!(head, "none" | "null" | "n/a" | "na" | "-" | "nil" | "no" | "nothing") || cjk_none {
            found = SuccessorDeclaration::ExplicitNone;
        } else {
            // Keep a long successor list up to 512 chars without cutting a
            // token; 80 chars truncated long lists (#23693).
            let mut kept: String = val.chars().take(512).collect();
            if val.chars().count() > 512 {
                while let Some(last) = kept.chars().last() {
                    if last.is_whitespace() || matches!(last, ',' | ';' | '，' | '；' | '、') { break; }
                    kept.pop();
                }
                while kept.chars().last().map(|c| c.is_whitespace() || matches!(c, ',' | ';' | '，' | '；' | '、')).unwrap_or(false) {
                    kept.pop();
                }
                if kept.is_empty() {
                    // Never turn a genuine long successor into terminal none
                    // through truncation; keep the bounded prefix (fail closed).
                    kept = val.chars().take(512).collect();
                }
            }
            if kept.is_empty() {
                found = SuccessorDeclaration::ExplicitNone;
            } else {
                found = SuccessorDeclaration::Incomplete(kept);
            }
        }
    }
    found
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewVerdict { Pass, Fail, Unknown }

impl ReviewVerdict {
    fn as_str(self) -> &'static str {
        match self { ReviewVerdict::Pass => "pass", ReviewVerdict::Fail => "fail", ReviewVerdict::Unknown => "unknown" }
    }
}

fn verdict_from_token(tok: &str) -> Option<ReviewVerdict> {
    let t = tok.trim().trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ',' | ';' | '.' | ')' | '(' | ':' | '*' | ' ')).to_ascii_lowercase();
    if t.starts_with("pass") || t.starts_with("approve") || t == "lgtm" || t == "ok" { return Some(ReviewVerdict::Pass); }
    if t.starts_with("fail") || t.starts_with("reject") || t.starts_with("request changes") || t.starts_with("request_changes") || t == "changes_requested" { return Some(ReviewVerdict::Fail); }
    None
}

fn verdict_from_inline_field(line: &str) -> Option<ReviewVerdict> {
    // JSON-ish: "verdict": "pass" / "verdict":"fail"
    let lower = line.to_ascii_lowercase();
    if let Some(pos) = lower.find("\"verdict\"") {
        let rest = &line[pos + "\"verdict\"".len()..];
        let rest = rest.trim_start().strip_prefix(':')?.trim_start();
        if let Some(rest) = rest.strip_prefix('"') {
            let end = rest.find('"').unwrap_or(rest.len());
            return verdict_from_token(&rest[..end]);
        }
        return verdict_from_token(rest);
    }
    None
}

/// Parse a reviewer's structured verdict from its final output (and trace tail
/// as fallback). Accepted forms, last one wins:
///   - a fenced ```relay-verdict block containing `verdict: pass|fail` or JSON
///     `{"verdict":"pass|fail", ...}`;
///   - an explicit line `VERDICT: PASS` / `VERDICT: FAIL` (markdown markers ok);
///   - a JSON field `"verdict":"pass|fail"` anywhere.
/// No explicit verdict returns Unknown (callers escalate rather than guess).
fn parse_review_verdict(output: &str, trace_tail: &str) -> (ReviewVerdict, &'static str) {
    let mut verdict = ReviewVerdict::Unknown;
    let mut source = "missing";
    let mut in_block = false;
    for raw in output.lines().chain(trace_tail.lines()) {
        let line = raw.trim();
        if line.starts_with("```") {
            let tag = line.trim_start_matches('`').trim();
            if !in_block && tag.starts_with("relay-verdict") {
                in_block = true;
                continue;
            }
            if in_block {
                in_block = false;
                continue;
            }
        }
        if let Some(v) = verdict_from_inline_field(line) {
            verdict = v;
            source = if in_block { "block" } else { "json" };
            continue;
        }
        let mut clean = line.trim();
        if clean.starts_with('+') {
            if let Some(sp) = clean.find(' ') { clean = &clean[sp + 1..]; }
        }
        if let Some(rest) = clean.strip_prefix(">>") { clean = rest.trim_start(); }
        let mut clean = clean.trim_start_matches(|c: char| matches!(c, '-' | '*' | '>' | '`' | '#' | ' '));
        let lower = clean.to_ascii_lowercase();
        for prefix in ["verdict:", "review verdict:", "review_verdict:", "relay-verdict:"] {
            if lower.starts_with(prefix) {
                clean = clean[prefix.len()..].trim();
                if let Some(v) = verdict_from_token(clean) {
                    verdict = v;
                    source = if in_block { "block" } else { "line" };
                }
                break;
            }
        }
    }
    (verdict, source)
}

fn attach_review_verdict_json(mut report: String, verdict: ReviewVerdict, source: &str) -> String {
    let field = format!(
        ",\"verdict\":{{\"result\":{},\"source\":{}}}",
        json_string(verdict.as_str()),
        json_string(source),
    );
    if let Some(pos) = report.rfind('}') {
        report.insert_str(pos, &field);
    }
    report
}

/// Detect an incomplete handoff such as `successor_id: velox-new-clang1606-migration`
/// in assistant text. An explicit `none` and an undeclared field both return
/// `None`; callers that must distinguish them use `parse_successor_declaration`.
fn extract_successor_id(text: &str) -> Option<String> {
    match parse_successor_declaration(text) {
        SuccessorDeclaration::Incomplete(successor) => Some(successor),
        _ => None,
    }
}

/// Resolve the incomplete successor for a finished turn. The assistant
/// output is authoritative: an explicit `successor_id: none` is terminal and
/// never falls back to the trace. Only when the output omits the field do
/// assistant-authored trace lines (`>>`) participate; tool stdout and other
/// non-assistant trace lines are ignored so echoed historical messages cannot
/// trigger incomplete routing or escalation (#23683 / #23679).
fn resolve_incomplete_successor(output: &str, trace_tail: &str) -> Option<String> {
    match parse_successor_declaration(output) {
        SuccessorDeclaration::Incomplete(successor) => Some(successor),
        SuccessorDeclaration::ExplicitNone => None,
        SuccessorDeclaration::Undeclared => {
            extract_successor_id(&runner::assistant_trace_text(trace_tail))
        }
    }
}

fn should_retry_rate_limit(res: &RunResult) -> bool {
    if res.succeeded || res.cancelled || res.spawn_error.is_some() {
        return false;
    }
    if provider_billing_detail(res).is_some() {
        return false;
    }
    is_rate_limit_error(&res.error_detail) || is_rate_limit_error(&res.stderr_tail)
}

fn read_session_id(cfg: &Config, key: &str) -> Option<String> {
    let f = flavor(cfg);
    let raw = fs::read_to_string(session_id_path(cfg, key)).ok()?;
    let raw = raw.trim();
    if raw.is_empty() { return None; }
    match raw.split_once(' ') {
        Some((tag, sid)) if tag == f.name() => Some(sid.trim().to_string()),
        Some(_) => None,
        None if f == Flavor::ClaudeJson => Some(raw.to_string()),
        None => None,
    }
}

fn write_session_id(cfg: &Config, key: &str, id: &str) {
    let _ = fs::create_dir_all(&cfg.session_dir);
    let _ = fs::write(session_id_path(cfg, key), format!("{} {}\n", flavor(cfg).name(), one_line(id, 200)));
}

fn clear_session_id(cfg: &Config, key: &str) {
    let _ = fs::remove_file(session_id_path(cfg, key));
}

/// Run Pi's native `/compact` command on a thread's bound session so long-horizon
/// tasks preserve context without wiping the session.
fn compact_pi_session(cfg: &Config, key: &str, workdir: &str, log: &mut Logger) -> bool {
    if flavor(cfg) != Flavor::PiJson { return false; }
    let sid = format!("relay-{}-{}", cfg.name, key);
    let mut cmd = Command::new(runner_bin(cfg));
    cmd.arg("--mode").arg("json").arg("-p");
    if !cfg.model.is_empty() { cmd.arg("--model").arg(&cfg.model); }
    cmd.arg("--session-id").arg(&sid)
        .arg("--session-dir").arg(&cfg.session_dir)
        .arg("--approve")
        .arg("--").arg("/compact")
        .current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.status() {
        Ok(s) if s.success() => {
            log.log(&format!("compacted pi session {}", sid));
            true
        }
        Ok(s) => {
            log.log(&format!("pi /compact failed for {} (status {:?})", sid, s.code()));
            false
        }
        Err(e) => {
            log.log(&format!("pi /compact spawn failed for {}: {}", sid, e));
            false
        }
    }
}

/// Build the runner command for one turn. Every adapter keeps the same
/// contract: prompt on argv, events on stdout, diagnostics on stderr.
/// A task prompt may be far larger than one argv entry allows (the kernel caps
/// a single argument near 128 KiB). A runner that can read its prompt from
/// stdin gets it there when the text is long, so a long task is never an E2BIG
/// spawn failure.
const STDIN_PROMPT_BYTES: usize = 32 * 1024;

fn build_command(cfg: &Config, session_key: &str, resume_sid: Option<&str>, prompt: &str) -> (Command, Option<String>) {
    let f = flavor(cfg);
    if !cfg.runner_args.trim().is_empty() {
        // Generic adapter: `{prompt}` is substituted (or the prompt appended).
        let mut cmd = Command::new(runner_bin(cfg));
        let mut saw_prompt = false;
        for raw in cfg.runner_args.split_whitespace() {
            let arg = raw
                .replace("{prompt}", prompt)
                .replace("{model}", &cfg.model)
                .replace("{session}", resume_sid.unwrap_or(""));
            if raw.contains("{prompt}") { saw_prompt = true; }
            cmd.arg(arg);
        }
        if !saw_prompt { cmd.arg(prompt); }
        return (cmd, None);
    }
    match f {
        Flavor::PiJson => {
            let mut cmd = Command::new(runner_bin(cfg));
            cmd.arg("--mode").arg("json").arg("-p");
            if !cfg.model.is_empty() { cmd.arg("--model").arg(&cfg.model); }
            if !cfg.thinking.is_empty() { cmd.arg("--thinking").arg(&cfg.thinking); }
            let sid = format!("relay-{}-{}", cfg.name, session_key);
            cmd.arg("--session-id").arg(sid);
            cmd.arg("--session-dir").arg(&cfg.session_dir);
            cmd.arg("--approve");
            if preamble_due(cfg, session_key) {
                let pre = full_preamble(cfg);
                if !pre.is_empty() { cmd.arg("--append-system-prompt").arg(&pre); }
            }
            cmd.arg("--").arg(decorate_task_prompt(prompt));
            (cmd, None)
        }
        Flavor::ClaudeJson => {
            let mut cmd = Command::new(runner_bin(cfg));
            cmd.arg("-p").arg(decorate_task_prompt(prompt));
            cmd.arg("--output-format").arg("stream-json");
            cmd.arg("--verbose").arg("--include-partial-messages");
            if !cfg.model.is_empty() { cmd.arg("--model").arg(&cfg.model); }
            if !cfg.claude_permission_mode.trim().is_empty() {
                cmd.arg("--permission-mode").arg(&cfg.claude_permission_mode);
            }
            if !cfg.claude_tools.trim().is_empty() {
                cmd.arg("--allowedTools").arg(&cfg.claude_tools);
            }
            if let Some(sid) = resume_sid { cmd.arg("--resume").arg(sid); }
            (cmd, None)
        }
        Flavor::CodexJson => {
            let bin = runner_bin(cfg);
            let is_codex_cli = Path::new(&bin)
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s == "codex" || s.starts_with("codex-"))
                .unwrap_or(false);
            let mut cmd = Command::new(bin);
            cmd.arg("exec");
            if resume_sid.is_some() {
                // Put all options (including `-m <model>`) before SESSION_ID and PROMPT
                // so model binding is strictly identical on fresh exec and resume.
                cmd.arg("resume");
            }
            cmd.arg("--json");
            cmd.arg("--skip-git-repo-check");
            // Headless: codex-cli uses --dangerously-bypass-approvals-and-sandbox; traex uses -y.
            if is_codex_cli {
                cmd.arg("--dangerously-bypass-approvals-and-sandbox");
            } else {
                cmd.arg("-y");
            }
            if !cfg.thinking.is_empty() {
                cmd.arg("-c").arg(format!("model_reasoning_effort={}", cfg.thinking));
            }
            if !cfg.model.is_empty() { cmd.arg("-m").arg(&cfg.model); }
            if let Some(sid) = resume_sid {
                cmd.arg(sid);
            } else {
                if !cfg.workdir.is_empty() { cmd.arg("-C").arg(&cfg.workdir); }
                for dir in cfg.add_dirs.split(|c: char| c == ',' || c.is_whitespace()) {
                    if !dir.trim().is_empty() { cmd.arg("--add-dir").arg(dir.trim()); }
                }
            }
            let decorated = decorate_task_prompt(prompt);
            let text = if preamble_due(cfg, session_key) {
                let pre = full_preamble(cfg);
                if pre.trim().is_empty() { decorated } else { format!("{}\n\n{}", pre, decorated) }
            } else { decorated };
            if text.len() > STDIN_PROMPT_BYTES {
                // `traex exec ... -` reads the prompt from stdin.
                cmd.arg("-");
                return (cmd, Some(text));
            }
            cmd.arg(text);
            (cmd, None)
        }
        Flavor::AgyJson => {
            // Print mode is one process per turn; `--conversation` replays the
            // relay-owned session id, and `--output-format json` returns the
            // envelope our parser reads (conversation_id / status / usage).
            // Headless: nobody can answer a tool-approval prompt.
            let mut cmd = Command::new(runner_bin(cfg));
            cmd.arg("--dangerously-skip-permissions");
            if !cfg.model.is_empty() { cmd.arg("--model").arg(&cfg.model); }
            if let Some(sid) = resume_sid { cmd.arg("--conversation").arg(sid); }
            cmd.arg("-p").arg(build_agy_prompt(cfg, prompt));
            cmd.arg("--output-format").arg("json");
            (cmd, None)
        }
        Flavor::Lines => {
            let mut cmd = Command::new(runner_bin(cfg));
            if cfg.runner == "agy" {
                cmd.arg("--dangerously-skip-permissions");
                if !cfg.model.is_empty() { cmd.arg("--model").arg(&cfg.model); }
                cmd.arg("-c").arg("-p").arg(build_agy_prompt(cfg, prompt));
            } else {
                if !cfg.model.is_empty() { cmd.arg("--model").arg(&cfg.model); }
                cmd.arg("-p").arg(prompt);
            }
            (cmd, None)
        }
    }
}

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn setpgid(pid: i32, pgid: i32) -> i32;
}

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const SIGUSR1: i32 = 10;

static DRAIN_SIGNAL: AtomicBool = AtomicBool::new(false);
static TERM_SIGNAL: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_sigusr1(_sig: c_int) {
    DRAIN_SIGNAL.store(true, Ordering::SeqCst);
}

extern "C" fn handle_sigterm(_sig: c_int) {
    TERM_SIGNAL.store(true, Ordering::SeqCst);
}

extern "C" {
    fn signal(sig: c_int, handler: extern "C" fn(c_int)) -> usize;
}
const SIGKILL: i32 = 9;
const STOP_GRACE_MS: u64 = 600;
const POLL_TICK_MS: u64 = 50;

/// Shared cancellation handle between the supervisor thread and the worker's
/// `run_cli` loop. Storing the child's process-group id lets the supervisor
/// deliver `SIGTERM` to the entire process group the instant a `control` stop
/// arrives, without waiting for the worker's poll tick.
struct CancelHandle {
    requested: AtomicBool,
    fenced: AtomicBool,
    pgid: AtomicI32,
    /// Descendants recorded while the runner was alive. A harness that `setsid`s
    /// its tool shells leaves them out of `-pgid`, and once the runner exits they
    /// are reparented away from the tree, so they are sampled during the turn.
    tree: Mutex<Vec<i32>>,
}

impl CancelHandle {
    fn new() -> Self {
        CancelHandle {
            requested: AtomicBool::new(false),
            fenced: AtomicBool::new(false),
            pgid: AtomicI32::new(0),
            tree: Mutex::new(Vec::new()),
        }
    }

    fn set_pgid(&self, pgid: i32) {
        if let Ok(mut t) = self.tree.lock() { t.clear(); }
        self.pgid.store(pgid, Ordering::SeqCst);
        if self.is_requested() && pgid > 0 {
            unsafe { kill(-pgid, SIGTERM) };
        }
    }

    fn clear_pgid(&self) {
        self.pgid.store(0, Ordering::SeqCst);
        if let Ok(mut t) = self.tree.lock() { t.clear(); }
    }

    /// Sample live descendants of the runner so cleanup can still reach them
    /// after the runner exits. Cheap: one /proc scan, called a few Hz at most.
    fn note_descendants(&self) {
        let root = self.pgid.load(Ordering::SeqCst);
        if root <= 0 { return; }
        let live = descendant_pids(root);
        if live.is_empty() { return; }
        if let Ok(mut tree) = self.tree.lock() {
            for pid in live {
                if !tree.contains(&pid) { tree.push(pid); }
            }
            if tree.len() > 256 { let drop = tree.len() - 256; tree.drain(..drop); }
        }
    }

    fn request_stop(&self) {
        self.requested.store(true, Ordering::SeqCst);
        let pgid = self.pgid.load(Ordering::SeqCst);
        if pgid > 0 {
            unsafe { kill(-pgid, SIGTERM) };
        }
    }

    /// Self-fence triggered by LeaseKeeper on lost lease (distinct from operator stop
    /// so reports are marked `error` and SOTA escalation fires automatically).
    fn request_fence(&self) {
        self.fenced.store(true, Ordering::SeqCst);
        let pgid = self.pgid.load(Ordering::SeqCst);
        if pgid > 0 {
            unsafe { kill(-pgid, SIGTERM) };
        }
    }

    fn is_fenced(&self) -> bool {
        self.fenced.load(Ordering::SeqCst)
    }

    fn is_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst) || self.fenced.load(Ordering::SeqCst)
    }

    fn kill_group(&self, sig: i32) {
        let pgid = self.pgid.load(Ordering::SeqCst);
        if pgid <= 0 { return; }
        // Signal the recorded/derived descendants explicitly before the group:
        // a harness that starts each tool shell with `setsid()` moves it to a new
        // session, so `kill(-pgid)` alone misses runaway tool subprocesses.
        let mut targets: Vec<i32> = self.tree.lock().map(|t| t.clone()).unwrap_or_default();
        for pid in descendant_pids(pgid) {
            if !targets.contains(&pid) { targets.push(pid); }
        }
        for pid in &targets {
            // SAFETY: kill(2) with a pid we read from /proc and a signal number
            // from the constants above; ESRCH for a already-dead pid is harmless.
            unsafe { kill(*pid, sig) };
        }
        // SAFETY: kill(2) on the negated runner pgid we set in pre_exec.
        unsafe { kill(-pgid, sig) };
    }
}

fn run_cli(cfg: &Config, c: *mut MbpClient, msg_id: i64, prompt: &str, session_key: &str,
           wt: Option<&TaskWorktree>, cancel: Arc<CancelHandle>, log: &mut Logger) -> RunResult {
    let f = flavor(cfg);
    let slot_workdir = wt.map(|w| w.path.as_str()).unwrap_or(&cfg.workdir);
    if let Err(failure) = preflight::check_launch(
        &cfg.runner,
        slot_workdir,
        &cfg.session_dir,
        preflight::Limits::default(),
    ) {
        let detail = failure.to_string();
        log.log(&format!("preflight failed ({}): {}", cfg.runner, detail));
        if cfg.progress_secs > 0 {
            post_progress(
                c,
                &cfg.name,
                &cfg.reply_to,
                &format!("#{} · write preflight failed: {}", msg_id, detail),
                msg_id,
            );
        }
        return RunResult {
            output: String::new(),
            succeeded: false,
            timed_out: false,
            cancelled: false,
            spawn_error: Some(format!("preflight failed: {}", detail)),
            error_detail: String::new(),
            stderr_tail: String::new(),
            trace_tail: String::new(),
        };
    }
    let thread_usage_before = read_thread_usage(cfg, session_key);
    if evaluate_budget(thread_usage_before.input_tokens, 0, cfg.thread_token_cap, cfg.task_token_cap)
        == BudgetState::Exhausted
    {
        let detail = format!(
            "thread token budget exhausted ({} >= {} cap); refusing new turn",
            human_tokens(thread_usage_before.input_tokens),
            human_tokens(cfg.thread_token_cap)
        );
        log.log(&format!("session {}: {}", session_key, detail));
        return RunResult {
            output: String::new(),
            succeeded: false,
            timed_out: false,
            cancelled: false,
            spawn_error: Some(detail.clone()),
            error_detail: detail,
            stderr_tail: String::new(),
            trace_tail: String::new(),
        };
    }
    let (budget_turns, budget_tokens) = read_budget(cfg, session_key);
    let mut compacted = false;
    let mut rotated = false;
    // Traex/codex `turn.completed.usage.input_tokens` is cumulative across the
    // runner's internal turns, not the current context size (observed values:
    // millions of tokens on a 1-turn booking). Comparing it with a context
    // ceiling rotated the thread-bound session after every task, so a long
    // feature could never stay in one session. Those runners auto-compact
    // natively; keep rotation for runners that report per-turn input size.
    let codex_cumulative_usage = f == Flavor::CodexJson;
    let rotation_turns = if codex_cumulative_usage { 0 } else { budget_turns };
    let rotation_tokens = if codex_cumulative_usage { 0 } else { budget_tokens };
    if rotation_due(rotation_turns, rotation_tokens, cfg.max_session_turns, cfg.max_session_tokens) {
        if f == Flavor::PiJson {
            // Pi supports /compact natively: compress context in-place instead
            // of discarding the thread's bound session.
            compacted = compact_pi_session(cfg, session_key, &cfg.workdir, log);
        } else if supports_resume(f) {
            log.log(&format!("session {}: rotating after {} turns (last input {} tokens, limit {})",
                             session_key, budget_turns, budget_tokens, cfg.max_session_tokens));
            rotate_session(cfg, session_key);
            rotated = true;
        }
    }
    let resume_sid = if supports_resume(f) { read_session_id(cfg, session_key) } else { None };
    // Capture the revision *before* the turn runs: the rule files may change
    // while it executes, and the marker must record what was actually injected.
    let injected_revision = if preamble_due(cfg, session_key) {
        let previous = seeded_revision(cfg, session_key);
        let revision = preamble_hash(cfg);
        // Observable re-seed: every already-seeded session logs the revision it
        // is about to receive, so a fleet-wide rule update can be verified from
        // the loop logs instead of guessing which sessions saw which rules.
        log.log(&format!("session {}: inject preamble revision {} (marker {})",
                         session_key, short_revision(&revision),
                         previous.as_deref().map(short_revision).unwrap_or_else(|| "absent".to_string())));
        Some(revision)
    } else { None };
    let (mut cmd, stdin_prompt) = build_command(cfg, session_key, resume_sid.as_deref(), prompt);
    cmd.current_dir(&cfg.workdir)
        .env("RELAY_NAME", &cfg.name)
        .env("RELAY_SERVER", &cfg.server)
        .env("RELAY_CA", &cfg.ca)
        .env("RELAY_CERT", &cfg.cert)
        .env("RELAY_KEY", &cfg.key)
        .env("RELAY_GROUP", &cfg.groups)
        .env("RELAY_WORKDIR", &cfg.workdir)
        .env("RELAY_HARNESS", &cfg.harness_name)
        .env("RELAY_SESSION_KEY", session_key)
        .stdin(if stdin_prompt.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(wt) = wt {
        cmd.env("RELAY_TASK_WORKTREE", &wt.path);
    }
    // Put the runner in its own process group so stop/cap signals reach both
    // the runner and any subprocesses holding stdout/stderr open.
    unsafe {
        cmd.pre_exec(|| {
            setpgid(0, 0);
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            log.log(&format!("cli spawn failed ({}): {}", cfg.runner, e));
            return RunResult {
                output: String::new(),
                succeeded: false,
                timed_out: false,
                cancelled: false,
                spawn_error: Some(e.to_string()),
                error_detail: String::new(),
                stderr_tail: String::new(),
                trace_tail: String::new(),
            };
        }
    };
    let child_pgid = child.id() as i32;
    cancel.set_pgid(child_pgid);
    if let Some(text) = stdin_prompt {
        // Feed the prompt off-thread: a 256 KiB write can outrun the pipe buffer.
        if let Some(mut sink) = child.stdin.take() {
            std::thread::spawn(move || {
                use std::io::Write;
                let _ = sink.write_all(text.as_bytes());
                let _ = sink.flush();
            });
        }
    }
    let state = Arc::new(Mutex::new(StreamState::new()));
    let state_w = Arc::clone(&state);
    let live_err = Arc::new(Mutex::new(String::new()));
    let live_err_w = Arc::clone(&live_err);

    let out_pipe = child.stdout.take().unwrap();
    let err_pipe = child.stderr.take().unwrap();
    let out_thread = thread::spawn(move || {
        let mut r = BufReader::new(out_pipe);
        let mut line = String::new();
        while r.read_line(&mut line).unwrap_or(0) > 0 {
            if let Ok(mut st) = state_w.lock() {
                f.parse_line(&line, &mut st);
            }
            line.clear();
        }
    });
    let err_thread = thread::spawn(move || {
        let mut b = Vec::new(); let mut r = BufReader::new(err_pipe); let mut line = String::new();
        while r.read_line(&mut line).unwrap_or(0) > 0 {
            if !is_noise_stderr(&line) {
                if b.len() < 16 * 1024 { b.extend_from_slice(line.as_bytes()); }
                if let Ok(mut guard) = live_err_w.lock() { *guard = line.trim().to_string(); }
            }
            line.clear();
        }
        b
    });
    let start = Instant::now();
    // `turn_timeout` is the silence budget: a turn that keeps emitting tool
    // events or text is never killed for being long. `turn_cap` is the hard
    // wall-clock ceiling that bounds a genuinely stuck runner.
    let silence_limit = Duration::from_secs(cfg.turn_timeout_secs.max(30));
    let silence_kill = Duration::from_secs(cfg.turn_silence_kill_secs);
    let hard_cap = Duration::from_secs(cfg.turn_cap_secs.max(1));
    if let Ok(mut st) = state.lock() {
        runner::push_trace(&mut st, &format!("runner {} ({}) started · silence {}s (kill {}s) · cap {}s",
            cfg.runner, f.name(), silence_limit.as_secs(), silence_kill.as_secs(), hard_cap.as_secs()));
        if let Some(wt) = wt {
            let short = &wt.base_oid[..wt.base_oid.len().min(12)];
            runner::push_trace(&mut st, &format!("worktree {} ({}base {})",
                wt.path, if wt.reused { "reused, " } else { "" }, short));
        }
        if compacted {
            runner::push_trace(&mut st, &format!("compacted session {} via /compact", session_key));
        }
        if rotated {
            runner::push_trace(&mut st, &format!("session rotated after {} turns (last input {} tokens)",
                                                 budget_turns, human_tokens(budget_tokens)));
        }
        if let Some(sid) = resume_sid.as_deref() {
            runner::push_trace(&mut st, &format!("resuming session {} ({})", session_key, one_line(sid, 40)));
        } else if supports_resume(f) {
            runner::push_trace(&mut st, &format!("new session {}", session_key));
        }
    }
    let progress_iv = Duration::from_secs(cfg.progress_secs.max(5));
    let mut last_progress = Instant::now();
    let mut last_sent_tail: Option<String> = None;
    let mut last_sent_err = String::new();
    let mut last_sent_at = Instant::now();
    let mut last_minute_pulse = Instant::now();
    let mut stall_noted: Option<Instant> = None;
    let mut first_posted = false;
    let mut timed_out = false;
    let mut cancelled = false;
    let mut interrupt_sent: Option<Instant> = None;
    let mut stop_for_timeout = false;
    let mut last_tree_sample = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if cancel.is_requested() && interrupt_sent.is_none() {
                    interrupt_sent = Some(Instant::now());
                    if let Ok(mut st) = state.lock() {
                        runner::push_trace(&mut st, "stop requested — sending SIGTERM to process group");
                        st.status = format!("{} · stopping", st.turn_label());
                    }
                    cancel.kill_group(SIGTERM);
                }
                if let Some(sent_at) = interrupt_sent {
                    if sent_at.elapsed() >= Duration::from_millis(STOP_GRACE_MS) {
                        if stop_for_timeout { timed_out = true; } else { cancelled = true; }
                        if let Ok(mut st) = state.lock() {
                            runner::push_trace(&mut st, "runner ignored SIGTERM — killing process group");
                        }
                        cancel.kill_group(SIGKILL);
                        let _ = child.kill(); let _ = child.wait(); break None;
                    }
                } else {
                    let last_event = state.lock().map(|g| g.silence).unwrap_or(start);
                    match turn_state(start, last_event, silence_limit, silence_kill, hard_cap) {
                        TurnState::CapExceeded => {
                            stop_for_timeout = true;
                            timed_out = true;
                            interrupt_sent = Some(Instant::now());
                            if let Ok(mut st) = state.lock() {
                                runner::push_trace(&mut st, &format!("hard cap {}s reached — sending SIGTERM to process group", hard_cap.as_secs()));
                                st.status = format!("{} · stopping (cap)", st.turn_label());
                            }
                            cancel.kill_group(SIGTERM);
                        }
                        TurnState::SilenceExceeded => {
                            stop_for_timeout = true;
                            timed_out = true;
                            interrupt_sent = Some(Instant::now());
                            let silent_for = last_event.elapsed();
                            let diag = proc_diag(child.id());
                            if let Ok(mut st) = state.lock() {
                                runner::push_trace(&mut st, &format!("silence kill {}s reached (no output for {}s{}) — sending SIGTERM to process group",
                                    silence_kill.as_secs(), silent_for.as_secs(), diag));
                                st.status = format!("{} · stopping (stalled)", st.turn_label());
                            }
                            cancel.kill_group(SIGTERM);
                        }
                        TurnState::Stalled => {
                            let due = stall_noted.map(|t| t.elapsed() > Duration::from_secs(60)).unwrap_or(true);
                            if due {
                                stall_noted = Some(Instant::now());
                                let silent_for = last_event.elapsed();
                                let diag = proc_diag(child.id());
                                if let Ok(mut st) = state.lock() {
                                    runner::push_trace(&mut st, &format!("no output for {}s — still running (silence kill {}s, cap {}s{})",
                                        silent_for.as_secs(), silence_kill.as_secs(), hard_cap.as_secs(), diag));
                                    st.status = format!("{} · waiting on runner", st.turn_label());
                                }
                            }
                        }
                        TurnState::Running => { stall_noted = None; }
                    }
                }
                let first_activity = !first_posted
                    && state.lock().map(|g| g.trace.len() >= 2).unwrap_or(false);
                if first_activity || (cfg.progress_secs > 0 && last_progress.elapsed() >= progress_iv) {
                    last_progress = Instant::now();
                    let minute_pulse = last_minute_pulse.elapsed() >= Duration::from_secs(60);
                    // On the 60s quiet pulse, force a bounded tail resync (pass None)
                    // so operators always see recent trace lines even after a relayd restart.
                    let (body, next_tail) = state.lock()
                        .map(|st| format_progress_delta(msg_id, &st, if minute_pulse { None } else { last_sent_tail.as_deref() }))
                        .unwrap_or_default();
                    let err_line = live_err.lock().map(|g| g.clone()).unwrap_or_default();
                    let body = if body.lines().count() <= 1 && !err_line.is_empty() && err_line != last_sent_err {
                        last_sent_err = err_line.clone();
                        format!("{}\n!! {}", body, one_line(&err_line, 200))
                    } else { body };
                    let has_new_lines = body.lines().count() > 1;
                    // Every 60s of quiet execution, attach a lightweight proc_diag pulse
                    // (elapsed + cpu + open sockets) so operators always get a 1-minute
                    // heartbeat at zero LLM token cost.
                    let body = if minute_pulse {
                        last_minute_pulse = Instant::now();
                        let diag = proc_diag(child.id());
                        if !diag.is_empty() { format!("{}{}", body, diag) } else { body }
                    } else {
                        if has_new_lines { last_minute_pulse = Instant::now(); }
                        body
                    };
                    // Keep the heartbeat inside the mailbox ONLINE_WINDOW_MS (45s).
                    // When no new trace lines arrived, send only the 1-line header (~60-90 B)
                    // instead of re-posting a 10+ KiB duplicate snapshot.
                    if first_activity || has_new_lines || minute_pulse || last_sent_at.elapsed() > Duration::from_secs(25) {
                        first_posted = true;
                        last_sent_tail = next_tail;
                        last_sent_at = Instant::now();
                        post_progress(c, &cfg.name, &cfg.reply_to, &body, msg_id);
                    }
                }
                // Sample the runner's descendant tree a few Hz: a harness that
                // `setsid()`s each tool shell puts it outside `-pgid`, and once
                // the runner exits it is reparented away from the tree.
                if last_tree_sample.elapsed() >= Duration::from_secs(2) {
                    last_tree_sample = Instant::now();
                    cancel.note_descendants();
                }
                thread::sleep(Duration::from_millis(POLL_TICK_MS));
            }
            Err(_) => { cancel.kill_group(SIGKILL); let _ = child.kill(); break None; }
        }
    };
    // Reap any leftover grandchild processes in this turn's process group even
    // when the runner exited normally, preventing PPID=1 orphan leaks.
    cancel.kill_group(SIGTERM);
    thread::sleep(Duration::from_millis(50));
    cancel.kill_group(SIGKILL);
    cancel.clear_pgid();
    out_thread.join().ok();
    let err = err_thread.join().unwrap_or_default();
    let (output, session_seen, last_error, warning) = state.lock()
        .map(|g| (g.text.trim().to_string(), g.session_id.clone(), g.last_error.clone(), g.warning.clone()))
        .unwrap_or_default();
    let fenced = cancel.is_fenced();
    let exit_ok = !timed_out && !fenced && status.map(|s| s.success()).unwrap_or(false);
    let succeeded = effective_succeeded(exit_ok, &last_error);
    let cancelled = !fenced && (cancelled || (interrupt_sent.is_some() && !succeeded && !timed_out) || (cancel.is_requested() && !succeeded && !timed_out));
    // Persist the final trace so short runs (and reloads) still show what happened.
    // On operator stop, skip this extra HTTP round-trip: the report posted right
    // after already carries the trace tail.
    if !cancelled {
        if let Ok(st) = state.lock() {
            let (body, _) = format_progress_delta(msg_id, &st, last_sent_tail.as_deref());
            if body.lines().count() > 1 { post_progress(c, &cfg.name, &cfg.reply_to, &body, msg_id); }
        }
    }
    if supports_resume(f) {
        if let Some(sid) = session_seen.as_deref() { write_session_id(cfg, session_key, sid); }
    }
    if let Some(revision) = injected_revision.as_deref() { mark_seeded(cfg, session_key, revision); }
    if let Ok(g) = state.lock() {
        if g.usage_in > 0 || g.usage_out > 0 || g.cost_usd > 0.0 {
            let _ = record_thread_usage(cfg, session_key, g.usage_in, g.usage_cached_in, g.usage_out, g.cost_usd);
        }
        if let Some(db_path) = audit::default_audit_db_path(cfg) {
            let ts_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let run_status = if succeeded {
                "ok"
            } else if timed_out {
                "timeout"
            } else if cancelled {
                "stopped"
            } else if fenced {
                "fenced"
            } else {
                "error"
            };
            let outcome = if !g.text.trim().is_empty() {
                g.text.clone()
            } else if !last_error.trim().is_empty() {
                last_error.clone()
            } else {
                String::new()
            };
            audit::record_execution_async(
                db_path,
                audit::AuditRecord {
                    ts_ms,
                    agent: cfg.name.clone(),
                    task_id: msg_id,
                    root_id: audit::parse_root_id(session_key, msg_id),
                    session_key: session_key.to_string(),
                    model: cfg.model.clone(),
                    status: run_status.to_string(),
                    duration_ms: start.elapsed().as_millis() as i64,
                    tokens_in: g.usage_in,
                    tokens_cached_in: g.usage_cached_in,
                    tokens_out: g.usage_out,
                    cost_usd: g.cost_usd,
                    prompt_preview: prompt.to_string(),
                    outcome_preview: outcome,
                    worktree: cfg.workdir.clone(),
                },
            );
        }
    }
    if supports_resume(f) || f == Flavor::PiJson {
        let (turns, _last) = read_budget(cfg, session_key);
        let last_tokens = state.lock().map(|g| g.usage_in).unwrap_or(0);
        write_budget(cfg, session_key, if rotated || compacted { 1 } else { turns + 1 }, last_tokens);
    }
    let error_detail = resolve_error_detail(
        &last_error,
        &warning,
        fenced,
        succeeded,
        cancelled,
        timed_out,
        status.and_then(|s| s.code()),
    );
    if !warning.trim().is_empty() {
        log.log(&format!("runner warning (non-fatal, not a failure): {}", one_line(&warning, 180)));
    }
    let stderr_tail: String = String::from_utf8_lossy(&err)
        .lines().filter(|l| !is_noise_stderr(l)).rev().take(6)
        .collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    if !succeeded && !cancelled && !timed_out && resume_sid.is_some()
        && !is_transient_or_auth_error(&error_detail)
        && !is_transient_or_auth_error(&stderr_tail) {
        // Only drop a stored session id when the session itself is broken, not on
        // auth expiry / transient network errors / operator stop / timeout.
        clear_session_id(cfg, session_key);
        log.log("resumed session failed; dropped the stored session id");
    }
    let trace_tail = state.lock().map(|g| trace_tail(&g, 300)).unwrap_or_default();
    if !succeeded {
        log.log(&format!("cli failed: timed_out={} error_detail={} stderr_tail={}", timed_out, error_detail, stderr_tail));
    }
    if cancelled {
        log.log(&format!("task #{} stopped by operator", msg_id));
    }
    RunResult { output, succeeded, timed_out, cancelled, spawn_error: None, error_detail, stderr_tail, trace_tail }
}

#[derive(Clone)]
struct Task {
    id: i64,
    from: String,
    kind: String,
    body: String,
    reply_to: i64,
    depth: i32,
    chain: Vec<String>,
    cancel: Arc<CancelHandle>,
}

/// A structured handoff an agent can ask the loop to deliver:
///
/// ```text
/// ```relay-dispatch
/// to: @pi-go
/// kind: task
/// body: run the migration test and report the failing case
/// ```
/// ```
#[derive(Clone, Debug, PartialEq)]
struct Dispatch {
    to: String,
    kind: String,
    body: String,
}

fn dispatch_target_ok(target: &str) -> bool {
    let Some(name) = target.strip_prefix('@') else { return false };
    !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Split a `to:` field like `@se, @fd` or `` `@gw` `` into deduplicated `@name` targets.
fn parse_dispatch_targets(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let cleaned = part.trim().trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '(' | ')'));
        if cleaned.is_empty() { continue; }
        let norm = if cleaned.starts_with('@') { cleaned.to_string() } else { format!("@{}", cleaned) };
        if dispatch_target_ok(&norm) && !out.iter().any(|x| x == &norm) {
            out.push(norm);
        }
    }
    out
}

/// Parse comma-separated server URLs for multi-node failover (`--server url1,url2,url3`).
fn parse_server_urls(raw: &str) -> Vec<String> {
    let urls: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if urls.is_empty() { vec![raw.trim().to_string()] } else { urls }
}

fn poll_backoff_secs(consec_errs: u32) -> u64 {
    match consec_errs {
        0 => 1,
        1 => 1,
        2 => 2,
        3 => 4,
        4 => 8,
        _ => 10,
    }
}

/// Slot-releasing async wait specification (`relay-wait` fenced block).
#[derive(Debug, Clone, PartialEq, Eq)]
struct WaitSpec {
    check: String,
    interval_secs: u64,
    timeout_secs: u64,
    after_secs: u64,
    resume: String,
    checkpoint: String,
}

fn parse_wait_spec(output: &str) -> Option<WaitSpec> {
    let mut in_block = false;
    let (mut check, mut resume, mut checkpoint) = (String::new(), String::new(), String::new());
    let (mut interval_secs, mut timeout_secs, mut after_secs) = (60u64, 1800u64, 0u64);
    let mut found = false;
    for line in output.lines() {
        let t = line.trim();
        if !in_block {
            if t.starts_with("```") && t[3..].trim().eq_ignore_ascii_case("relay-wait") {
                in_block = true;
                found = true;
            }
            continue;
        }
        if t.starts_with("```") {
            break;
        }
        if let Some((k, v)) = t.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "check" | "cmd" => check = val.to_string(),
                "interval" | "interval_secs" => interval_secs = val.parse::<u64>().unwrap_or(60).clamp(10, 300),
                "timeout" | "timeout_secs" => timeout_secs = val.parse::<u64>().unwrap_or(1800).clamp(30, 7200),
                "after" | "after_secs" | "delay" => after_secs = val.parse::<u64>().unwrap_or(0).clamp(10, 7200),
                "resume" | "prompt" | "message" => resume = val.to_string(),
                "checkpoint" | "state" | "context" => checkpoint = val.to_string(),
                _ => {}
            }
        }
    }
    if !found || (check.is_empty() && after_secs == 0) {
        return None;
    }
    if resume.is_empty() {
        resume = "External wait condition settled; continue task.".into();
    }
    Some(WaitSpec { check, interval_secs, timeout_secs, after_secs, resume, checkpoint })
}

/// Extract how many consecutive `relay-wait` yield-resume cycles have occurred
/// from a task body produced by `format_wait_settle_body`.
fn extract_wait_yield_count(body: &str) -> u32 {
    let Some(pos) = body.find("[relay-wait settled for #") else {
        return 0;
    };
    let tail = &body[pos..];
    if let Some(y_pos) = tail.find("(yield #") {
        let digits: String = tail[y_pos + 8..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(n) = digits.parse::<u32>() {
            return n.max(1);
        }
    }
    1
}

/// Build the wake-up message posted when a `relay-wait` watcher settles.
/// Carries the consecutive yield counter, KV/prompt-cache warmth hint, and any
/// self-contained checkpoint so cold-context resumption avoids re-exploring.
fn format_wait_settle_body(
    agent_name: &str,
    task_id: i64,
    outcome: &str,
    spec: &WaitSpec,
    elapsed_secs: u64,
    yield_num: u32,
    kv_ttl_secs: u64,
    max_consecutive_waits: u32,
) -> String {
    let cache_hint = if elapsed_secs >= kv_ttl_secs {
        format!(
            "context_cache: cold after {}s (>= {}s TTL) — rely on Checkpoint below instead of re-exploring from scratch",
            elapsed_secs, kv_ttl_secs
        )
    } else {
        format!("context_cache: warm ({}s < {}s TTL)", elapsed_secs, kv_ttl_secs)
    };
    let mut body = format!(
        "@{} [relay-wait settled for #{} (yield #{})] {}\n[{}]",
        agent_name, task_id, yield_num, outcome, cache_hint
    );
    if max_consecutive_waits > 0 && yield_num >= max_consecutive_waits {
        body.push_str(&format!(
            "\n[wait_policy: final yield ({}/{}) — do NOT emit another relay-wait; finish, dispatch, or escalate]",
            yield_num, max_consecutive_waits
        ));
    }
    if !spec.checkpoint.trim().is_empty() {
        body.push_str(&format!("\n\nCheckpoint:\n{}", spec.checkpoint.trim()));
    }
    body.push_str(&format!("\n\nResume instructions:\n{}", spec.resume));
    body
}

/// `mbp_claim` returns `1` when the lease is ours, `0` when held elsewhere/terminal,
/// and `-1` on transport/API error.
fn is_lease_renewed(rc: c_int) -> bool {
    rc == 1
}

/// Independent background lease-keeper RAII guard (mirrors `web/spec/relay_loop_resilience.ts`).
/// Renews the 3-minute claim lease every 55s across workspace prep, CLI execution,
/// finalize/lint, gate-repair, and report posting. If all endpoints remain unreachable
/// for 3 consecutive cycles, self-fences by requesting cancel so split-brain never occurs.
struct LeaseKeeper {
    done: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LeaseKeeper {
    fn start(
        cfg: Config,
        task_id: i64,
        cancel: Arc<CancelHandle>,
        active_server_idx: Arc<AtomicUsize>,
    ) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let done_bg = Arc::clone(&done);
        let handle = thread::spawn(move || {
            let urls = parse_server_urls(&cfg.server);
            let (cca, ccert, ckey, ccn, cname) = (
                cstr(&cfg.ca), cstr(&cfg.cert), cstr(&cfg.key), cstr(&cfg.server_cn), cstr(&cfg.name),
            );
            let mut consec_fail = 0u32;
            let mut elapsed_s = 0u32;
            let mut renewal_confirmed = false;
            while !done_bg.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_secs(1));
                if done_bg.load(Ordering::SeqCst) { break; }
                elapsed_s += 1;
                if (elapsed_s as u64) < LEASE_RENEW_INTERVAL_SECS.saturating_sub(5) {
                    continue;
                }
                elapsed_s = 0;
                let idx = active_server_idx.load(Ordering::SeqCst) % urls.len().max(1);
                let mut renewed = false;
                let mut explicit_lost = false;
                let mut claim_error = String::new();
                'retry_tick: for retry in 0..3 {
                    for offset in 0..urls.len() {
                        let try_idx = (idx + offset) % urls.len();
                        let raw = unsafe { mbp_new(cstr(&urls[try_idx]).as_ptr(), cca.as_ptr(), ccert.as_ptr(), ckey.as_ptr(), ccn.as_ptr()) };
                        if raw.is_null() { continue; }
                        let rc = unsafe { mbp_claim(raw, cname.as_ptr(), task_id, 300_000) };
                        if !is_lease_renewed(rc) { claim_error = last_err(raw); }
                        unsafe { mbp_free(raw); }
                        if is_lease_renewed(rc) {
                            if try_idx != idx { active_server_idx.store(try_idx, Ordering::SeqCst); }
                            renewed = true;
                            break 'retry_tick;
                        }
                        if rc == 0 {
                            explicit_lost = true;
                        }
                    }
                    if explicit_lost || done_bg.load(Ordering::SeqCst) { break; }
                    if retry < 2 { thread::sleep(Duration::from_secs(3)); }
                }
                if renewed {
                    consec_fail = 0;
                    if !renewal_confirmed {
                        renewal_confirmed = true;
                        // A lapsed lease hands a running task to another process;
                        // the first confirmation makes that visible in the log.
                        let mut flog = Logger::new(&cfg.log_file);
                        flog.log(&format!(
                            "task #{} lease renewal confirmed while running",
                            task_id
                        ));
                    }
                } else {
                    consec_fail += 1;
                    let mut flog = Logger::new(&cfg.log_file);
                    flog.log(&format!(
                        "task #{} lease renewal failed ({}. failure, explicit_lost={}, error={})",
                        task_id, consec_fail, explicit_lost, claim_error,
                    ));
                    if (explicit_lost && consec_fail >= 2) || consec_fail >= 4 {
                        // Self-fence before lease expiry to prevent split-brain execution,
                        // using `request_fence()` (NOT operator stop) so SOTA Guard fires.
                        flog.log(&format!("task #{} LeaseKeeper self-fencing after {} failed renewal(s) (explicit_lost={})", task_id, consec_fail, explicit_lost));
                        cancel.request_fence();
                        break;
                    }
                }
            }
        });
        LeaseKeeper { done, handle: Some(handle) }
    }
}

impl Drop for LeaseKeeper {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_wait_watcher(
    cfg: Config,
    spec: WaitSpec,
    task_id: i64,
    thread_root: i64,
    depth: i32,
    yield_num: u32,
    chain_csv_str: String,
    workdir: String,
    active_watchers: Arc<AtomicUsize>,
    cancels: Arc<Mutex<std::collections::HashMap<i64, Arc<CancelHandle>>>>,
    active_server_idx: Arc<AtomicUsize>,
) {
    let cancel = Arc::new(CancelHandle::new());
    cancels.lock().unwrap().insert(task_id, Arc::clone(&cancel));
    active_watchers.fetch_add(1, Ordering::SeqCst);
    thread::spawn(move || {
        let mut log = Logger::new(&cfg.log_file);
        let started = Instant::now();
        let sleep_cancellable = |secs: u64, tok: &CancelHandle| -> bool {
            for _ in 0..secs {
                if tok.is_requested() { return true; }
                thread::sleep(Duration::from_secs(1));
            }
            tok.is_requested()
        };
        let outcome = if spec.check.is_empty() {
            if sleep_cancellable(spec.after_secs, &cancel) {
                None
            } else {
                Some(format!("timer elapsed ({}s)", spec.after_secs))
            }
        } else {
            let deadline = Duration::from_secs(spec.timeout_secs);
            let mut last_out: String;
            loop {
                if cancel.is_requested() { break None; }
                let res = Command::new("sh")
                    .arg("-c")
                    .arg(&spec.check)
                    .current_dir(&workdir)
                    .output();
                match res {
                    Ok(out) => {
                        let s = String::from_utf8_lossy(&out.stdout);
                        let e = String::from_utf8_lossy(&out.stderr);
                        last_out = one_line(if s.trim().is_empty() { e.trim() } else { s.trim() }, 400);
                        if out.status.success() {
                            break Some(format!("check succeeded in {}s: {}", started.elapsed().as_secs(), last_out));
                        }
                    }
                    Err(err) => {
                        last_out = format!("spawn error: {}", err);
                    }
                }
                if started.elapsed() >= deadline {
                    break Some(format!("wait timed out after {}s (last output: {})", started.elapsed().as_secs(), last_out));
                }
                if sleep_cancellable(spec.interval_secs, &cancel) { break None; }
            }
        };
        if let Some(outcome) = outcome {
            if !cancel.is_requested() {
                let urls = parse_server_urls(&cfg.server);
                let idx = active_server_idx.load(Ordering::SeqCst) % urls.len().max(1);
                let (cca, ccert, ckey, ccn) = (cstr(&cfg.ca), cstr(&cfg.cert), cstr(&cfg.key), cstr(&cfg.server_cn));
                let body = format_wait_settle_body(
                    &cfg.name,
                    task_id,
                    &outcome,
                    &spec,
                    started.elapsed().as_secs(),
                    yield_num,
                    cfg.wait_kv_ttl_secs,
                    cfg.max_consecutive_waits,
                );
                let to = format!("@{}", cfg.name);
                let mut delivered = false;
                for offset in 0..urls.len() {
                    let try_idx = (idx + offset) % urls.len();
                    let raw = unsafe { mbp_new(cstr(&urls[try_idx]).as_ptr(), cca.as_ptr(), ccert.as_ptr(), ckey.as_ptr(), ccn.as_ptr()) };
                    if raw.is_null() { continue; }
                    let sent = retry_send_ex(raw, &cfg.name, &to, &body, "msg", thread_root, depth.max(1), &chain_csv_str, &mut log);
                    unsafe { mbp_free(raw); }
                    if let Some(mid) = sent {
                        if try_idx != idx { active_server_idx.store(try_idx, Ordering::SeqCst); }
                        log.log(&format!("relay-wait watcher woke @{} with message #{} ({})", cfg.name, mid, one_line(&outcome, 120)));
                        delivered = true;
                        break;
                    }
                }
                if !delivered {
                    log.log(&format!("relay-wait watcher for #{} failed to deliver settle message to all {} endpoint(s) ({})", task_id, urls.len(), one_line(&outcome, 120)));
                }
            }
        } else {
            log.log(&format!("relay-wait watcher for #{} cancelled by operator stop", task_id));
        }
        cancels.lock().unwrap().remove(&task_id);
        active_watchers.fetch_sub(1, Ordering::SeqCst);
    });
}

/// Schedule a `relay-wait` watcher from an agent output when a valid wait
/// directive is present and the turn was not cancelled. Returns true when a
/// watcher was registered; callers use this to suppress auto-escalation, not
/// for slot accounting (the slot releases at turn end regardless).
#[allow(clippy::too_many_arguments)]
fn schedule_relay_wait(
    output: &str,
    cancelled: bool,
    cfg: &Config,
    task_id: i64,
    thread_root: i64,
    depth: i32,
    chain_csv_str: String,
    workdir: String,
    active_watchers: &Arc<AtomicUsize>,
    cancels: &Arc<Mutex<std::collections::HashMap<i64, Arc<CancelHandle>>>>,
    active_server_idx: &Arc<AtomicUsize>,
    log: &mut Logger,
    notes: &mut Vec<String>,
) -> bool {
    schedule_relay_wait_with_yields(
        output,
        cancelled,
        cfg,
        task_id,
        thread_root,
        depth,
        0,
        chain_csv_str,
        workdir,
        active_watchers,
        cancels,
        active_server_idx,
        log,
        notes,
    )
}

#[allow(clippy::too_many_arguments)]
fn schedule_relay_wait_with_yields(
    output: &str,
    cancelled: bool,
    cfg: &Config,
    task_id: i64,
    thread_root: i64,
    depth: i32,
    prior_yields: u32,
    chain_csv_str: String,
    workdir: String,
    active_watchers: &Arc<AtomicUsize>,
    cancels: &Arc<Mutex<std::collections::HashMap<i64, Arc<CancelHandle>>>>,
    active_server_idx: &Arc<AtomicUsize>,
    log: &mut Logger,
    notes: &mut Vec<String>,
) -> bool {
    if cancelled || output.trim().is_empty() {
        return false;
    }
    let Some(wspec) = parse_wait_spec(output) else {
        return false;
    };
    if cfg.max_consecutive_waits > 0 && prior_yields >= cfg.max_consecutive_waits {
        let msg = format!(
            "wait_policy: consecutive yield limit ({}/{}) reached; refusing another yield-resume cycle",
            prior_yields, cfg.max_consecutive_waits
        );
        log.log(&format!("task #{}: {}", task_id, msg));
        notes.push(msg);
        return false;
    }
    let expected_wait = if wspec.check.is_empty() { wspec.after_secs } else { wspec.timeout_secs };
    if expected_wait < cfg.wait_min_yield_secs {
        notes.push(format!(
            "wait_policy: short yield ({}s < {}s min_yield); prefer in-turn condition wait to keep hot context",
            expected_wait, cfg.wait_min_yield_secs
        ));
    } else if wspec.checkpoint.trim().is_empty() && expected_wait >= cfg.wait_kv_ttl_secs {
        notes.push(
            "wait_policy: long yield without checkpoint; include `checkpoint:` in relay-wait for cold-context resume".to_string()
        );
    }
    let next_yield = prior_yields.saturating_add(1);
    let label = if wspec.check.is_empty() {
        format!("timer {}s, yield #{}", wspec.after_secs, next_yield)
    } else {
        format!("check every {}s (timeout {}s, yield #{})", wspec.interval_secs, wspec.timeout_secs, next_yield)
    };
    log.log(&format!("task #{}: spawning async relay-wait watcher ({}) and releasing slot", task_id, label));
    notes.push(format!("async wait scheduled ({}) — slot releases at turn end", label));
    spawn_wait_watcher(
        cfg.clone(),
        wspec,
        task_id,
        thread_root,
        depth.max(1),
        next_yield,
        chain_csv_str,
        workdir,
        Arc::clone(active_watchers),
        Arc::clone(cancels),
        Arc::clone(active_server_idx),
    );
    true
}

/// Output consumed from a SOTA Action-Closure retry turn.
struct ClosureGateOutput {
    dispatches: Vec<Dispatch>,
    wait_registered: bool,
    cancelled: bool,
}

/// Consume the retry turn's output for the SOTA Action-Closure gate.
#[allow(clippy::too_many_arguments)]
fn consume_closure_gate_output(
    gate_res: &RunResult,
    cfg: &Config,
    task_id: i64,
    thread_root: i64,
    depth: i32,
    chain_csv_str: String,
    workdir: String,
    active_watchers: &Arc<AtomicUsize>,
    cancels: &Arc<Mutex<std::collections::HashMap<i64, Arc<CancelHandle>>>>,
    active_server_idx: &Arc<AtomicUsize>,
    log: &mut Logger,
    notes: &mut Vec<String>,
) -> ClosureGateOutput {
    if gate_res.cancelled {
        log.log(&format!(
            "task #{}: SOTA Action-Closure retry cancelled — no dispatch or wait registered",
            task_id
        ));
        notes.push("sota_closure_gate: retry cancelled".to_string());
        return ClosureGateOutput {
            dispatches: Vec::new(),
            wait_registered: false,
            cancelled: true,
        };
    }
    if !gate_res.succeeded || gate_res.output.trim().is_empty() {
        return ClosureGateOutput {
            dispatches: Vec::new(),
            wait_registered: false,
            cancelled: false,
        };
    }
    let dispatches = parse_dispatches(&gate_res.output);
    let wait_registered = schedule_relay_wait(
        &gate_res.output,
        false,
        cfg,
        task_id,
        thread_root,
        depth,
        chain_csv_str,
        workdir,
        active_watchers,
        cancels,
        active_server_idx,
        log,
        notes,
    );
    if wait_registered {
        notes.push("sota_closure_gate: recovered wait".to_string());
    }
    ClosureGateOutput {
        dispatches,
        wait_registered,
        cancelled: false,
    }
}

/// Whether the closure-gate retry outcome releases the incomplete obligation
/// from escalation.
fn closure_gate_suppresses_escalation(added: usize, wait_registered: bool, cancelled: bool) -> bool {
    added > 0 || wait_registered || cancelled
}

/// Maximum peer-to-peer dialogue turns per thread (mirrors MAX_TURNS in
/// `web/spec/agent_dialogue.ts`, preventing unbounded chatter).
const MAX_DIALOGUE_TURNS: u32 = 12;

/// Extract current turn number from an incoming `[relay-discuss ... turn=N/M ...]` header.
fn extract_dialogue_turn(body: &str) -> u32 {
    let Some(pos) = body.find("[relay-discuss") else { return 0; };
    let rest = &body[pos..];
    let end = rest.find(']').unwrap_or(rest.len());
    let header = &rest[..end];
    let Some(tpos) = header.find("turn=") else { return 1; };
    let after = &header[tpos + 5..];
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().unwrap_or(1)
}

/// Parse `relay-discuss` fenced blocks into bounded peer-to-peer `msg` dispatches.
/// Enforces TLA+ `invBoundedTurns` (drops any reply once `incoming_turn >= MAX_DIALOGUE_TURNS`)
/// and attaches `[relay-discuss topic=... turn=N/6 move=...]` so Relay FE renders
/// multi-level conversation flow and `relay-context.mjs` indexes peer edges.
fn parse_discussions(output: &str, incoming_turn: u32) -> Vec<Dispatch> {
    if incoming_turn >= MAX_DIALOGUE_TURNS {
        return Vec::new();
    }
    let next_turn = incoming_turn.saturating_add(1).min(MAX_DIALOGUE_TURNS);
    let mut out = Vec::new();
    let mut cur: Option<(Vec<String>, String, String, String)> = None;
    let flush = |cur: Option<(Vec<String>, String, String, String)>, out: &mut Vec<Dispatch>| {
        if let Some((targets, topic, mv, body)) = cur {
            let trimmed = body.trim();
            if trimmed.is_empty() || targets.is_empty() { return; }
            let clean_topic = if topic.trim().is_empty() {
                "open-discussion".to_string()
            } else {
                topic.trim().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect()
            };
            let clean_move = match mv.trim().to_ascii_lowercase().as_str() {
                "propose" | "build_on" | "challenge" | "question" | "spark" | "synthesize" => mv.trim().to_ascii_lowercase(),
                _ => if incoming_turn == 0 { "propose".to_string() } else { "build_on".to_string() },
            };
            for to in targets {
                let msg_body = format!(
                    "{} [relay-discuss topic={} turn={}/{} move={}]\n{}",
                    to, clean_topic, next_turn, MAX_DIALOGUE_TURNS, clean_move, trimmed
                );
                out.push(Dispatch { to, kind: "msg".to_string(), body: msg_body });
            }
        }
    };
    for line in output.lines() {
        let t = line.trim();
        if cur.is_none() {
            if t == "```relay-discuss" || t == "``` relay-discuss" {
                cur = Some((Vec::new(), String::new(), String::new(), String::new()));
            }
            continue;
        }
        if t == "```" {
            flush(cur.take(), &mut out);
            continue;
        }
        let (targets, topic, mv, body) = cur.as_mut().unwrap();
        if let Some(rest) = t.strip_prefix("to:") {
            for tgt in parse_dispatch_targets(rest) {
                if !targets.iter().any(|x| x == &tgt) { targets.push(tgt); }
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("topic:") {
            *topic = rest.trim().trim_matches(|c: char| matches!(c, '`' | '"' | '\'')).to_string();
            continue;
        }
        if let Some(rest) = t.strip_prefix("move:") {
            *mv = rest.trim().trim_matches(|c: char| matches!(c, '`' | '"' | '\'')).to_string();
            continue;
        }
        if let Some(rest) = t.strip_prefix("body:") {
            *body = rest.trim().to_string();
        } else if !body.is_empty() || !t.is_empty() {
            if !body.is_empty() { body.push('\n'); }
            body.push_str(line);
        }
    }
    flush(cur, &mut out);
    out
}

/// Parse every `relay-dispatch` fenced block in the agent's final text.
/// Supports multi-target `to: @a, @b`, strips markdown backticks around targets,
/// and strictly excludes `to:`/`kind:` header lines from `d.body`.
fn parse_dispatches(output: &str) -> Vec<Dispatch> {
    let mut out = Vec::new();
    let mut cur: Option<(Vec<String>, String, String)> = None;
    let flush = |cur: Option<(Vec<String>, String, String)>, out: &mut Vec<Dispatch>| {
        if let Some((targets, kind, body)) = cur {
            let trimmed = body.trim().to_string();
            if trimmed.is_empty() { return; }
            let k = if kind.trim().is_empty() { "task".to_string() } else { kind.trim().to_string() };
            for to in targets {
                out.push(Dispatch { to, kind: k.clone(), body: trimmed.clone() });
            }
        }
    };
    for line in output.lines() {
        let t = line.trim();
        if cur.is_none() {
            if t == "```relay-dispatch" || t == "``` relay-dispatch" {
                cur = Some((Vec::new(), "task".into(), String::new()));
            }
            continue;
        }
        if t == "```" {
            flush(cur.take(), &mut out);
            continue;
        }
        let (targets, kind, body) = cur.as_mut().unwrap();
        if let Some(rest) = t.strip_prefix("to:") {
            for tgt in parse_dispatch_targets(rest) {
                if !targets.iter().any(|x| x == &tgt) { targets.push(tgt); }
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("kind:") {
            let v = rest.trim().trim_matches(|c: char| matches!(c, '`' | '"' | '\''));
            if !v.is_empty() { *kind = v.to_string(); }
            continue;
        }
        if let Some(rest) = t.strip_prefix("body:") {
            *body = rest.trim().to_string();
        } else if !body.is_empty() || !t.is_empty() {
            if !body.is_empty() { body.push('\n'); }
            body.push_str(line);
        }
    }
    // an unclosed block is still useful if it has a target and body
    flush(cur, &mut out);
    out
}

/// Guardrails that make agent-to-agent dispatch safe: a target, no self-send,
/// a depth budget, a chain without repeats, and a per-turn count.
/// When a delegated subtask (`depth >= 1`) finishes, return its upstream caller
/// so relay-loop wakes it automatically instead of stranding the workflow.
/// Unwind depth when returning a completed subtask callback to its upstream caller.
/// Keeps `depth >= 1` so `should_trigger_for_mentions` always routes callbacks
/// regardless of collaborator `@mentions` in the summary body.
fn callback_depth(current_depth: i32) -> i32 {
    current_depth.saturating_sub(1).max(1)
}

/// Pick the executor that a failed review should bounce back to: the last
/// agent in the review task's chain (the one that requested the review), or
/// the sender when the chain is empty. Never bounces to the reviewer itself,
/// the human lead, or system identities.
fn review_bounce_target(t: &Task, self_name: &str) -> Option<String> {
    let raw = t.chain.last().cloned().unwrap_or_else(|| t.from.clone());
    let name = raw.trim().trim_start_matches('@').to_string();
    if name.is_empty() || name == self_name || matches!(name.as_str(), "lead" | "system" | "agy-dev") {
        return None;
    }
    Some(name)
}

/// True when a clean, read-only status report (no code diff) would only
/// reopen a repetitive L1 review on open contract items that were already
/// reviewed earlier in this thread.
fn should_skip_readonly_contract_review(
    result_succeeded: bool,
    diff_hash: Option<&str>,
    open_contract_items: usize,
    prior_review_count: usize,
    readback_complete: bool,
) -> bool {
    result_succeeded
        && diff_hash.map(|h| h.trim().is_empty()).unwrap_or(true)
        && open_contract_items > 0
        && readback_complete
        && prior_review_count >= 1
}

/// Filter heuristic Todo candidates down to P0 structural blockers
/// (`permission` / `contract`) before spending a reviewer LLM turn.
/// Advisory P1/P2 heuristics (`seed_rollout`, `knowledge`, `context_drift`,
/// `continuation`, `e2e`, `ci_mr`) stay in notes/Attention without burning
/// a reviewer agent's tokens.
fn todo_items_requiring_review(items: &[TodoGateItem]) -> Vec<TodoGateItem> {
    items
        .iter()
        .filter(|i| {
            i.priority.eq_ignore_ascii_case("P0")
                && matches!(i.category.as_str(), "permission" | "contract")
        })
        .cloned()
        .collect()
}

/// True when the current diff (by full-patch SHA-256) was already reviewed in a
/// complete thread readback. Re-opening a review for an unchanged diff wastes a
/// round: the loop dedupes it and routes the decision to the human instead.
fn review_diff_already_reviewed(
    diff_hash: Option<&str>,
    readback_complete: bool,
    prior_review_hashes: &[String],
) -> bool {
    matches!(diff_hash, Some(h) if !h.is_empty() && readback_complete && prior_review_hashes.iter().any(|x| x == h))
}

/// True when a review request was escalated because open obligations
/// (`relay-contract` or `successor_id`) lacked concrete `relay-dispatch` or
/// `relay-wait` carriers.
fn is_incomplete_review_reason(reason: &str) -> bool {
    let lower = reason.trim().to_ascii_lowercase();
    lower.starts_with("incomplete (")
        || lower.starts_with("uncovered relay-contract")
        || lower.contains("open relay-contract")
        || lower.contains("with no relay-dispatch")
        || lower.contains("after partial relay-dispatch")
}

/// Build the `review` request body. The packet is not duplicated inline: the
/// reviewer resolves the referenced report through `preflight_forwarded_reports`,
/// which renders the diff patch, file list, deterministic applet receipts and
/// narrative. The request demands ONE direct PASS/FAIL verdict and forbids
/// reviewer dispatch (no buck-passing), so a FAIL bounces straight back to the
/// requesting executor.
fn build_review_request_body(
    review_tier_label: &str,
    requester: &str,
    tier: &str,
    task_id: i64,
    report_id: i64,
    reason: &str,
    diff_hash: Option<&str>,
) -> String {
    let diff_line = diff_hash
        .filter(|h| !h.trim().is_empty())
        .map(|h| format!("\ndiff_hash={}", h))
        .unwrap_or_default();
    let closure_clause = if is_incomplete_review_reason(reason) {
        format!(
            " Closure check: this review was escalated because open relay-contract items or an unresolved successor lacked a concrete `relay-dispatch`, `relay-wait`, or valid `human-authorization` blocker. Even if the code diff is clean, return `VERDICT: FAIL` unless every open item is genuinely already covered or closed, so @{} is bounced back to emit the missing dispatches or close the remaining work.",
            requester
        )
    } else {
        String::new()
    };
    format!(
        "{} requested by @{} (tier={}, task #{}, report #{}, reason: {}).\n\n\
         The review packet (changed files, diff patch, deterministic applet receipts, narrative) is auto-attached from report #{}. Judge it directly in ONE round and end with `VERDICT: PASS` or `VERDICT: FAIL` plus concrete `path:line` findings (no redesign, no new scope). Do NOT dispatch another agent and do NOT ask for another review round; a FAIL bounces straight back to @{} with your findings. Use the applets (`code-lint`, `md-lint`, `mr-lint`, `nmem-lint`) for deterministic checks instead of hand-rolled ones.{}{}",
        review_tier_label, requester, tier, task_id, report_id,
        one_line(reason, 220), report_id, requester, closure_clause, diff_line
    )
}

/// Compute downstream depth for a `relay-dispatch`. SOTA arbitrators (`agent_tier == "sota"`)
/// reset the local delegation depth to `1` when opening a new remediation milestone, while
/// `chain.len() < 16` and the per-agent visit guard still enforce strict finite termination.
fn dispatch_next_depth(cfg: &Config, current_depth: i32) -> i32 {
    if cfg.agent_tier == "sota" {
        1
    } else {
        current_depth + 1
    }
}

fn delegate_caller(t: &Task, self_name: &str, _max_depth: u32, dispatched: &[String]) -> Option<String> {
    // Only delegated subtasks (`kind == "task"`) unwind a completion callback to their caller.
    // Upward escalations (`kind == "review"`) transfer ownership to SOTA, and callbacks (`kind == "msg"`)
    // are terminal notifications — bouncing either back creates @gpt <-> worker ping-pong (#19159).
    if t.kind != "task" || t.depth < 1 || t.chain.len() >= 16 {
        return None;
    }
    let caller = t.chain.last()?.trim().trim_start_matches('@');
    if caller.is_empty()
        || caller == self_name
        || matches!(caller, "lead" | "system" | "agy-dev")
    {
        return None;
    }
    if dispatched.iter().any(|d| d.trim_start_matches('@') == caller) {
        return None;
    }
    Some(caller.to_string())
}

/// Deterministic execution-path gate verdict (mirrors web/spec/execution_gate.ts).
#[derive(Debug, Clone, PartialEq, Eq)]
struct GateVerdict {
    passed: bool,
    failures: Vec<String>,
    notes: Vec<String>,
}

/// Mechanical style/tone lint for final agent reports: rejects filler
/// pleasantries ("好的/很高兴/随时告诉我/Happy to help") so output stays
/// serious, concise, and direct. High-precision to avoid false positives.
fn lint_report_style(output: &str) -> Option<String> {
    let text = output.trim();
    if text.is_empty() {
        return None;
    }
    let first_line = text.lines().next().unwrap_or("").trim();
    let last_line = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let first_low = first_line.to_ascii_lowercase();
    let last_low = last_line.to_ascii_lowercase();

    const LEAD_PHRASES: &[&str] = &[
        "好的，", "好的,", "好的！", "好的!", "没问题，", "没问题！",
        "很高兴", "非常乐意", "当然可以", "当然！", "太棒了",
        "sure!", "sure,", "certainly!", "of course!", "great question",
        "happy to help", "awesome!", "glad to help", "absolutely!",
    ];
    for p in LEAD_PHRASES {
        if first_low.starts_with(p) {
            return Some(format!("leading pleasantry/filler {:?}", p));
        }
    }

    const TRAIL_PHRASES: &[&str] = &[
        "随时告诉我", "如有需要", "如有任何问题", "希望对你有帮助", "希望对您有帮助",
        "欢迎随时", "如果需要进一步", "let me know if you need", "happy to help",
        "hope this helps", "feel free to ask",
    ];
    for p in TRAIL_PHRASES {
        if last_low.contains(p) {
            return Some(format!("trailing pleasantry/filler {:?}", p));
        }
    }
    None
}

/// Mechanical semantic lint for embedded `relay-chart` JSON blocks:
/// rejects mixing incompatible physical dimensions (e.g. CPU % and Memory/RSS GiB/MB/bytes)
/// on a single shared axis so agents split them into separate charts before reporting.
fn lint_chart_specs(output: &str) -> Option<String> {
    let mut rest = output;
    while let Some(pos) = rest.find("```relay-chart") {
        let after = &rest[pos + "```relay-chart".len()..];
        let Some(end) = after.find("```") else { break };
        let block = after[..end].trim();
        let low = block.to_ascii_lowercase();
        let has_cpu = low.contains("cpu");
        let has_mem = low.contains("rss") || low.contains("mem") || low.contains("gib") || low.contains("mib") || low.contains("bytes") || low.contains("内存") || low.contains("字节");
        if has_cpu && has_mem {
            return Some("relay-chart mixes CPU and Memory/RSS/bytes on one chart; split into separate charts per physical unit".into());
        }
        rest = &after[end + 3..];
    }
    None
}

fn evaluate_execution_gate(
    cfg: &Config,
    wt: Option<&worktree::TaskWorktree>,
    res: &RunResult,
) -> GateVerdict {
    let mut failures = Vec::new();
    let mut notes = Vec::new();
    if res.cancelled || res.timed_out || !res.succeeded {
        return GateVerdict { passed: false, failures, notes };
    }
    if res.output.trim().is_empty() {
        failures.push("empty report output".into());
    } else {
        if let Some(style_err) = lint_report_style(&res.output) {
            let msg = format!("lint: report-style fail ({})", style_err);
            failures.push(msg.clone());
            notes.push(msg);
        }
        if let Some(chart_err) = lint_chart_specs(&res.output) {
            let msg = format!("lint: relay-chart fail ({})", chart_err);
            failures.push(msg.clone());
            notes.push(msg);
        }
    }
    if cfg.post_lint {
        if let Some(w) = wt {
            for lnote in worktree::run_post_lint(w) {
                if lnote.contains(" fail ") {
                    failures.push(lnote.clone());
                }
                notes.push(lnote);
            }
        }
    }
    GateVerdict { passed: failures.is_empty(), failures, notes }
}

/// Deterministic gate repair is allowed only for a completed, non-billing turn
/// with retries remaining. A provider billing error is non-retryable: re-running
/// the model cannot fix it and would burn another 402 call.
fn gate_repair_retry_allowed(res: &RunResult, gate_retries: u32, max_gate_retries: u32) -> bool {
    res.succeeded
        && !res.cancelled
        && !res.timed_out
        && gate_retries < max_gate_retries
        && provider_billing_detail(res).is_none()
}

fn gate_repair_prompt(failures: &[String], attempt: u32, max_retries: u32) -> String {
    format!(
        "Deterministic execution-path gate failed (repair attempt {}/{}):\n- {}\n\nFix these exact gate failures in your workspace/report and provide a concise final result.",
        attempt,
        max_retries,
        failures.join("\n- ")
    )
}

/// Extract complete fenced blocks for a given info string (e.g. `relay-dispatch`
/// or `relay-wait`), preserving their original markdown formatting.
fn extract_fenced_blocks(output: &str, lang: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut cur: Option<Vec<&str>> = None;
    for line in output.lines() {
        let t = line.trim();
        if let Some(ref mut buf) = cur {
            buf.push(line);
            if t == "```" {
                blocks.push(buf.join("\n"));
                cur = None;
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("```") {
            if rest.trim().eq_ignore_ascii_case(lang) {
                cur = Some(vec![line]);
            }
        }
    }
    blocks
}

/// Preserve the substantive report produced on the primary turn when a short
/// gate-repair turn follows (prevents "Both gate failures are fixed" from
/// overwriting the actual task report). When a full-length repair replaces the
/// primary output (e.g. after a `relay-chart` lint repair), preserve any
/// `relay-dispatch` or `relay-wait` blocks from the primary turn that the
/// repair omitted so downstream work is never silently dropped.
fn merge_gate_repair_output(primary: &str, repair: &str) -> String {
    let p = primary.trim();
    let r = repair.trim();
    if p.is_empty() {
        return r.to_string();
    }
    if r.is_empty() || r == p {
        return p.to_string();
    }
    if r.len() * 2 < p.len() {
        format!("{}\n\n---\n**Gate repair:** {}", p, r)
    } else {
        let mut out = r.to_string();
        if parse_dispatches(r).is_empty() && !parse_dispatches(p).is_empty() {
            for blk in extract_fenced_blocks(p, "relay-dispatch") {
                out.push_str("\n\n");
                out.push_str(&blk);
            }
        }
        if extract_fenced_blocks(r, "relay-wait").is_empty() {
            for blk in extract_fenced_blocks(p, "relay-wait") {
                out.push_str("\n\n");
                out.push_str(&blk);
            }
        }
        out
    }
}

/// Complete structured ```relay-approve card. It requests operator approval
/// for one contract item and never grants it: all five fields (`item`,
/// `target`, `scope`, `risks`, `constraints`) must be non-empty and free of
/// documentation placeholders. A partial or unbound card is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RelayApproveCard {
    item: String,
    target: String,
    scope: String,
    risks: String,
    constraints: String,
}

fn parse_relay_approve_cards(output: &str) -> Vec<RelayApproveCard> {
    let mut out = Vec::new();
    let mut in_block = false;
    let mut block = String::new();
    for line in output.lines() {
        let t = line.trim();
        if !in_block {
            if t.starts_with("```") && t[3..].trim().eq_ignore_ascii_case("relay-approve") {
                in_block = true;
                block.clear();
            }
            continue;
        }
        if t.starts_with("```") {
            in_block = false;
            let mut item = String::new();
            let mut target = String::new();
            let mut scope = String::new();
            let mut risks = String::new();
            let mut constraints = String::new();
            for raw in block.lines() {
                let Some((k, v)) = raw.split_once(':') else { continue };
                let value = v.trim().to_string();
                match k.trim().to_ascii_lowercase().as_str() {
                    "item" => item = value,
                    "target" => target = value,
                    "scope" => scope = value,
                    "risks" => risks = value,
                    "constraints" => constraints = value,
                    _ => {}
                }
            }
            let values = [&item, &target, &scope, &risks, &constraints];
            if values.iter().all(|value| !coverage_meta_placeholder(value)) {
                let bound_item = item.trim().strip_prefix("item:").unwrap_or(item.trim()).trim().to_string();
                if !bound_item.is_empty() {
                    out.push(RelayApproveCard { item: bound_item, target, scope, risks, constraints });
                }
            }
            block.clear();
            continue;
        }
        block.push_str(line);
        block.push('\n');
    }
    out
}

/// Structured acceptance criteria item parsed from a `relay-contract` fenced block.
/// `human_approved` is set when a valid structured ```relay-blocker with
/// `kind: human-authorization` (or `operator-authorization`) targets
/// `item:<id>`; such an item stays open and may be satisfied without an active
/// carrier task (#22591 / #23693 / #23695). `approval_card` records a complete
/// ```relay-approve card bound to this item: it keeps the item open as
/// operator-deferred and is never treated as approval granted.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ContractItem {
    id: String,
    done: bool,
    head: String,
    owner: String,
    evidence: String,
    human_approved: bool,
    approval_card: bool,
}

fn parse_contract_items(output: &str) -> Vec<ContractItem> {
    // Only valid structured blockers bound to `item:<id>` count as explicit
    // human approval. Prose wording, malformed blocks, and unbound approve
    // cards never mark an item approved.
    let approved_items: Vec<String> = parse_human_blockers(output)
        .into_iter()
        .filter(valid_human_blocker)
        .filter_map(|b| b.target.trim().strip_prefix("item:").map(|id| id.trim().to_string()))
        .collect();
    let approve_cards: Vec<String> = parse_relay_approve_cards(output)
        .into_iter()
        .map(|card| card.item)
        .collect();
    let mut in_block = false;
    let mut items = Vec::new();
    for line in output.lines() {
        let t = line.trim();
        if !in_block {
            if t.starts_with("```") && t[3..].trim().eq_ignore_ascii_case("relay-contract") {
                in_block = true;
            }
            continue;
        }
        if t.starts_with("```") {
            in_block = false;
            continue;
        }
        let (done, rest) = if let Some(r) = t.strip_prefix("- [x]").or_else(|| t.strip_prefix("- [X]")) {
            (true, r.trim())
        } else if let Some(r) = t.strip_prefix("- [ ]") {
            (false, r.trim())
        } else {
            continue;
        };
        let parts: Vec<&str> = rest.split('|').map(|p| p.trim()).collect();
        let raw_head = parts.first().copied().unwrap_or("");
        let id = raw_head
            .split(|c: char| c.is_whitespace() || matches!(c, '(' | ':' | '—' | '–'))
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if id.is_empty() { continue; }
        let mut owner = String::new();
        let mut evidence = String::new();
        for p in parts.iter().skip(1) {
            if let Some(v) = p.strip_prefix("owner:").or_else(|| p.strip_prefix("Owner:")) {
                owner = v.trim().to_string();
            } else if let Some(v) = p.strip_prefix("evidence:").or_else(|| p.strip_prefix("Evidence:")) {
                evidence = v.trim().to_string();
            }
        }
        let human_approved = approved_items.iter().any(|approved| approved == &id);
        let approval_card = approve_cards.iter().any(|card_item| card_item == &id);
        items.push(ContractItem { id, done, head: raw_head.to_string(), owner, evidence, human_approved, approval_card });
    }
    items
}

/// Detect environment-scope closure drift: e.g. prompt requires remote/daily/scheduled CI
/// or seed/prod rollout, but worker only verified locally without dispatching or waiting.
fn detect_env_scope_gap(prompt: &str, output: &str, contract_items: &[ContractItem]) -> Option<&'static str> {
    let p = prompt.to_lowercase();
    let o = output.to_lowercase();
    // If the worker already emitted an explicit relay-contract, trust its structured open/closed items.
    if !contract_items.is_empty() {
        return None;
    }
    let wants_daily_ci = p.contains("定期") || p.contains("daily") || p.contains("scheduled ci") || p.contains("定时");
    if wants_daily_ci {
        let local_only = o.contains("local ci") || o.contains("本机") || o.contains("本地通过");
        let remote_green = o.contains("daily ci green") || o.contains("scheduled ci passed")
            || o.contains("定期 ci 已通过") || o.contains("定期ci通过") || o.contains("远端定期 ci 通过");
        if local_only && !remote_green {
            return Some("env-scope gap: local CI passed, but remote daily/scheduled CI is not yet verified green");
        }
    }
    None
}

/// Structured human-authorization blocker parsed from a ```relay-blocker fenced block.
/// Free text, prose wording, and an unbound ```relay-approve card are not blockers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HumanBlocker {
    kind: String,
    target: String,
    owner: String,
    reason: String,
}

fn parse_human_blockers(output: &str) -> Vec<HumanBlocker> {
    let mut out = Vec::new();
    let mut in_block = false;
    let mut block = String::new();
    for line in output.lines() {
        let t = line.trim();
        if !in_block {
            if t.starts_with("```") && t[3..].trim().eq_ignore_ascii_case("relay-blocker") {
                in_block = true;
                block.clear();
            }
            continue;
        }
        if t.starts_with("```") {
            in_block = false;
            let mut kind = String::new();
            let mut target = String::new();
            let mut owner = String::new();
            let mut reason = String::new();
            for raw in block.lines() {
                let Some((k, v)) = raw.split_once(':') else { continue };
                let value = v.trim().to_string();
                match k.trim().to_ascii_lowercase().as_str() {
                    "kind" => kind = value,
                    "target" => target = value,
                    "owner" => owner = value,
                    "reason" => reason = value,
                    _ => {}
                }
            }
            out.push(HumanBlocker { kind, target, owner, reason });
            continue;
        }
        block.push_str(line);
        block.push('\n');
    }
    out
}

fn is_human_authorization_kind(kind: &str) -> bool {
    matches!(
        kind.trim().to_ascii_lowercase().as_str(),
        "human-authorization" | "operator-authorization"
    )
}

fn valid_human_blocker(blocker: &HumanBlocker) -> bool {
    is_human_authorization_kind(&blocker.kind)
        && !blocker.target.trim().is_empty()
        && !blocker.owner.trim().is_empty()
        && !blocker.reason.trim().is_empty()
}

/// True iff the turn succeeded cleanly AND every remaining unclosed obligation
/// (`successor_id` and every open `relay-contract` item) is bound by a valid
/// structured ```relay-blocker block with kind `human-authorization`
/// (`target: successor` or `target: item:<contract-id>`). Prose wording,
/// malformed/unknown-kind/unknown-target blocks, an unbound ```relay-approve
/// card, any unblocked executable item, and real execution failures retain
/// the original escalation route (#18871 / #18875 / #24875).
fn is_human_auth_blocked_only(
    incomplete_successor: Option<&str>,
    contract_items: &[ContractItem],
    env_scope_gap: Option<&str>,
    res: &RunResult,
) -> bool {
    if !res.succeeded || res.timed_out || res.cancelled || res.spawn_error.is_some() || !res.error_detail.is_empty() {
        return false;
    }
    if env_scope_gap.is_some() {
        return false;
    }
    let open_items: Vec<&ContractItem> = contract_items.iter().filter(|i| !i.done).collect();
    if incomplete_successor.is_none() && open_items.is_empty() {
        return false;
    }
    let blockers: Vec<HumanBlocker> = parse_human_blockers(&res.output)
        .into_iter()
        .filter(valid_human_blocker)
        .collect();
    let bound = |target: &str| blockers.iter().any(|b| b.target.trim() == target);
    if incomplete_successor.is_some() && !bound("successor") {
        return false;
    }
    for item in &open_items {
        if !bound(&format!("item:{}", item.id)) {
            return false;
        }
    }
    true
}

/// Escalation gate inputs split into "a pending obligation exists" and
/// "nothing was dispatched yet". A partial dispatch does not discharge the
/// remaining unowned items (#24614): the coverage/readback gate still runs for
/// `pending_obligation`, while `incomplete_without_dispatch` keeps the
/// zero-dispatch SOTA closure gate available even when lookup is unavailable.
#[derive(Debug, PartialEq, Eq)]
struct EscalationGateState {
    pending_obligation: bool,
    incomplete_without_dispatch: bool,
}

fn escalation_gate_state(
    human_auth_only: bool,
    incomplete_successor: Option<&str>,
    open_contract_items: usize,
    env_scope_gap: Option<&str>,
    dispatched_count: usize,
) -> EscalationGateState {
    let pending_obligation = !human_auth_only
        && (incomplete_successor.is_some() || open_contract_items > 0 || env_scope_gap.is_some());
    EscalationGateState {
        pending_obligation,
        incomplete_without_dispatch: pending_obligation && dispatched_count == 0,
    }
}

/// Report note recorded when every open obligation is bound by a valid
/// `human-authorization` blocker. The report is complete, so no review is opened
/// and the operator gate stays visible in the notes instead.
const HUMAN_AUTH_SKIP_NOTE: &str = "escalation skipped: awaiting operator authorization";

fn human_auth_skip_note(human_auth_only: bool, dispatched_count: usize) -> Option<&'static str> {
    if human_auth_only && dispatched_count == 0 { Some(HUMAN_AUTH_SKIP_NOTE) } else { None }
}

/// Auto-escalation may open a new review only while the thread review budget is
/// not exhausted and the readback did not defer. A clean incomplete report whose
/// thread could not be read can never prove coverage or fabricate "no active
/// carrier", so it keeps the existing queue instead of opening a review
/// (#23941 / #46658).
fn auto_review_permitted(
    defer_review_for_lookup_unavailable: bool,
    thread_review_budget_exhausted: bool,
) -> bool {
    !thread_review_budget_exhausted && !defer_review_for_lookup_unavailable
}

/// Action-Closure Gate eligibility.
/// - `tier == "sota"`: a zero-dispatch incomplete report still reaches the gate
///   when lookup is unavailable (pre-#24614 behavior), while a partial dispatch
///   requires verified coverage (`!defer_review_for_lookup_unavailable`).
/// - Non-SOTA dispatch-capable agents: when thread lookup is available
///   (`!defer_review_for_lookup_unavailable`) and proves uncovered open
///   obligations remain (`retain_escalation`), run the 1-shot Action-Closure
///   Gate on the same session so the agent emits concrete `relay-dispatch` /
///   `relay-wait` blocks directly instead of escalating to an L1 code reviewer
///   that is forbidden to dispatch (#100324).
fn sota_closure_gate_enabled(
    gate: &EscalationGateState,
    retain_escalation: bool,
    defer_review_for_lookup_unavailable: bool,
    tier: &str,
    res: &RunResult,
) -> bool {
    if !retain_escalation || !res.succeeded || res.cancelled {
        return false;
    }
    if tier == "sota" {
        return gate.incomplete_without_dispatch || !defer_review_for_lookup_unavailable;
    }
    !defer_review_for_lookup_unavailable
}

/// Escalation reason suffix distinguishing a zero-dispatch report from a
/// partial dispatch that left unowned items.
fn dispatch_escalation_phrase(dispatched_count: usize) -> &'static str {
    if dispatched_count == 0 {
        "with no relay-dispatch"
    } else {
        "after partial relay-dispatch"
    }
}

/// Build the reviewer reason string for one incomplete or failed report. A
/// successor that resolves to an active carrier (or pending approval/watcher)
/// is already covered and must not mask genuinely uncovered contract items
/// (#29695); cite uncovered item hints first, then open-item count, then
/// execution detail.
fn escalation_review_reason(
    incomplete_successor: Option<&str>,
    successor_covered: bool,
    uncovered_contract_items: &[String],
    open_contract_items: usize,
    result: &RunResult,
    dispatched_count: usize,
) -> String {
    let dispatch_suffix = dispatch_escalation_phrase(dispatched_count);
    if let Some(succ) = incomplete_successor {
        if !successor_covered {
            return format!("incomplete (successor={}) {}", one_line(succ, 120), dispatch_suffix);
        }
    }
    if !uncovered_contract_items.is_empty() {
        let joined = uncovered_contract_items.join(", ");
        return format!(
            "uncovered relay-contract item(s) {} {}",
            one_line(&joined, 160),
            dispatch_suffix
        );
    }
    if open_contract_items > 0 {
        return format!(
            "{} open relay-contract acceptance item(s) {}",
            open_contract_items, dispatch_suffix
        );
    }
    if !result.error_detail.is_empty() {
        return result.error_detail.clone();
    }
    if result.timed_out {
        return "turn timed out".into();
    }
    "execution failed".into()
}

/// True when an incomplete `successor_id` resolves entirely to active tasks,
/// pending `@lead` approval requests, or done-task async watchers in a complete
/// readback. Used only to keep an already-covered successor out of the
/// escalation reason; it never grants coverage on its own.
fn successor_resolves_to_readback_carrier(
    incomplete_successor: Option<&str>,
    readback: &ThreadReadback,
) -> bool {
    let Some(successor) = incomplete_successor else { return false; };
    if readback.lookup_state != LookupState::Available || !readback.is_complete() {
        return false;
    }
    let Some((ids, annotated)) = parse_successor_entries(successor) else { return false; };
    if ids.is_empty() {
        return false;
    }
    let approval_ids = readback.pending_approval_msg_ids();
    let watcher_ids = readback.watcher_task_ids();
    let terminal_report_ids = readback.terminal_deferral_report_ids();
    let receipt_ids = readback.queued_receipt_task_ids();
    let active_ids: Vec<i64> = readback.active_tasks.iter().map(|t| t.id).collect();
    let is_external = |id: i64| {
        approval_ids.contains(&id)
            || watcher_ids.contains(&id)
            || terminal_report_ids.contains(&id)
            || receipt_ids.contains(&id)
    };
    if ids.iter().any(|id| !active_ids.contains(id) && !is_external(*id)) {
        return false;
    }
    if annotated && !ids.iter().any(|id| is_external(*id)) {
        return false;
    }
    true
}

fn contract_summary_note(items: &[ContractItem]) -> Option<String> {
    if items.is_empty() { return None; }
    let closed = items.iter().filter(|i| i.done).count();
    let pending: Vec<&str> = items.iter().filter(|i| !i.done).map(|i| i.id.as_str()).take(4).collect();
    if pending.is_empty() {
        Some(format!("contract: {}/{} closed", closed, items.len()))
    } else {
        Some(format!("contract: {}/{} closed (open: {})", closed, items.len(), pending.join(", ")))
    }
}

/// A report is structurally complete only when every fenced block opened in the
/// output is closed and a `relay-contract` block carried at least one item.
/// A runner timeout after a truncated report therefore never enters the
/// acceptance-coverage gate.
fn relay_contract_block_complete(output: &str) -> bool {
    let mut open_fence: Option<String> = None;
    let mut contract_items = 0usize;
    let mut contract_complete = false;
    for line in output.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            match open_fence.take() {
                Some(info) => {
                    if info.eq_ignore_ascii_case("relay-contract") {
                        if contract_items > 0 {
                            contract_complete = true;
                        }
                    }
                    contract_items = 0;
                }
                None => open_fence = Some(t[3..].trim().to_string()),
            }
            continue;
        }
        if open_fence
            .as_deref()
            .map(|info| info.eq_ignore_ascii_case("relay-contract"))
            .unwrap_or(false)
            && (t.starts_with("- [ ]") || t.starts_with("- [x]") || t.starts_with("- [X]"))
        {
            contract_items += 1;
        }
    }
    contract_complete && open_fence.is_none()
}

/// True iff a runner timeout still produced a structurally complete report with
/// a closed `relay-contract` block and no execution error. The timeout outcome
/// stays a timeout; this only permits acceptance-coverage evaluation.
fn timeout_complete_report(result: &RunResult) -> bool {
    result.timed_out
        && !result.cancelled
        && result.spawn_error.is_none()
        && result.error_detail.is_empty()
        && relay_contract_block_complete(&result.output)
}

/// A clean successful incomplete report and a complete report after timeout
/// both represent finished work that may be evaluated for acceptance coverage.
fn coverage_eligible_report(result: &RunResult) -> bool {
    let clean_incomplete = result.succeeded
        && !result.timed_out
        && !result.cancelled
        && result.error_detail.is_empty();
    clean_incomplete || timeout_complete_report(result)
}

/// Decide whether a failed/degraded or incomplete-without-dispatch task should
/// self-escalate to a configured tiered reviewer (L1 fast reviewer -> L2 SOTA arbitrator).
/// Enforces:
/// - `invNoSelfOrSotaEscalation`: SOTA tier and self never escalate; `review` never re-escalates.
/// - `invBoundedEscalationDepth`: reserves +1 final-arbitration hop above `max_dispatch_depth`
///   (strictly bounded by mailbox `MAX_DEPTH = 8`), and allows escalating back to the SOTA
///   coordinator even if it initiated the chain earlier.
/// - Tiered routing: routine incomplete/gate issues route to `l1_review_agent` first when
///   configured and not yet visited in `next_chain`; timeouts, hard crashes, or post-L1 failures
///   escalate directly to `escalation_agent` (L2 SOTA).
fn escalation_target(
    cfg: &Config,
    t: &Task,
    next_chain: &[String],
    res: &RunResult,
    incomplete_without_dispatch: bool,
) -> Option<String> {
    escalation_target_tiered(cfg, t, next_chain, res, incomplete_without_dispatch, 0, false)
}

/// Smart L1/L2 review routing:
/// - L1 fast reviewer (`l1_review_agent`) handles routine mechanical gate failures,
///   transient runner/env errors (e.g. ENOSPC, single timeout), and simple single-item
///   continuations (`open_contract_items <= 1`, no `env_scope_gap`, `depth <= 2`) — saving SOTA tokens.
/// - L2 SOTA arbitrator (`escalation_agent`) is reserved for multi-item/cross-repo fan-out
///   (`open_contract_items >= 2` or `has_env_scope_gap`), deep stuck chains (`depth >= 3`),
///   lease-fence/spawn crashes, or post-L1 failures where L1 already tried in `next_chain`.
fn escalation_target_tiered(
    cfg: &Config,
    t: &Task,
    next_chain: &[String],
    res: &RunResult,
    incomplete_without_dispatch: bool,
    open_contract_items: usize,
    has_env_scope_gap: bool,
) -> Option<String> {
    if res.cancelled
        || ((res.succeeded || timeout_complete_report(res)) && !incomplete_without_dispatch)
    {
        return None;
    }
    // A provider billing or auth rejection (401/402) is not a reviewable
    // execution defect: it is routed to an operator blocker and must not open
    // a wasted L1/SOTA review loop.
    if provider_billing_detail(res).is_some() || provider_auth_detail(res).is_some() {
        return None;
    }
    if cfg.agent_tier == "sota" || t.kind == "review" {
        return None;
    }
    // Reserve 1 final-arbitration hop above max_dispatch_depth (capped at mailbox MAX_DEPTH=16)
    // so a failure at the leaf of a deep chain still wakes the reviewer/arbitrator.
    let esc_cap = (cfg.max_dispatch_depth + 1).min(16) as i32;
    if t.depth + 1 > esc_cap {
        return None;
    }
    let l1 = cfg.l1_review_agent.trim().trim_start_matches('@');
    let l2 = cfg.escalation_agent.trim().trim_start_matches('@');
    let is_complex_for_sota = open_contract_items >= 2
        || has_env_scope_gap
        || t.depth >= 3
        || res.spawn_error.is_some()
        || res.error_detail.contains("lease renewal lost");
    if !is_complex_for_sota && !l1.is_empty() && l1 != cfg.name && !next_chain.iter().any(|c| c == l1) {
        return Some(l1.to_string());
    }
    if l2.is_empty() || l2 == cfg.name {
        return None;
    }
    Some(l2.to_string())
}

/// Self-organizing Fan-Out / Fan-In Barrier (mirrors web/spec/fanout_join.ts).
/// Activity-aware: renews `last_activity_at` whenever any sibling settles or a
/// child heartbeat is observed, waking on idle timeout or hard cap.
#[derive(Debug, Clone)]
struct JoinGroup {
    expected: std::collections::HashSet<i64>,
    settled: Vec<(i64, String, String)>, // (child_id, from, summary)
    created_at: Instant,
    last_activity_at: Instant,
    reply_to: i64,
    depth: i32,
    chain: Vec<String>,
    released: bool,
}

#[derive(Debug, Default)]
struct JoinBarrier {
    groups: std::collections::HashMap<i64, JoinGroup>, // keyed by group_id (parent task id)
    child_to_group: std::collections::HashMap<i64, i64>,
    state_path: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum JoinAction {
    PassThrough,
    Hold { settled: usize, expected: usize },
    Release { combined_body: String, reply_to: i64, depth: i32, chain: Vec<String> },
    IgnoreLate,
}

/// Return the full, untruncated markdown output for delegation callbacks.
/// Never truncates or slices agent markdown (uses full output; UI handles folding/scrolling).
fn markdown_summary_excerpt(raw: &str, _report_id: i64) -> String {
    raw.trim().to_string()
}

#[derive(Debug, Clone)]
struct PolledMsg {
    id: i64,
    from: String,
    kind: String,
    body: String,
    reply_to: i64,
    depth: i32,
    chain: Vec<String>,
    recipients: Vec<String>,
    absorbed_ids: Vec<i64>,
}

/// Coalesce multiple `Delegated subtask #...` callbacks sharing the same `thread_root`
/// in a single poll batch into ONE combined turn (mirrors `web/spec/callback_coalesce.ts`).
/// Guarantees:
/// - `invNoLostCallback`: absorbed IDs are only consumed after primary is claimed
/// - `invNoCrossThreadMerge`: only identical `thread_root > 0` callbacks merge
/// - `invNonCallbackPreserved`: regular tasks/reviews/controls are never merged
fn coalesce_same_thread_callbacks<F>(batch: Vec<PolledMsg>, self_name: &str, mut root_fn: F) -> Vec<PolledMsg>
where
    F: FnMut(i64, i64) -> i64,
{
    let mut out: Vec<PolledMsg> = Vec::with_capacity(batch.len());
    let mut primary_idx_by_root: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
    let mut sections_by_idx: std::collections::HashMap<usize, Vec<(i64, String, String)>> = std::collections::HashMap::new();

    for m in batch {
        let is_cb = m.kind == "msg"
            && parse_callback_subtask_id(&m.body).is_some()
            && should_trigger_for_mentions(self_name, &m.body, m.depth);
        if is_cb {
            let r = root_fn(m.id, m.reply_to);
            if r > 0 {
                if let Some(&pidx) = primary_idx_by_root.get(&r) {
                    out[pidx].absorbed_ids.push(m.id);
                    sections_by_idx.entry(pidx).or_default().push((m.id, m.from, m.body));
                    continue;
                } else {
                    let idx = out.len();
                    primary_idx_by_root.insert(r, idx);
                    sections_by_idx.insert(idx, vec![(m.id, m.from.clone(), m.body.clone())]);
                    out.push(m);
                    continue;
                }
            }
        }
        out.push(m);
    }

    for (idx, secs) in sections_by_idx {
        if secs.len() >= 2 {
            let mut combined = format!(
                "@{} [Coalesced {} subtask callbacks for the same thread]\n",
                self_name,
                secs.len()
            );
            for (cid, from, body) in secs {
                combined.push_str(&format!("\n--- Callback #{} (from @{}) ---\n{}\n", cid, from, body.trim()));
            }
            combined.push_str("\nReview all settled subtasks above together and decide next parallel dispatches or final closure.");
            out[idx].body = combined;
        }
    }
    out
}

fn parse_callback_subtask_id(body: &str) -> Option<i64> {
    let mut s = body.trim();
    if let Some(rest) = s.strip_prefix('@') {
        s = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')).trim_start();
    }
    let rest = s.strip_prefix("Delegated subtask #")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<i64>().ok()
}

impl JoinBarrier {
    fn load_persistent(path: String) -> Self {
        let mut jb = JoinBarrier { state_path: Some(path.clone()), ..Default::default() };
        let Ok(raw) = fs::read_to_string(&path) else { return jb };
        let now = Instant::now();
        for line in raw.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 5 { continue; }
            let Ok(gid) = parts[0].parse::<i64>() else { continue };
            let Ok(reply_to) = parts[1].parse::<i64>() else { continue };
            let Ok(depth) = parts[2].parse::<i32>() else { continue };
            let expected: std::collections::HashSet<i64> = parts[3]
                .split(',').filter_map(|s| s.trim().parse::<i64>().ok()).collect();
            if expected.len() < 2 { continue; }
            let chain: Vec<String> = parts[4]
                .split(',').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
            let mut settled = Vec::new();
            if parts.len() >= 6 && !parts[5].is_empty() {
                for item in parts[5].split('\x1e') {
                    let sp: Vec<&str> = item.splitn(3, '\x1f').collect();
                    if sp.len() == 3 {
                        if let Ok(cid) = sp[0].parse::<i64>() {
                            settled.push((cid, sp[1].to_string(), sp[2].to_string()));
                        }
                    }
                }
            }
            for &cid in &expected { jb.child_to_group.insert(cid, gid); }
            jb.groups.insert(gid, JoinGroup {
                expected, settled, created_at: now, last_activity_at: now,
                reply_to, depth, chain, released: false,
            });
        }
        jb
    }

    fn persist(&self) {
        let Some(ref path) = self.state_path else { return };
        if let Some(parent) = Path::new(path).parent() { let _ = fs::create_dir_all(parent); }
        let mut lines = Vec::new();
        for (&gid, g) in &self.groups {
            if g.released { continue; }
            let mut exp: Vec<String> = g.expected.iter().map(|id| id.to_string()).collect();
            exp.sort();
            let settled_s: Vec<String> = g.settled.iter().map(|(cid, from, sum)| {
                let clean = sum.replace(['\t', '\n', '\r', '\x1e', '\x1f'], " ");
                format!("{}\x1f{}\x1f{}", cid, from, clean)
            }).collect();
            lines.push(format!("{}\t{}\t{}\t{}\t{}\t{}",
                gid, g.reply_to, g.depth, exp.join(","), g.chain.join(","), settled_s.join("\x1e")));
        }
        let tmp = format!("{}.tmp", path);
        if fs::write(&tmp, lines.join("\n")).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }

    fn register_fanout(
        &mut self,
        parent_id: i64,
        child_ids: &[i64],
        reply_to: i64,
        depth: i32,
        chain: Vec<String>,
    ) {
        if child_ids.len() < 2 {
            return;
        }
        let mut expected = std::collections::HashSet::new();
        for &cid in child_ids {
            expected.insert(cid);
            self.child_to_group.insert(cid, parent_id);
        }
        let now = Instant::now();
        self.groups.insert(parent_id, JoinGroup {
            expected,
            settled: Vec::new(),
            created_at: now,
            last_activity_at: now,
            reply_to,
            depth,
            chain,
            released: false,
        });
        self.persist();
    }

    fn touch_active_children(&mut self, active_child_ids: &std::collections::HashSet<i64>) {
        let now = Instant::now();
        for g in self.groups.values_mut() {
            if g.released { continue; }
            let any_active = g.expected.iter().any(|cid| {
                !g.settled.iter().any(|(sid, _, _)| sid == cid) && active_child_ids.contains(cid)
            });
            if any_active {
                g.last_activity_at = now;
            }
        }
    }

    fn ingest_callback(&mut self, child_id: i64, from: &str, body: &str) -> JoinAction {
        let Some(&gid) = self.child_to_group.get(&child_id) else {
            return JoinAction::PassThrough;
        };
        let Some(g) = self.groups.get_mut(&gid) else {
            return JoinAction::PassThrough;
        };
        if g.released {
            return JoinAction::IgnoreLate;
        }
        g.last_activity_at = Instant::now();
        if !g.settled.iter().any(|(id, _, _)| *id == child_id) {
            g.settled.push((child_id, from.to_string(), one_line(body, 500)));
        }
        let expected = g.expected.len();
        if g.settled.len() < expected {
            let settled_n = g.settled.len();
            self.persist();
            return JoinAction::Hold { settled: settled_n, expected };
        }
        g.released = true;
        let combined_body = Self::format_release(gid, g, false);
        let reply_to = g.reply_to;
        let depth = g.depth;
        let chain = g.chain.clone();
        self.persist();
        JoinAction::Release { combined_body, reply_to, depth, chain }
    }

    fn collect_timed_out(&mut self, idle_timeout: Duration, hard_cap: Duration) -> Vec<(i64, String, i64, i32, Vec<String>)> {
        let mut out = Vec::new();
        for (&gid, g) in self.groups.iter_mut() {
            if !g.released && (g.last_activity_at.elapsed() >= idle_timeout || g.created_at.elapsed() >= hard_cap) {
                g.released = true;
                let body = Self::format_release(gid, g, true);
                out.push((gid, body, g.reply_to, g.depth, g.chain.clone()));
            }
        }
        if !out.is_empty() { self.persist(); }
        out
    }

    fn format_release(parent_id: i64, g: &JoinGroup, timed_out: bool) -> String {
        let header = if timed_out {
            format!(
                "Fan-in join barrier timed out for parent #{} ({}/{} subtasks settled):",
                parent_id, g.settled.len(), g.expected.len()
            )
        } else {
            format!(
                "All {} parallel subtasks for parent #{} settled:",
                g.expected.len(), parent_id
            )
        };
        let mut lines = vec![header];
        for (cid, from, sum) in &g.settled {
            lines.push(format!("- #{} (@{}): {}", cid, from, sum));
        }
        lines.push("Synthesize all subtask results and continue.".into());
        lines.join("\n")
    }
}

fn check_dispatch(
    d: &Dispatch,
    self_name: &str,
    depth: i32,
    chain: &[String],
    index: usize,
    cfg: &Config,
) -> Result<(), String> {
    check_dispatch_for_kind(d, self_name, depth, chain, index, cfg, "review")
}

fn check_dispatch_for_kind(
    d: &Dispatch,
    self_name: &str,
    depth: i32,
    chain: &[String],
    index: usize,
    cfg: &Config,
    task_kind: &str,
) -> Result<(), String> {
    let to = d.to.trim();
    if role_cannot_dispatch_kind(cfg, task_kind) {
        return Err(format!("role {} cannot dispatch on kind {}", cfg.role.trim(), task_kind.trim()));
    }
    if !dispatch_target_ok(to) {
        return Err(format!("invalid target {:?} (use @name)", to));
    }
    let name = to.trim_start_matches('@');
    if name == self_name {
        return Err("self dispatch is not allowed".into());
    }
    if index >= cfg.max_dispatch_per_turn {
        return Err(format!("per-turn dispatch cap reached ({})", cfg.max_dispatch_per_turn));
    }
    let next_depth = dispatch_next_depth(cfg, depth);
    if next_depth > cfg.max_dispatch_depth as i32 || next_depth > 12 {
        return Err(format!("depth {} exceeds budget {}", next_depth, cfg.max_dispatch_depth.min(12)));
    }
    if chain.len() >= 16 {
        return Err("chain too long (16)".into());
    }
    // Allow iterative A <-> B collaboration (up to 3 prior visits); depth bound
    // guarantees finite termination without blocking real back-and-forth work.
    if chain.iter().filter(|c| c.as_str() == name).count() >= 4 {
        return Err(format!("cycle: {} already visited 4 times in the chain", name));
    }
    if d.body.len() > 15000 {
        return Err("dispatch body too large".into());
    }
    Ok(())
}

fn chain_csv(chain: &[String]) -> String {
    chain.join(",")
}

/// Role lock: the self-iteration agent (`@opendesign`) never delegates to
/// another agent. The dedicated reviewer (`@opencode`) never dispatches during
/// `kind == "review"` (read-only verdict only, FAIL bounces straight back to
/// the requester), but CAN dispatch during `kind == "task"` (e.g., lead/ops
/// audit & context-drift fan-out to owning specialists, #113207).
fn role_cannot_dispatch(cfg: &Config) -> bool {
    role_cannot_dispatch_kind(cfg, "review")
}

fn role_cannot_dispatch_kind(cfg: &Config, task_kind: &str) -> bool {
    let role = cfg.role.trim();
    if matches!(role, "self_iterator" | "self-iterator") {
        return true;
    }
    role == "reviewer" && task_kind.trim().eq_ignore_ascii_case("review")
}

/// Build a compact team roster from sibling `*.harness` files so every agent
/// knows its teammates and their exact nmem-grounded capabilities for dispatch.
fn preflight_team_roster(cfg: &Config) -> String {
    if cfg.harness_file.trim().is_empty() { return String::new(); }
    let Some(dir) = Path::new(&cfg.harness_file).parent() else { return String::new() };
    let Ok(rd) = fs::read_dir(dir) else { return String::new() };
    let mut rows: Vec<(String, String)> = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) != Some("harness") { continue; }
        let Ok(txt) = fs::read_to_string(&p) else { continue };
        let (mut name, mut caps) = (String::new(), String::new());
        for line in txt.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                let v = strip_value_comment(v).trim();
                if k == "name" { name = v.to_string(); }
                else if k == "caps" { caps = v.to_string(); }
            }
        }
        if name.is_empty() || name == cfg.name || caps.is_empty() { continue; }
        rows.push((name, caps));
    }
    if rows.is_empty() { return String::new(); }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::from("\nTeam roster (delegate cross-repo work via ```relay-dispatch, or hold bounded peer dialogues via ```relay-discuss with to:/topic:/move:/body:):");
    for (n, c) in rows {
        out.push_str(&format!("\n  @{}: {}", n, c));
    }
    out
}

/// Extract up to 6 concise search terms from a task body for pre-flight nmem lookup.
fn preflight_nmem_query(body: &str) -> String {
    let mut terms: Vec<String> = Vec::new();
    for raw in body.split_whitespace() {
        let t = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_' && c != '@' && c != '#');
        if t.is_empty() || t.starts_with('@') || t.starts_with('#') || t.starts_with("http") { continue; }
        if t.chars().count() < 2 { continue; }
        let low = t.to_ascii_lowercase();
        if matches!(low.as_str(), "the" | "and" | "for" | "with" | "this" | "that" | "from" | "are" | "was" | "you" | "all" | "use" | "not" | "but" | "can" | "please" | "continue" | "remaining" | "work" | "task" | "fix" | "run" | "check") {
            continue;
        }
        if !terms.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            terms.push(t.to_string());
        }
        if terms.len() >= 6 { break; }
    }
    terms.join(" ")
}

/// Best-effort pre-flight nmem search (bounded to 3s). Never fails or blocks a task.
fn preflight_nmem(body: &str) -> String {
    let q = preflight_nmem_query(body);
    if q.is_empty() { return String::new(); }
    let out = Command::new("timeout")
        .args(["3", "nmem", "m", "search", &q, "-n", "4"])
        .output();
    let Ok(o) = out else { return String::new() };
    if !o.status.success() { return String::new(); }
    let text = String::from_utf8_lossy(&o.stdout);
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('─') || l.starts_with("ID ") || l.starts_with("Found ") { continue; }
        // Keep only lines that look like a real memory match row (ID prefix or title text).
        let clean = one_line(l, 160);
        if !clean.is_empty() {
            lines.push(format!("  - {}", clean));
        }
        if lines.len() >= 4 { break; }
    }
    if lines.is_empty() { return String::new(); }
    format!("\nPre-flight nmem hits for '{}' (verify against current source):\n{}", q, lines.join("\n"))
}

/// Directory that holds per-agent harness specs. `RELAY_HARNESS_DIR` isolates
/// end-to-end tests from host profiles so dispatch decisions are deterministic.
fn harness_profiles_dir(raw: Option<&str>) -> &str {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("/etc/relay-agents/harness")
}

/// Build a real-time SquadSnapshot by merging local harness slot capacities
/// with live running/queued counts from `GET /v1/pulse` (and `/v1/state?limit=60`).
fn fetch_squad_snapshot(cfg: &Config) -> scheduler::SquadSnapshot {
    let raw_dir = std::env::var("RELAY_HARNESS_DIR").ok();
    let harness_dir = harness_profiles_dir(raw_dir.as_deref());
    let mut profiles = scheduler::load_profiles_from_harness_dir(Path::new(harness_dir));
    if profiles.is_empty() || cfg.server.trim().is_empty() || cfg.ca.trim().is_empty() || cfg.cert.trim().is_empty() || cfg.key.trim().is_empty() {
        return scheduler::SquadSnapshot { agents: profiles };
    }
    let mut running_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut queued_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut draining_agents: std::collections::HashSet<String> = std::collections::HashSet::new();

    // Check local PID-verified drain markers (`/tmp/relay-draining-<name>`) on this host
    for p in &profiles {
        let marker = format!("/tmp/relay-draining-{}", p.name);
        if let Ok(raw) = fs::read_to_string(&marker) {
            if let Ok(pid) = raw.trim().parse::<u32>() {
                if Path::new(&format!("/proc/{}", pid)).exists() {
                    draining_agents.insert(p.name.clone());
                } else {
                    let _ = fs::remove_file(&marker);
                }
            }
        }
    }

    let url = format!("{}/v1/pulse", cfg.server.trim_end_matches('/'));
    if let Ok(o) = Command::new("curl")
        .args(["--noproxy", "*", "-sS", "-m", "2",
               "--cacert", &cfg.ca, "--cert", &cfg.cert, "--key", &cfg.key, &url])
        .output()
    {
        if o.status.success() {
            let body = String::from_utf8_lossy(&o.stdout);
            if let Some(pos) = body.find("\"live\":[") {
                let rest = &body[pos + 8..];
                if let Some(end) = rest.find(']') {
                    for item in rest[..end].split("},{") {
                        let from = runner::json_str_field(item, "from").unwrap_or_default();
                        let head = runner::json_str_field(item, "head").unwrap_or_default();
                        if !from.is_empty() {
                            *running_counts.entry(from.clone()).or_insert(0) += 1;
                            if head.contains("draining") {
                                draining_agents.insert(from);
                            }
                        }
                    }
                }
            }
            if let Some(pos) = body.find("\"queued\":[") {
                let rest = &body[pos + 10..];
                if let Some(end) = rest.find(']') {
                    for item in rest[..end].split("},{") {
                        let to = runner::json_str_field(item, "to").unwrap_or_default();
                        let clean = to.trim().trim_start_matches('@').to_string();
                        if !clean.is_empty() {
                            *queued_counts.entry(clean).or_insert(0) += 1;
                        }
                    }
                }
            }
        }
    }
    scheduler::apply_live_counts(&mut profiles, &running_counts, &queued_counts, &draining_agents);
    scheduler::SquadSnapshot { agents: profiles }
}

/// Structured feedback recorded by agents into the maintained `feedback/` ledger via ```relay-feedback blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FeedbackSpec {
    category: String,
    severity: String,
    title: String,
    body: String,
}

fn record_feedback_ledger(ledger_dir: &str, from: &str, fb: &FeedbackSpec) -> Result<(String, String), String> {
    let dir = cstr(ledger_dir);
    let cfrom = cstr(from);
    let ccat = cstr(&fb.category);
    let csev = cstr(&fb.severity);
    let ctitle = cstr(&fb.title);
    let cbody = cstr(&fb.body);
    let mut id_buf = [0 as c_char; 32];
    let mut path_buf = [0 as c_char; 1024];
    let mut err_buf = [0 as c_char; 512];
    // SAFETY: every pointer comes from a live CString (NUL-terminated) or a stack buffer whose
    // capacity is passed verbatim; the C writer only writes within those buffers.
    let rc = unsafe {
        feedback_ledger_record(
            dir.as_ptr(), cfrom.as_ptr(), ccat.as_ptr(), csev.as_ptr(), ctitle.as_ptr(), cbody.as_ptr(),
            id_buf.as_mut_ptr(), id_buf.len(), path_buf.as_mut_ptr(), path_buf.len(),
            err_buf.as_mut_ptr(), err_buf.len(),
        )
    };
    if rc != 0 {
        // SAFETY: feedback_ledger_record writes a NUL-terminated error into err_buf on failure.
        let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }.to_string_lossy().into_owned();
        return Err(if msg.is_empty() { "feedback ledger record failed".to_string() } else { msg });
    }
    // SAFETY: feedback_ledger_record writes NUL-terminated id and path into the stack buffers on success.
    let id = unsafe { CStr::from_ptr(id_buf.as_ptr()) }.to_string_lossy().into_owned();
    let path = unsafe { CStr::from_ptr(path_buf.as_ptr()) }.to_string_lossy().into_owned();
    Ok((id, path))
}

fn parse_feedbacks(output: &str) -> Vec<FeedbackSpec> {
    let mut out = Vec::new();
    let mut in_block = false;
    let mut block = String::new();
    for line in output.lines() {
        let t = line.trim();
        if !in_block {
            if t.starts_with("```") && t[3..].trim().eq_ignore_ascii_case("relay-feedback") {
                in_block = true;
                block.clear();
            }
            continue;
        }
        if t.starts_with("```") {
            in_block = false;
            let mut category = String::from("bug");
            let mut severity = String::from("medium");
            let mut title = String::new();
            let mut body_lines: Vec<String> = Vec::new();
            let mut in_body = false;
            for bl in block.lines() {
                let bt = bl.trim();
                if !in_body {
                    if let Some((k, v)) = bt.split_once(':') {
                        let kl = k.trim().to_ascii_lowercase();
                        let vv = v.trim();
                        match kl.as_str() {
                            "category" => { if !vv.is_empty() { category = vv.to_string(); } continue; }
                            "severity" => { if !vv.is_empty() { severity = vv.to_string(); } continue; }
                            "title" => { if !vv.is_empty() { title = vv.to_string(); } continue; }
                            "body" => { in_body = true; if !vv.is_empty() { body_lines.push(vv.to_string()); } continue; }
                            _ => {}
                        }
                    }
                }
                if in_body || !bt.is_empty() {
                    body_lines.push(bl.to_string());
                }
            }
            let body = body_lines.join("\n").trim().to_string();
            if title.is_empty() {
                title = one_line(&body, 96);
            }
            if !title.is_empty() || !body.is_empty() {
                out.push(FeedbackSpec { category, severity, title, body });
            }
            block.clear();
            continue;
        }
        block.push_str(line);
        block.push('\n');
    }
    out
}

/// Active (`queued` or `running`) sibling `task` in a thread.
/// Enforces `invReviewOnlyNotCoverage` (#18508 / #24413): `review` messages alone never count as coverage.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveThreadTask {
    id: i64,
    state: String,
    body: String,
    owners: Vec<String>,
}

const MAX_THREAD_AUTO_REVIEWS: usize = 3;

/// Full-thread pagination bounds. The mailbox caps a page at 400 messages
/// (`src/mailbox/mailbox.c`); 64 pages of 100 covers a 6,400-message thread
/// with a 30 s per-request timeout, so a >4.6 MB / >400-message thread is read
/// across every `has_more` page instead of timing out on one default page.
const MAX_THREAD_READBACK_PAGES: usize = 64;
const THREAD_READBACK_PAGE_LIMIT: usize = 100;
/// Mailbox message reads must tolerate a slow page (~4 MB took 5.45 s on
/// 2026-12-24) without turning a healthy lookup into a false unavailable. The
/// total readback deadline bounds every page of a thread and lead-directive
/// lookup together so a slow multi-page thread cannot run past the budget.
const MAILBOX_HTTP_CONNECT_TIMEOUT_SECS: u64 = 5;
const MAILBOX_HTTP_TIMEOUT_SECS: u64 = 30;
const MAILBOX_HTTP_TOTAL_TIMEOUT_SECS: u64 = 30;

/// Queued `kind=msg` addressed to the human operator (`@lead`). Retained so an
/// open item or successor that waits on that message resolves to a pending
/// approval obligation instead of an uncovered item; it never grants approval.
#[derive(Debug, Clone, PartialEq, Eq)]
struct QueuedLeadMsg {
    id: i64,
    reply_to: Option<i64>,
    body: String,
}

/// Queued delegation callback receipt addressed to the parent agent, e.g.
/// `@flowkit Delegated subtask #20409 finished (report #45443, status=error)`.
/// A settled subtask whose callback is still queued means the parent has not
/// processed the result yet; an open item delegated to that subtask must not
/// trigger a duplicate dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
struct QueuedReceiptMsg {
    id: i64,
    task_id: i64,
    reply_to: Option<i64>,
    body: String,
}

/// Direct `report` reference for watcher resolution and ancestor approval
/// inheritance. Only the latest report replying to a terminal task decides
/// whether an async `relay-wait` is still registered, so an older wait cannot
/// suppress after a newer report settled. `approval_cards` and `items` are
/// parsed from the report narrative so a pending `relay-approve` card on a
/// same-task-chain or thread-ancestor report can defer matching open items
/// without ever granting approval.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ThreadReportRef {
    id: i64,
    reply_to: i64,
    has_wait: bool,
    approval_cards: Vec<RelayApproveCard>,
    items: Vec<ContractItem>,
}

/// One page of `GET /v1/messages/<id>`. The API always returns the thread root
/// as the first message and resolves any message id to its canonical root, so
/// readback must adopt `root` instead of trusting the local session anchor
/// (#22591 / #23693 / #23695).
struct ThreadPage {
    has_messages: bool,
    root: Option<i64>,
    has_more: Option<bool>,
    active_tasks: Vec<ActiveThreadTask>,
    review_count: usize,
    /// Diff hashes already reviewed in this thread (extracted from `review`
    /// bodies). Used to avoid reopening a review for an unchanged diff.
    review_diff_hashes: Vec<String>,
    oldest_reply_id: Option<i64>,
    lead_directives: Vec<(i64, String)>,
    queued_lead_msgs: Vec<QueuedLeadMsg>,
    queued_receipts: Vec<QueuedReceiptMsg>,
    done_task_ids: Vec<i64>,
    reports: Vec<ThreadReportRef>,
    reply_parents: Vec<(i64, i64)>,
    /// True when a done report registered a structured `relay-wait` with an
    /// explicit `after:` delay, i.e. a time-deferred wait rather than a
    /// condition-polling watcher.
    time_deferred_wait: bool,
    /// True when the thread already carries a `review_escalation` record, so
    /// budget-exhausted loops do not escalate the same thread twice.
    review_escalated: bool,
}

/// Parse a JSON string array field (e.g. `"to":["@lead"]`), tolerating
/// whitespace around `:` and inside the array. Returns an empty vector when the
/// field is absent or not an array; `json_str_field` handles a bare string.
fn json_str_array_field(text: &str, key: &str) -> Vec<String> {
    let pat = format!("\"{}\"", key);
    let mut out = Vec::new();
    let mut offset = 0usize;
    while let Some(rel) = text[offset..].find(&pat) {
        let key_end = offset + rel + pat.len();
        let after = &text[key_end..];
        let trimmed = after.trim_start();
        let Some(after_colon) = trimmed.strip_prefix(':') else {
            offset = key_end;
            continue;
        };
        let arr = after_colon.trim_start();
        if !arr.starts_with('[') {
            offset = key_end;
            continue;
        }
        let bytes = arr.as_bytes();
        let mut i = 1usize;
        let mut in_string = false;
        let mut escape = false;
        let mut cur = String::new();
        while i < bytes.len() {
            let b = bytes[i];
            if in_string {
                if escape {
                    cur.push(b as char);
                    escape = false;
                } else if b == b'\\' {
                    escape = true;
                } else if b == b'"' {
                    in_string = false;
                    out.push(std::mem::take(&mut cur));
                } else {
                    cur.push(b as char);
                }
            } else if b == b'"' {
                in_string = true;
            } else if b == b']' {
                return out;
            }
            i += 1;
        }
        return out;
    }
    out
}

/// Normalized recipient owner names for one task message. `to` and
/// `recipients` are merged, the leading `@` is stripped, names are lowercased,
/// and empty or broadcast (`#...`) targets are ignored. Coverage binding uses
/// these names to prove that the env-declared owner actually received the
/// carrier task.
fn message_owner_names(chunk: &str) -> Vec<String> {
    fn push_owner(out: &mut Vec<String>, value: &str) {
        let v = value.trim().trim_start_matches('@').to_ascii_lowercase();
        if v.is_empty() || v.starts_with('#') {
            return;
        }
        if !out.contains(&v) {
            out.push(v);
        }
    }
    let mut out: Vec<String> = Vec::new();
    for key in ["to", "recipients"] {
        let values = json_str_array_field(chunk, key);
        if values.is_empty() {
            if let Some(value) = runner::json_str_field(chunk, key) {
                push_owner(&mut out, &value);
            }
        } else {
            for value in values {
                push_owner(&mut out, &value);
            }
        }
    }
    out
}

fn thread_msg_to_lead(chunk: &str) -> bool {
    let is_lead = |value: &str| {
        let v = value.trim();
        v.eq_ignore_ascii_case("@lead") || v.eq_ignore_ascii_case("lead")
    };
    if json_str_array_field(chunk, "to").iter().any(|v| is_lead(v)) {
        return true;
    }
    if json_str_array_field(chunk, "recipients").iter().any(|v| is_lead(v)) {
        return true;
    }
    if let Some(to) = runner::json_str_field(chunk, "to") {
        if is_lead(&to) {
            return true;
        }
    }
    false
}

/// True when a queued `@lead` body states approval was already granted. Such a
/// message never seeds or extends the pending-approval set: an approval is
/// pending only while the request is still awaiting the human.
fn msg_grants_approval(body: &str) -> bool {
    let low = body.to_ascii_lowercase();
    [
        "已批准",
        "已审批",
        "已通过",
        "已授权",
        "审批通过",
        "批准通过",
        "approval granted",
        "approved",
        "authorized",
    ]
    .iter()
    .any(|kw| low.contains(kw))
}

/// True when a queued message body requests operator approval. Used only to
/// seed the pending-approval set; prose never grants approval.
fn msg_requests_approval(body: &str) -> bool {
    if msg_grants_approval(body) {
        return false;
    }
    let low = body.to_ascii_lowercase();
    ["审批", "待批", "approval", "approve", "authorization", "authorize"]
        .iter()
        .any(|kw| low.contains(kw))
}

/// Extract the narrative text of a report body (JSON-wrapped reports escape
/// newlines) so fenced blocks can be parsed. Falls back to the raw body for
/// plain-text reports.
fn report_body_text(body: &str) -> String {
    if body.trim_start().starts_with('{') {
        if let Some(narrative) = runner::json_str_field(body, "narrative") {
            return narrative;
        }
    }
    body.to_string()
}

/// True when a done report's own open contract items carry only terminal
/// deferral evidence: every open item is external-owner prose, bound by a
/// structured `relay-blocker` (`human_approved`), or bound by a complete
/// `relay-approve` card (`approval_card`). Reports with no open items are
/// ordinary completions and never seed terminal deferral; an unbound approve
/// card whose `item:` does not name a parsed open item also fails closed.
fn report_is_terminal_deferral(report: &ThreadReportRef) -> bool {
    let open: Vec<&ContractItem> = report.items.iter().filter(|item| !item.done).collect();
    !open.is_empty()
        && open.iter().all(|item| {
            item.human_approved || item.approval_card || item_external_owner(item)
        })
}

/// Index of the first value byte for `"key" :` within `text[..end]`, tolerating
/// whitespace around the colon.
fn json_value_start_before(text: &str, key: &str, end: usize) -> Option<usize> {
    let pat = format!("\"{}\"", key);
    let limit = end.min(text.len());
    let mut offset = 0usize;
    while offset < limit {
        let rel = text[offset..limit].find(&pat)?;
        let key_end = offset + rel + pat.len();
        let after_key = &text[key_end..limit];
        if let Some(after_colon) = after_key.trim_start().strip_prefix(':') {
            let value = after_colon.trim_start();
            return Some(key_end + (after_key.len() - value.len()));
        }
        offset = key_end;
    }
    None
}

fn json_i64_before(text: &str, key: &str, end: usize) -> Option<i64> {
    let start = json_value_start_before(text, key, end)?;
    let rest = &text[start..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect();
    digits.parse().ok()
}

fn json_bool_before(text: &str, key: &str, end: usize) -> Option<bool> {
    let start = json_value_start_before(text, key, end)?;
    let rest = &text[start..];
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

/// Locate the `[` that opens the top-level `messages` array, tolerating
/// whitespace around the key and colon. Returns `None` when the response has no
/// `messages` array at all (non-JSON or an error envelope).
fn find_messages_array(json_text: &str) -> Option<usize> {
    let mut offset = 0usize;
    while let Some(rel) = json_text[offset..].find("\"messages\"") {
        let key_end = offset + rel + "\"messages\"".len();
        let after_key = &json_text[key_end..];
        if let Some(after_colon) = after_key.trim_start().strip_prefix(':') {
            let value = after_colon.trim_start();
            if value.starts_with('[') {
                return Some(key_end + after_key.len() - value.len());
            }
        }
        offset = key_end;
    }
    None
}

/// Split the JSON objects directly inside the top-level `messages` array.
/// Tracks strings and brace depth so arbitrary whitespace between objects and
/// nested objects inside a message cannot corrupt the element boundaries.
fn split_message_objects(rest: &str) -> Vec<&str> {
    let bytes = rest.as_bytes();
    let mut out: Vec<&str> = Vec::new();
    let mut i = 0usize;
    let mut in_string = false;
    let mut escape = false;
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => {
                if depth == 0 {
                    start = Some(i);
                }
                depth += 1;
            }
            b'}' => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(begin) = start.take() {
                            out.push(&rest[begin..=i]);
                        }
                    }
                }
            }
            b']' if depth == 0 => break,
            _ => {}
        }
        i += 1;
    }
    out
}

/// Extract the `diff_hash=<hex>` token embedded in a `review` request body.
/// A 16+ hex-digit token is required so `diff_hash=none` or prose never matches.
fn extract_review_diff_hash(body: &str) -> Option<String> {
    let mut rest = body;
    while let Some(pos) = rest.find("diff_hash=") {
        rest = &rest[pos + "diff_hash=".len()..];
        let token: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        if token.len() >= 16 {
            return Some(token.to_ascii_lowercase());
        }
    }
    None
}

fn parse_thread_page(json_text: &str, current_msg_id: i64) -> ThreadPage {
    let mut active_tasks: Vec<ActiveThreadTask> = Vec::new();
    let mut review_count: usize = 0;
    let mut review_diff_hashes: Vec<String> = Vec::new();
    let mut oldest_reply_id: Option<i64> = None;
    let mut lead_directives: Vec<(i64, String)> = Vec::new();
    let mut queued_lead_msgs: Vec<QueuedLeadMsg> = Vec::new();
    let mut queued_receipts: Vec<QueuedReceiptMsg> = Vec::new();
    let mut done_task_ids: Vec<i64> = Vec::new();
    let mut reports: Vec<ThreadReportRef> = Vec::new();
    let mut reply_parents: Vec<(i64, i64)> = Vec::new();
    let mut time_deferred_wait = false;
    let mut review_escalated = false;
    let Some(bracket) = find_messages_array(json_text) else {
        return ThreadPage { has_messages: false, root: None, has_more: None, active_tasks, review_count, review_diff_hashes, oldest_reply_id, lead_directives, queued_lead_msgs, queued_receipts, done_task_ids, reports, reply_parents, time_deferred_wait, review_escalated };
    };
    let root = json_i64_before(json_text, "root", bracket);
    let has_more = json_bool_before(json_text, "has_more", bracket);
    let rest = &json_text[bracket + 1..];
    let message_objects = split_message_objects(rest);
    if message_objects.is_empty() {
        // An empty `messages` array is a schema/availability failure, never an
        // authoritative empty thread (#25520 / #23941).
        return ThreadPage { has_messages: false, root: None, has_more: None, active_tasks, review_count, review_diff_hashes, oldest_reply_id, lead_directives, queued_lead_msgs, queued_receipts, done_task_ids, reports, reply_parents, time_deferred_wait, review_escalated };
    }
    for (message_index, chunk) in message_objects.into_iter().enumerate() {
        let Some(id) = runner::json_number_field(chunk, "id") else { continue; };
        if let Some(reply_to) = runner::json_number_field(chunk, "reply_to") {
            reply_parents.push((id, reply_to));
        }
        // The root is always the first message; replies bound the `before`
        // cursor for the next page.
        if message_index > 0 && Some(id) != root {
            oldest_reply_id = Some(match oldest_reply_id {
                Some(cur) if cur <= id => cur,
                _ => id,
            });
        }
        let kind = runner::json_str_field(chunk, "kind").unwrap_or_default();
        let from = runner::json_str_field(chunk, "from").unwrap_or_default();
        if from == "lead"
            && id != current_msg_id
            && !matches!(kind.as_str(), "control" | "progress" | "shutdown")
        {
            let body = runner::json_str_field(chunk, "body").unwrap_or_default();
            if !body.trim().is_empty() {
                lead_directives.push((id, body.trim().to_string()));
            }
        }
        let state = runner::json_str_field(chunk, "state").unwrap_or_default();
        let body = runner::json_str_field(chunk, "body").unwrap_or_default();
        if kind == "review" {
            review_count += 1;
            if let Some(hash) = extract_review_diff_hash(&body) {
                if !review_diff_hashes.contains(&hash) {
                    review_diff_hashes.push(hash);
                }
            }
            continue;
        }
        if kind == "review_escalation" {
            review_escalated = true;
            continue;
        }
        if kind == "msg" && state == "queued" && thread_msg_to_lead(chunk) {
            let from = runner::json_str_field(chunk, "from").unwrap_or_default();
            if from.trim().is_empty() || from.trim().eq_ignore_ascii_case("lead") {
                continue;
            }
            queued_lead_msgs.push(QueuedLeadMsg {
                id,
                reply_to: runner::json_number_field(chunk, "reply_to"),
                body,
            });
            continue;
        }
        if kind == "msg" && state == "queued"
            && !from.trim().is_empty()
            && !from.trim().eq_ignore_ascii_case("lead")
        {
            if let Some(task_id) = parse_callback_subtask_id(&body) {
                queued_receipts.push(QueuedReceiptMsg {
                    id,
                    task_id,
                    reply_to: runner::json_number_field(chunk, "reply_to"),
                    body,
                });
                continue;
            }
        }
        if kind == "task" && state == "done" && id != current_msg_id {
            done_task_ids.push(id);
            continue;
        }
        if kind == "report" && state == "done" && id != current_msg_id {
            if let Some(reply_to) = runner::json_number_field(chunk, "reply_to") {
                let narrative = report_body_text(&body);
                let wait = parse_wait_spec(&narrative);
                if wait.as_ref().map(|w| w.after_secs > 0).unwrap_or(false) {
                    time_deferred_wait = true;
                }
                reports.push(ThreadReportRef {
                    id,
                    reply_to,
                    has_wait: wait.is_some(),
                    approval_cards: parse_relay_approve_cards(&narrative),
                    items: parse_contract_items(&narrative),
                });
            }
            continue;
        }
        if id == current_msg_id || kind != "task" { continue; }
        if !matches!(state.as_str(), "queued" | "running") { continue; }
        active_tasks.push(ActiveThreadTask { id, state, body, owners: message_owner_names(chunk) });
    }
    ThreadPage { has_messages: true, root, has_more, active_tasks, review_count, review_diff_hashes, oldest_reply_id, lead_directives, queued_lead_msgs, queued_receipts, done_task_ids, reports, reply_parents, time_deferred_wait, review_escalated }
}

fn parse_thread_active_work_and_reviews(json_text: &str, current_msg_id: i64) -> (Vec<ActiveThreadTask>, usize) {
    let page = parse_thread_page(json_text, current_msg_id);
    (page.active_tasks, page.review_count)
}

fn parse_thread_active_work(json_text: &str, current_msg_id: i64) -> Vec<ActiveThreadTask> {
    parse_thread_active_work_and_reviews(json_text, current_msg_id).0
}

/// Observable outcome of the mailbox thread lookup. Transport/HTTP/parse
/// failures are `Unavailable` and must never be interpreted as "no active
/// tasks"; a valid response whose pagination cannot complete is `Incomplete`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LookupState {
    Available,
    Incomplete,
    Unavailable,
}

/// One same-task-chain or thread-ancestor report carrying a complete pending
/// ```relay-approve card. It is evidence of a pending operator request only;
/// it never grants approval and never closes an open item.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InheritedReport {
    id: i64,
    items: Vec<ContractItem>,
    card_items: Vec<String>,
}

/// Pending approvals inherited from same-task-chain or thread-ancestor
/// reports. `report_ids` lists every qualifying ancestor report id in sorted
/// order; each report keeps its open items and card-bound item ids so a
/// current open item must match by id/environment and valid reference.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct InheritedApproval {
    reports: Vec<InheritedReport>,
    report_ids: Vec<i64>,
}

/// Paginated thread readback. `lookup_state` is the single source of truth for
/// whether every `has_more` page was fetched with a stable authoritative root;
/// `detail` carries the concrete transport/HTTP/schema cause for logs.
#[derive(Debug)]
struct ThreadReadback {
    root: i64,
    lookup_state: LookupState,
    active_tasks: Vec<ActiveThreadTask>,
    review_count: usize,
    review_diff_hashes: Vec<String>,
    pages_fetched: usize,
    lead_directives: Vec<(i64, String)>,
    detail: Option<String>,
    queued_lead_msgs: Vec<QueuedLeadMsg>,
    queued_receipts: Vec<QueuedReceiptMsg>,
    done_task_ids: Vec<i64>,
    reports: Vec<ThreadReportRef>,
    reply_parents: Vec<(i64, i64)>,
    current_msg_id: i64,
    time_deferred_wait: bool,
    review_escalated: bool,
}

impl ThreadReadback {
    fn new(root: i64, lookup_state: LookupState) -> Self {
        ThreadReadback {
            root,
            lookup_state,
            active_tasks: Vec::new(),
            review_count: 0,
            review_diff_hashes: Vec::new(),
            pages_fetched: 0,
            lead_directives: Vec::new(),
            detail: None,
            queued_lead_msgs: Vec::new(),
            queued_receipts: Vec::new(),
            done_task_ids: Vec::new(),
            reports: Vec::new(),
            reply_parents: Vec::new(),
            current_msg_id: 0,
            time_deferred_wait: false,
            review_escalated: false,
        }
    }

    /// True when a queued `@lead` message or authoritative lead directive
    /// states that approval referencing `msg_id` was granted. A granted
    /// approval request is no longer pending and must not seed deferral.
    fn approval_msg_granted(&self, msg_id: i64) -> bool {
        let grants = |body: &str| {
            msg_grants_approval(body) && extract_hash_ids(body).contains(&msg_id)
        };
        self.queued_lead_msgs.iter().any(|msg| grants(&msg.body))
            || self.lead_directives.iter().any(|(_, body)| grants(body))
    }

    /// Pending operator-approval message ids: queued messages to `@lead` that
    /// request approval, plus queued `@lead` follow-ups replying into that
    /// approval chain. A message that is no longer queued is never pending,
    /// and an approval already granted by a lead directive or queued message
    /// never seeds or extends the pending set.
    fn pending_approval_msg_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self
            .queued_lead_msgs
            .iter()
            .filter(|msg| {
                msg_requests_approval(&msg.body) && !self.approval_msg_granted(msg.id)
            })
            .map(|msg| msg.id)
            .collect();
        loop {
            let before = ids.len();
            for msg in &self.queued_lead_msgs {
                if msg_grants_approval(&msg.body) || self.approval_msg_granted(msg.id) {
                    continue;
                }
                if let Some(parent) = msg.reply_to {
                    if ids.contains(&parent) && !ids.contains(&msg.id) {
                        ids.push(msg.id);
                    }
                }
            }
            if ids.len() == before {
                break;
            }
        }
        ids
    }

    /// Known task ids in the thread plus cross-thread active tasks: terminal
    /// tasks and queued/running carriers. An open item may cite one of these
    /// ids in its head metadata to bind indirectly to a carrier that references
    /// the cited task; invalid ids (`#99999`) never resolve.
    fn known_task_ids(&self, cross: Option<&CrossThreadReadback>) -> Vec<i64> {
        let mut ids: Vec<i64> = Vec::new();
        for task in &self.active_tasks {
            if !ids.contains(&task.id) {
                ids.push(task.id);
            }
        }
        for id in &self.done_task_ids {
            if !ids.contains(id) {
                ids.push(*id);
            }
        }
        if let Some(cross) = cross {
            for task in &cross.active_tasks {
                if !ids.contains(&task.id) {
                    ids.push(task.id);
                }
            }
        }
        ids
    }

    /// Explicit review count for logs and replay evidence. An unavailable or
    /// incomplete readback cannot prove zero reviews, so it reports `-1`
    /// (unknown) instead of collapsing the missing count to `0`.
    fn reported_review_count(&self) -> i64 {
        if self.is_complete() {
            self.review_count as i64
        } else {
            -1
        }
    }

    /// Terminal task ids whose latest direct report registered an async
    /// `relay-wait`. A newer direct report without a wait settles the watcher.
    fn watcher_task_ids(&self) -> Vec<i64> {
        let mut latest: Vec<(i64, i64, bool)> = Vec::new();
        for report in &self.reports {
            match latest.iter_mut().find(|(reply_to, _, _)| *reply_to == report.reply_to) {
                Some(entry) => {
                    if report.id > entry.1 {
                        *entry = (report.reply_to, report.id, report.has_wait);
                    }
                }
                None => latest.push((report.reply_to, report.id, report.has_wait)),
            }
        }
        let mut ids = Vec::new();
        for task_id in &self.done_task_ids {
            if let Some((_, _, true)) = latest.iter().find(|(reply_to, _, _)| reply_to == task_id) {
                if !ids.contains(task_id) {
                    ids.push(*task_id);
                }
            }
        }
        ids
    }

    /// Done report ids that carry terminal deferral evidence: the latest report
    /// for a parent task/message registered an async `relay-wait`, or every
    /// open contract item it declared is external-owner, bound by a structured
    /// human blocker, or covered by a complete operator approval card. An open
    /// item citing one of these report ids (`waiting on DCDN owner
    /// (#28285/#33412)`) is deferred instead of escalated. A newer report for
    /// the same parent without deferral evidence settles the older one.
    fn terminal_deferral_report_ids(&self) -> Vec<i64> {
        let mut latest: Vec<(i64, i64, bool)> = Vec::new();
        for report in &self.reports {
            let deferral = report.has_wait || report_is_terminal_deferral(report);
            match latest.iter_mut().find(|(reply_to, _, _)| *reply_to == report.reply_to) {
                Some(entry) => {
                    if report.id > entry.1 {
                        *entry = (report.reply_to, report.id, deferral);
                    }
                }
                None => latest.push((report.reply_to, report.id, deferral)),
            }
        }
        let mut ids = Vec::new();
        for (_, report_id, deferral) in latest {
            if deferral && !ids.contains(&report_id) {
                ids.push(report_id);
            }
        }
        ids
    }

    /// Settled subtask ids whose delegation callback receipt is still queued in
    /// the parent's inbox. An open item explicitly delegated to one of these
    /// tasks has already been worked; escalating would duplicate dispatch
    /// before the parent processes the receipt.
    fn queued_receipt_task_ids(&self) -> Vec<i64> {
        let mut ids = Vec::new();
        for receipt in &self.queued_receipts {
            if !ids.contains(&receipt.task_id) {
                ids.push(receipt.task_id);
            }
        }
        ids
    }

    /// Message ids on the reply chain of the task being evaluated: the task
    /// itself, its parent review/task/report, and every ancestor up to the
    /// thread root. A missing parent ends the walk; a cycle is bounded by the
    /// visited set.
    fn reply_chain_ids(&self) -> Vec<i64> {
        let mut chain: Vec<i64> = Vec::new();
        if self.current_msg_id <= 0 {
            return chain;
        }
        let mut cur = self.current_msg_id;
        while cur > 0 && !chain.contains(&cur) {
            chain.push(cur);
            let Some(parent) = self
                .reply_parents
                .iter()
                .find(|(id, _)| *id == cur)
                .map(|(_, reply_to)| *reply_to)
            else {
                break;
            };
            cur = parent;
        }
        chain
    }

    /// Same-task-chain or thread-ancestor report ids: a report whose own id is
    /// on the reply chain, or whose `reply_to` points at a message on the chain.
    /// Sorted ascending for deterministic evidence.
    fn ancestor_report_ids(&self) -> Vec<i64> {
        let chain = self.reply_chain_ids();
        if chain.is_empty() {
            return Vec::new();
        }
        let mut ids: Vec<i64> = Vec::new();
        for report in &self.reports {
            if (chain.contains(&report.id) || chain.contains(&report.reply_to)) && !ids.contains(&report.id) {
                ids.push(report.id);
            }
        }
        ids.sort_unstable();
        ids
    }

    /// True when a queued `@lead` message or authoritative lead directive
    /// states that approval referencing `report_id` was granted. Such a report
    /// is no longer pending and must not seed inherited deferral.
    fn report_approval_granted(&self, report_id: i64) -> bool {
        let grants = |body: &str| {
            msg_grants_approval(body) && extract_hash_ids(body).contains(&report_id)
        };
        self.queued_lead_msgs.iter().any(|msg| grants(&msg.body))
            || self.lead_directives.iter().any(|(_, body)| grants(body))
    }

    /// Complete pending ```relay-approve cards inherited from same-task-chain
    /// or thread-ancestor reports. Only a complete readback may inherit: an
    /// incomplete or unavailable lookup returns empty so escalation fails
    /// closed. A report with a malformed card never qualifies, and a report
    /// whose approval was granted is excluded. Nothing here sets approval or
    /// closes an item.
    fn inherited_approval(&self) -> InheritedApproval {
        let mut inherited = InheritedApproval::default();
        if !self.is_complete() {
            return inherited;
        }
        let ancestor_ids = self.ancestor_report_ids();
        for report_id in ancestor_ids {
            let Some(report) = self.reports.iter().find(|report| report.id == report_id) else { continue; };
            if report.approval_cards.is_empty() || self.report_approval_granted(report_id) {
                continue;
            }
            let card_items: Vec<String> = report
                .approval_cards
                .iter()
                .map(|card| card.item.clone())
                .collect();
            inherited.reports.push(InheritedReport {
                id: report_id,
                items: report.items.clone(),
                card_items,
            });
            inherited.report_ids.push(report_id);
        }
        inherited
    }

    fn is_complete(&self) -> bool {
        self.lookup_state == LookupState::Available && self.pages_fetched > 0
    }

    fn detail_suffix(&self) -> String {
        match &self.detail {
            Some(detail) if !detail.is_empty() => format!(" ({})", detail),
            _ => String::new(),
        }
    }
}

/// Merge one parsed page into the accumulated readback. Returns false when a
/// later page reports a different root (unstable thread identity) or no root.
fn merge_thread_page(readback: &mut ThreadReadback, page: &ThreadPage, first_page: bool) -> bool {
    let Some(page_root) = page.root else { return false; };
    if first_page {
        readback.root = page_root;
    } else if page_root != readback.root {
        return false;
    }
    for task in &page.active_tasks {
        if !readback.active_tasks.iter().any(|existing| existing.id == task.id) {
            readback.active_tasks.push(task.clone());
        }
    }
    for (id, body) in &page.lead_directives {
        if !readback.lead_directives.iter().any(|(existing, _)| *existing == *id) {
            readback.lead_directives.push((*id, body.clone()));
        }
    }
    readback.lead_directives.sort_by_key(|(id, _)| *id);
    for msg in &page.queued_lead_msgs {
        if !readback.queued_lead_msgs.iter().any(|existing| existing.id == msg.id) {
            readback.queued_lead_msgs.push(msg.clone());
        }
    }
    for receipt in &page.queued_receipts {
        if !readback.queued_receipts.iter().any(|existing| existing.id == receipt.id) {
            readback.queued_receipts.push(receipt.clone());
        }
    }
    for task_id in &page.done_task_ids {
        if !readback.done_task_ids.contains(task_id) {
            readback.done_task_ids.push(*task_id);
        }
    }
    for report in &page.reports {
        if !readback.reports.iter().any(|existing| existing.id == report.id) {
            readback.reports.push(report.clone());
        }
    }
    for (id, reply_to) in &page.reply_parents {
        if !readback.reply_parents.iter().any(|(existing_id, existing_parent)| {
            existing_id == id && existing_parent == reply_to
        }) {
            readback.reply_parents.push((*id, *reply_to));
        }
    }
    readback.review_count += page.review_count;
    for hash in &page.review_diff_hashes {
        if !readback.review_diff_hashes.contains(hash) {
            readback.review_diff_hashes.push(hash.clone());
        }
    }
    if page.time_deferred_wait {
        readback.time_deferred_wait = true;
    }
    if page.review_escalated {
        readback.review_escalated = true;
    }
    true
}

#[derive(Debug)]
enum ServerReadback {
    Complete(ThreadReadback),
    Incomplete(ThreadReadback),
    Unavailable(ThreadReadback),
}

/// Fetch one mailbox URL. Returns `Err` for any curl/transport failure; the
/// caller maps non-200 status and non-JSON or message-less bodies to
/// `LookupState::Unavailable`.
fn fetch_http_body(cfg: &Config, url: &str) -> Result<(u16, String), ()> {
    let deadline = Instant::now() + Duration::from_secs(MAILBOX_HTTP_TOTAL_TIMEOUT_SECS);
    fetch_http_body_until(cfg, url, deadline)
}

/// Fetch one mailbox URL bounded by a shared total deadline. The curl
/// per-request limits are the remaining time up to `deadline`, capped by the
/// normal connect/request timeouts, so pagination cannot exceed the overall
/// readback budget. An expired deadline fails before spawning curl.
fn fetch_http_body_until(
    cfg: &Config,
    url: &str,
    deadline: Instant,
) -> Result<(u16, String), ()> {
    let now = Instant::now();
    if now >= deadline {
        return Err(());
    }
    let remaining = deadline.saturating_duration_since(now).as_secs_f64().max(0.001);
    let max_time = format!("{:.3}", remaining.min(MAILBOX_HTTP_TIMEOUT_SECS as f64));
    let connect_timeout = format!(
        "{:.3}",
        remaining.min(MAILBOX_HTTP_CONNECT_TIMEOUT_SECS as f64)
    );
    let o = Command::new("curl")
        .args([
            "--noproxy", "*", "-sS",
            "--connect-timeout", &connect_timeout,
            "-m", &max_time,
            "-w", "\n%{http_code}",
            "--cacert", &cfg.ca, "--cert", &cfg.cert, "--key", &cfg.key, url,
        ])
        .output()
        .map_err(|_| ())?;
    if !o.status.success() {
        return Err(());
    }
    let raw = String::from_utf8_lossy(&o.stdout);
    let (body, status_text) = raw.rsplit_once('\n').ok_or(())?;
    let status = status_text.trim().parse::<u16>().map_err(|_| ())?;
    Ok((status, body.to_string()))
}

/// Read every page of one mailbox server. Transport failures, non-200 status,
/// non-JSON bodies, and JSON without a `messages` array are `Unavailable` so
/// the caller can retry another server or defer coverage escalation. A valid
/// response whose root/has_more or pagination is structurally incomplete is
/// `Incomplete` and fails closed. Every page shares one total deadline; an
/// expired deadline is explicit `Unavailable` with a `total timeout` detail.
fn read_server_pages<F>(
    base: &str,
    thread_id: i64,
    current_msg_id: i64,
    fetch: F,
) -> ServerReadback
where
    F: FnMut(&str) -> Result<(u16, String), ()>,
{
    let deadline = Instant::now() + Duration::from_secs(MAILBOX_HTTP_TOTAL_TIMEOUT_SECS);
    read_server_pages_until(base, thread_id, current_msg_id, deadline, fetch)
}

fn read_server_pages_until<F>(
    base: &str,
    thread_id: i64,
    current_msg_id: i64,
    deadline: Instant,
    mut fetch: F,
) -> ServerReadback
where
    F: FnMut(&str) -> Result<(u16, String), ()>,
{
    let mut readback = ThreadReadback::new(thread_id, LookupState::Incomplete);
    readback.current_msg_id = current_msg_id;
    let mut before: Option<i64> = None;
    let mut first_page = true;
    for _ in 0..MAX_THREAD_READBACK_PAGES {
        if Instant::now() >= deadline {
            readback.lookup_state = LookupState::Unavailable;
            readback.detail = Some("total timeout".into());
            return ServerReadback::Unavailable(readback);
        }
        let url = match before {
            Some(cursor) => format!(
                "{}/v1/messages/{}?limit={}&before={}",
                base.trim_end_matches('/'),
                readback.root,
                THREAD_READBACK_PAGE_LIMIT,
                cursor
            ),
            None => format!(
                "{}/v1/messages/{}?limit={}",
                base.trim_end_matches('/'),
                readback.root,
                THREAD_READBACK_PAGE_LIMIT
            ),
        };
        let (status, body) = match fetch(&url) {
            Ok(pair) => pair,
            Err(()) => {
                readback.lookup_state = LookupState::Unavailable;
                readback.detail = Some(if Instant::now() >= deadline {
                    "total timeout".into()
                } else {
                    "transport error".into()
                });
                return ServerReadback::Unavailable(readback);
            }
        };
        if status != 200 {
            readback.lookup_state = LookupState::Unavailable;
            readback.detail = Some(format!("http status {}", status));
            return ServerReadback::Unavailable(readback);
        }
        if response_structurally_truncated(&body) {
            readback.lookup_state = LookupState::Incomplete;
            readback.detail = Some("truncated response".into());
            return ServerReadback::Incomplete(readback);
        }
        let page = parse_thread_page(&body, current_msg_id);
        if !page.has_messages {
            readback.lookup_state = LookupState::Unavailable;
            readback.detail = Some("response missing or empty messages array".into());
            return ServerReadback::Unavailable(readback);
        }
        let Some(has_more) = page.has_more else {
            readback.lookup_state = LookupState::Incomplete;
            readback.detail = Some("missing has_more".into());
            return ServerReadback::Incomplete(readback);
        };
        if page.root.is_none() || !merge_thread_page(&mut readback, &page, first_page) {
            readback.lookup_state = LookupState::Incomplete;
            readback.detail = Some(if page.root.is_none() { "missing root".into() } else { "root mismatch".into() });
            return ServerReadback::Incomplete(readback);
        }
        readback.pages_fetched += 1;
        first_page = false;
        if !has_more {
            readback.lookup_state = LookupState::Available;
            readback.detail = None;
            return ServerReadback::Complete(readback);
        }
        let Some(oldest) = page.oldest_reply_id else {
            readback.lookup_state = LookupState::Incomplete;
            readback.detail = Some("missing pagination cursor".into());
            return ServerReadback::Incomplete(readback);
        };
        if before == Some(oldest) {
            readback.lookup_state = LookupState::Incomplete;
            readback.detail = Some("repeated pagination cursor".into());
            return ServerReadback::Incomplete(readback);
        }
        before = Some(oldest);
    }
    readback.lookup_state = LookupState::Incomplete;
    readback.detail = Some(format!("page cap reached ({})", MAX_THREAD_READBACK_PAGES));
    ServerReadback::Incomplete(readback)
}

/// Query every configured server until one yields a complete readback. An
/// `unavailable` server falls through to the next URL; the first reachable
/// server that reports a structurally `incomplete` readback stops the lookup
/// (fail closed) instead of falling through. If all servers are unavailable,
/// retain the attempt that read the most pages.
fn read_thread_pages<F>(
    urls: &[String],
    thread_id: i64,
    current_msg_id: i64,
    fetch: F,
) -> ThreadReadback
where
    F: FnMut(&str) -> Result<(u16, String), ()>,
{
    let deadline = Instant::now() + Duration::from_secs(MAILBOX_HTTP_TOTAL_TIMEOUT_SECS);
    read_thread_pages_until(urls, thread_id, current_msg_id, deadline, fetch)
}

fn read_thread_pages_until<F>(
    urls: &[String],
    thread_id: i64,
    current_msg_id: i64,
    deadline: Instant,
    mut fetch: F,
) -> ThreadReadback
where
    F: FnMut(&str) -> Result<(u16, String), ()>,
{
    let mut unavailable = ThreadReadback::new(thread_id, LookupState::Unavailable);
    unavailable.current_msg_id = current_msg_id;
    for base in urls {
        match read_server_pages_until(base, thread_id, current_msg_id, deadline, &mut fetch) {
            ServerReadback::Complete(readback) => return readback,
            ServerReadback::Incomplete(readback) => return readback,
            ServerReadback::Unavailable(readback) => {
                if readback.pages_fetched > unavailable.pages_fetched
                    || (readback.pages_fetched == unavailable.pages_fetched
                        && unavailable.detail.is_none())
                {
                    unavailable = readback;
                }
            }
        }
    }
    unavailable
}

fn fetch_thread_readback(cfg: &Config, thread_id: i64, current_msg_id: i64) -> ThreadReadback {
    let mut unavailable = ThreadReadback::new(thread_id, LookupState::Unavailable);
    if thread_id <= 0 {
        unavailable.detail = Some("thread id not positive".into());
        return unavailable;
    }
    if cfg.server.trim().is_empty()
        || cfg.ca.trim().is_empty()
        || cfg.cert.trim().is_empty()
        || cfg.key.trim().is_empty()
    {
        unavailable.detail = Some("missing server, ca, cert or key configuration".into());
        return unavailable;
    }
    let urls = parse_server_urls(&cfg.server);
    let deadline = Instant::now() + Duration::from_secs(MAILBOX_HTTP_TOTAL_TIMEOUT_SECS);
    read_thread_pages_until(&urls, thread_id, current_msg_id, deadline, |url| {
        fetch_http_body_until(cfg, url, deadline)
    })
}

/// Cross-thread active work read from `GET /v1/state?active=1`. The mailbox
/// exposes only queued/running `task` messages with full bodies, so a report
/// whose continuation is already in flight in another thread can suppress
/// duplicate dispatch without shipping or parsing the whole feed (#24373). The same three-state
/// evidence boundary applies: only a valid JSON response with a `messages`
/// array is `Available`; transport, HTTP, non-JSON, or schema failures are
/// `Unavailable` and fail closed.
#[derive(Debug, Clone)]
struct CrossThreadReadback {
    lookup_state: LookupState,
    active_tasks: Vec<ActiveThreadTask>,
    detail: Option<String>,
}

impl CrossThreadReadback {
    fn new(lookup_state: LookupState) -> Self {
        CrossThreadReadback { lookup_state, active_tasks: Vec::new(), detail: None }
    }

    fn is_complete(&self) -> bool {
        self.lookup_state == LookupState::Available
    }

    fn detail_suffix(&self) -> String {
        match &self.detail {
            Some(detail) if !detail.is_empty() => format!(" ({})", detail),
            _ => String::new(),
        }
    }
}

/// True when the JSON array starting after `[` has a matching top-level `]`.
/// A truncated snapshot is a schema failure rather than an empty active set.
fn json_array_terminated(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    let mut in_string = false;
    let mut escape = false;
    let mut depth = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    if depth > 0 {
                        depth -= 1;
                    }
                }
                b']' if depth == 0 => return true,
                _ => {}
            }
        }
        i += 1;
    }
    false
}

/// True when a response body starts like a JSON object but was cut off before
/// its outer `}` or before the `messages` array closed. A truncated body is a
/// structural readback gap, never an authoritative empty page or
/// `review_count=0` (#34941).
fn response_structurally_truncated(json_text: &str) -> bool {
    let trimmed = json_text.trim();
    if !trimmed.starts_with('{') {
        return false;
    }
    if !trimmed.ends_with('}') {
        return true;
    }
    match find_messages_array(json_text) {
        Some(bracket) => !json_array_terminated(&json_text[bracket + 1..]),
        None => false,
    }
}

/// Parse active (`queued` or `running`) cross-thread `kind=task` messages from
/// a `GET /v1/state?active=1` response. Returns `None` for non-JSON, a missing
/// `messages` array, a truncated array, or an element without an id so callers
/// fail closed instead of reading a broken snapshot as "no active tasks".
/// `kind=review`, `kind=msg` (including queued `@lead` approval requests),
/// terminal tasks, the current message, and `body_cut=true` previews are never
/// execution carriers.
fn parse_state_active_tasks(json_text: &str, current_msg_id: i64) -> Option<Vec<ActiveThreadTask>> {
    // The response must be a complete JSON object: a truncated outer object
    // such as `{"messages":[]` is a schema failure, not an empty snapshot.
    let trimmed = json_text.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    let bracket = find_messages_array(json_text)?;
    let rest = &json_text[bracket + 1..];
    if !json_array_terminated(rest) {
        return None;
    }
    let mut active_tasks: Vec<ActiveThreadTask> = Vec::new();
    for chunk in split_message_objects(rest) {
        let id = runner::json_number_field(chunk, "id")?;
        let kind = runner::json_str_field(chunk, "kind").unwrap_or_default();
        if kind != "task" || id == current_msg_id {
            continue;
        }
        let state = runner::json_str_field(chunk, "state").unwrap_or_default();
        if !matches!(state.as_str(), "queued" | "running") {
            continue;
        }
        // A truncated preview may have dropped typed metadata; an uncertain
        // carrier never proves coverage (#24373).
        if json_bool_before(chunk, "body_cut", chunk.len()) == Some(true) {
            continue;
        }
        if active_tasks.iter().any(|existing| existing.id == id) {
            continue;
        }
        let body = runner::json_str_field(chunk, "body").unwrap_or_default();
        active_tasks.push(ActiveThreadTask { id, state, body, owners: message_owner_names(chunk) });
    }
    Some(active_tasks)
}

/// Fetch the cross-thread active-task snapshot from the first configured
/// server that returns a valid `GET /v1/state?active=1`. Unavailable servers fall
/// through; if all fail, the lookup is `Unavailable` (fail closed).
fn fetch_cross_thread_readback(cfg: &Config, current_msg_id: i64) -> CrossThreadReadback {
    let mut unavailable = CrossThreadReadback::new(LookupState::Unavailable);
    if cfg.server.trim().is_empty()
        || cfg.ca.trim().is_empty()
        || cfg.cert.trim().is_empty()
        || cfg.key.trim().is_empty()
    {
        unavailable.detail = Some("missing server, ca, cert or key configuration".into());
        return unavailable;
    }
    for base in parse_server_urls(&cfg.server) {
        let url = format!("{}/v1/state?active=1", base.trim_end_matches('/'));
        let (status, body) = match fetch_http_body(cfg, &url) {
            Ok(pair) => pair,
            Err(()) => {
                unavailable.detail = Some("state transport error".into());
                continue;
            }
        };
        if status != 200 {
            unavailable.detail = Some(format!("state http status {}", status));
            continue;
        }
        match parse_state_active_tasks(&body, current_msg_id) {
            Some(active_tasks) => {
                return CrossThreadReadback {
                    lookup_state: LookupState::Available,
                    active_tasks,
                    detail: None,
                };
            }
            None => {
                unavailable.detail = Some("state response missing or invalid messages array".into());
            }
        }
    }
    unavailable
}

/// Merge thread-local active tasks with cross-thread active tasks. Thread
/// entries win on id collision, and an id already terminal in the thread
/// readback is never resurrected from a stale state snapshot.
fn merged_active_tasks(
    readback: &ThreadReadback,
    cross: Option<&CrossThreadReadback>,
) -> Vec<ActiveThreadTask> {
    let mut tasks = readback.active_tasks.clone();
    if let Some(cross) = cross {
        for task in &cross.active_tasks {
            if readback.done_task_ids.contains(&task.id) {
                continue;
            }
            if tasks.iter().any(|existing| existing.id == task.id) {
                continue;
            }
            tasks.push(task.clone());
        }
    }
    tasks
}

fn env_bucket(text: &str) -> Option<&'static str> {
    let low = text.to_ascii_lowercase();
    if low.contains("daily") || low.contains("scheduled") || low.contains("定期") || low.contains("remote") || low.contains("远端") {
        return Some("remote_ci");
    }
    if low.contains("prod") || low.contains("生产") || low.contains("seed") || low.contains("种子") || low.contains("private") || low.contains("私有") {
        return Some("prod");
    }
    if low.contains("local") || low.contains("offline") || low.contains("本机") || low.contains("离线") {
        return Some("local");
    }
    None
}

fn extract_hash_ids(text: &str) -> Vec<i64> {
    let mut ids = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j].is_ascii_digit() { j += 1; }
            if j > start {
                if let Ok(id) = text[start..j].parse::<i64>() {
                    if id > 0 && !ids.contains(&id) { ids.push(id); }
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    ids
}

/// Merge-request (`!<iid>`) references in free text. Only positive numeric
/// iids are accepted; malformed `!abc` or `!0` never resolve. Kept separate
/// from `#<task-id>` parsing so an MR citation cannot be mistaken for a task
/// reference (#32739: MR !1435 -> #17894/#32924).
fn extract_mr_iids(text: &str) -> Vec<i64> {
    let mut ids = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'!' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j].is_ascii_digit() { j += 1; }
            if j > start {
                if let Ok(id) = text[start..j].parse::<i64>() {
                    if id > 0 && !ids.contains(&id) { ids.push(id); }
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    ids
}

/// Punctuation stripped from typed metadata keys and values in free text,
/// including fullwidth punctuation that appears in mixed Chinese/English prose.
const COVERAGE_META_TRIM: &[char] = &[
    '(', ')', '[', ']', '{', '}', ',', ';', '.', ':', '"', '\'', '`', '*', '~', '—', '–',
    '，', '；', '（', '）', '：', '、', '！', '？', '“', '”', '‘', '’', '【', '】', '《', '》', '。',
];

/// Fullwidth punctuation that terminates an unquoted value even without
/// whitespace, so `完成contract_id=c1，environment=local` parses two fields.
/// `covers` keeps fullwidth commas/semicolons inside its value for list split.
const COVERAGE_VALUE_STOP: &[char] = &[
    ',', ';', '，', '；', '：', '、', '！', '？', '。', '（', '）', '【', '】', '《', '》',
];

/// Parse typed `key=value` metadata fields from free text. Keys compare
/// case-insensitively, surrounding punctuation is trimmed, whitespace around
/// `=` is tolerated, and quoted values may contain spaces. A key must start at
/// a token boundary: start of text, whitespace, a bracket/quote/pipe delimiter,
/// or adjacent CJK text. ASCII alphanumerics, `_`, and joiners such as `-`, `/`,
/// `?`, `&`, `.`, and `=` are not boundaries, so `pre-reference=#9` and URL
/// query parameters like `?reference=#9` never parse as metadata. Repeated keys
/// return every value in source order, including present-but-empty values so
/// callers can reject them as malformed.
fn coverage_meta_values(text: &str, key: &str) -> Vec<String> {
    let wanted = key.to_ascii_lowercase();
    let chars: Vec<char> = text.chars().collect();
    let mut values = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let prev_boundary = if i == 0 {
            true
        } else {
            let prev = chars[i - 1];
            prev.is_whitespace()
                || matches!(
                    prev,
                    '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '|' | '`' | '"' | '\'' | '*' | '~'
                )
                || !prev.is_ascii()
        };
        if !prev_boundary || !(chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
            i += 1;
            continue;
        }
        let key_start = i;
        while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
            i += 1;
        }
        let raw_key: String = chars[key_start..i].iter().collect();
        let mut j = i;
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        if j >= chars.len() || chars[j] != '=' {
            i = i.max(key_start + 1);
            continue;
        }
        j += 1;
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        let (raw_value, next) = if j < chars.len() && (chars[j] == '"' || chars[j] == '\'') {
            let quote = chars[j];
            let mut k = j + 1;
            while k < chars.len() && chars[k] != quote {
                k += 1;
            }
            let value: String = chars[j + 1..k.min(chars.len())].iter().collect();
            let next = if k < chars.len() { k + 1 } else { k };
            (value, next)
        } else {
            let covers_key = raw_key.eq_ignore_ascii_case("covers");
            let value_start = j;
            while j < chars.len() && !chars[j].is_whitespace() {
                if j > value_start
                    && COVERAGE_VALUE_STOP.contains(&chars[j])
                    && !(covers_key && matches!(chars[j], ',' | ';' | '，' | '；'))
                {
                    break;
                }
                j += 1;
            }
            let value: String = chars[value_start..j].iter().collect();
            (value, j)
        };
        i = next;
        if raw_key.to_ascii_lowercase() != wanted {
            continue;
        }
        let trimmed = raw_value.trim_matches(COVERAGE_META_TRIM);
        // Keep dot-only placeholders such as `...` instead of trimming them away.
        let value = if trimmed.is_empty() && raw_value.contains('.') {
            raw_value.trim().to_string()
        } else {
            trimmed.to_string()
        };
        values.push(value);
    }
    values
}

/// Single scalar value for a key. Conflicting duplicate declarations are
/// malformed and return `Err(())` instead of letting source order decide.
fn coverage_meta_scalar(text: &str, key: &str) -> Result<Option<String>, ()> {
    let mut first: Option<String> = None;
    for value in coverage_meta_values(text, key) {
        let low = value.to_ascii_lowercase();
        match &first {
            None => first = Some(low),
            Some(existing) if *existing == low => {}
            Some(_) => return Err(()),
        }
    }
    Ok(first)
}

fn coverage_meta_list(text: &str, key: &str) -> Vec<String> {
    coverage_meta_values(text, key)
        .iter()
        .flat_map(|value| value.split([',', '，', ';', '；']))
        .map(|part| part.trim_matches(COVERAGE_META_TRIM).to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect()
}

/// Documentation placeholders such as `<task-id>`, `<id>`, or `...` are never
/// valid typed metadata values; matching them would create vacuous passes.
fn coverage_meta_placeholder(value: &str) -> bool {
    let v = value.trim();
    let low = v.to_ascii_lowercase();
    v.is_empty()
        || v == "..." || v == "…"
        || v.starts_with('<') || v.ends_with('>')
        || matches!(low.as_str(), "item-example" | "contract-example" | "example-item" | "example-contract")
}

/// Tri-state `reference_valid` parser: only explicit truthy tokens validate a
/// reference; any falsey or unrecognized declaration invalidates it.
fn coverage_reference_validity(text: &str) -> Option<bool> {
    let values = coverage_meta_values(text, "reference_valid");
    if values.is_empty() {
        return None;
    }
    let mut all_valid = true;
    for value in values {
        let low = value.to_ascii_lowercase();
        if !matches!(low.as_str(), "true" | "yes" | "1" | "valid" | "ok") {
            all_valid = false;
        }
    }
    Some(all_valid)
}

/// Strict boolean typed metadata parser used by `deferral`/`read_only` gates.
/// Placeholders, unknown tokens, and conflicting duplicates are malformed
/// (`Err`) so callers fail closed instead of guessing.
fn coverage_meta_bool(text: &str, key: &str) -> Result<Option<bool>, ()> {
    let values = coverage_meta_values(text, key);
    if values.is_empty() {
        return Ok(None);
    }
    let mut parsed: Option<bool> = None;
    for value in values {
        if coverage_meta_placeholder(&value) {
            return Err(());
        }
        let flag = match value.to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => true,
            "false" | "no" | "0" => false,
            _ => return Err(()),
        };
        if let Some(existing) = parsed {
            if existing != flag {
                return Err(());
            }
        }
        parsed = Some(flag);
    }
    Ok(parsed)
}

/// Extract task ids from an explicit `reference=` value. Accepts `#<id>` and
/// bare numeric ids; untyped text yields no ids.
fn coverage_reference_ids(value: &str) -> Vec<i64> {
    let trimmed = value.trim();
    if let Ok(id) = trimmed.parse::<i64>() {
        if id > 0 {
            return vec![id];
        }
    }
    extract_hash_ids(value)
}

/// Exact allowlist for typed `environment=` values. Substring classification is
/// deliberately not used here, so distinct typed values such as
/// `environment=no-prod-touch` never collapse into the `prod` bucket.
fn typed_env_bucket(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "local" | "offline" => "local".to_string(),
        "remote" | "remote_ci" | "remote ci" | "daily" | "scheduled" | "scheduled_ci" => "remote_ci".to_string(),
        "prod" | "production" | "seed" | "private" => "prod".to_string(),
        other => format!("typed:{}", other),
    }
}

/// Typed environment bucket: a declared `environment=` field wins over prose
/// keywords so free-form notes cannot flip the bucket.
fn coverage_env_bucket_typed(text: &str) -> Option<String> {
    coverage_meta_scalar(text, "environment")
        .ok()
        .flatten()
        .map(|value| typed_env_bucket(&value))
}

/// Environment bucket for legacy prose matching; typed metadata wins.
fn coverage_env_bucket(text: &str) -> Option<String> {
    coverage_env_bucket_typed(text).or_else(|| env_bucket(text).map(str::to_string))
}

/// Legacy untyped item matching: normalize both the task body and the item id
/// by treating every non-alphanumeric character as a separator, then require
/// the item id's token sequence to appear contiguously. This keeps `ci` from
/// matching `decision` while still matching ids such as `MR!1646`, `ci.green`,
/// `worker-merge`, or `e2e/v2`.
fn task_names_item_id(task_body: &str, item_id_low: &str) -> bool {
    let tokens = |text: &str| -> Vec<String> {
        text.to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|token| !token.is_empty())
            .map(str::to_string)
            .collect()
    };
    let item_tokens = tokens(item_id_low);
    if item_tokens.is_empty() {
        return false;
    }
    let body_tokens = tokens(task_body);
    body_tokens
        .windows(item_tokens.len())
        .any(|window| window == item_tokens.as_slice())
}

/// Synonym groups for legacy topic-slug item ids (`paired-performance-and-
/// ablations`) whose carrier task describes the work in mixed English/Chinese
/// prose without naming the slug verbatim (#28819). Every content token of the
/// item id must belong to a known group and appear in the task body; unknown
/// tokens fail closed so arbitrary ids never match by keyword.
const TOPIC_SYNONYM_GROUPS: &[&[&str]] = &[
    &["paired", "pairing", "配对", "成对", "交错"],
    &["performance", "perf", "性能", "耗时"],
    &["ablation", "ablations", "消融", "单变量", "只切换", "量化各自收益", "single-variable"],
    &["probe", "探针"],
    &["upstreaming", "upstream", "收编", "接管", "take over", "admit"],
];

fn task_topic_matches_item(task_body: &str, item_id_low: &str) -> bool {
    let content: Vec<&str> = item_id_low
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| {
            !token.is_empty() && !matches!(*token, "and" | "or" | "the" | "of" | "for" | "with")
        })
        .collect();
    if content.len() < 2 {
        return false;
    }
    let body_low = task_body.to_ascii_lowercase();
    for token in content {
        let Some(group) = TOPIC_SYNONYM_GROUPS.iter().find(|group| group.contains(&token)) else {
            return false;
        };
        if !group.iter().any(|synonym| body_low.contains(synonym)) {
            return false;
        }
    }
    true
}

fn is_cjk_char(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}')
}

const CJK_STOP_CHARS: &str = "与的及和或在为是将对从到以于之其";

fn ascii_tokens_lower(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            cur.push(c.to_ascii_lowercase());
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn cjk_content_chars(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| is_cjk_char(*c) && !CJK_STOP_CHARS.contains(*c))
        .collect()
}

/// Unique CJK bigrams formed inside contiguous CJK runs. Stop characters are
/// dropped without breaking the run so `请求与预热` still yields `求预`, while
/// ASCII or punctuation boundaries split runs.
fn cjk_bigrams_lower(text: &str) -> Vec<String> {
    fn flush(run: &mut Vec<char>, out: &mut Vec<String>) {
        if run.len() >= 2 {
            for pair in run.windows(2) {
                let bigram: String = pair.iter().collect();
                if !out.contains(&bigram) {
                    out.push(bigram);
                }
            }
        }
        run.clear();
    }
    let mut out: Vec<String> = Vec::new();
    let mut run: Vec<char> = Vec::new();
    for c in text.chars() {
        if is_cjk_char(c) {
            if !CJK_STOP_CHARS.contains(c) {
                run.push(c);
            }
        } else {
            flush(&mut run, &mut out);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// Normalized wording matcher for a reworded item id. All ASCII tokens from
/// the item id must appear in the task body; when the item id also carries
/// CJK, at least five distinct content characters are required and both
/// character coverage (>=70%) and bigram overlap (>=2 shared, >=55%) must
/// hold. This lets a reworded sibling task still cover an open item without
/// turning a short shared word into coverage.
fn task_matches_item_normalized(task_body: &str, item_id_low: &str) -> bool {
    let item_ascii = ascii_tokens_lower(item_id_low);
    let body_ascii = ascii_tokens_lower(task_body);
    if !item_ascii.iter().all(|token| body_ascii.contains(token)) {
        return false;
    }
    let mut item_chars = cjk_content_chars(item_id_low);
    item_chars.sort_unstable();
    item_chars.dedup();
    if item_chars.is_empty() {
        return !item_ascii.is_empty();
    }
    if item_chars.len() < 5 {
        return false;
    }
    let body_chars = cjk_content_chars(task_body);
    let matched_chars = item_chars.iter().filter(|c| body_chars.contains(c)).count();
    if matched_chars * 100 < item_chars.len() * 70 {
        return false;
    }
    let item_bigrams = cjk_bigrams_lower(item_id_low);
    if item_bigrams.is_empty() {
        return false;
    }
    let body_bigrams = cjk_bigrams_lower(task_body);
    let shared = item_bigrams.iter().filter(|b| body_bigrams.contains(b)).count();
    shared >= 2 && shared * 100 >= item_bigrams.len() * 55
}

/// Extract parenthesised metadata groups from a contract item head. Only text
/// inside `(...)` / `（...）` is eligible as typed metadata; the surrounding
/// free-form summary prose is ignored so `key=value`-shaped notes cannot turn a
/// legacy item into a typed one.
fn coverage_head_metadata(head: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in head.chars() {
        match c {
            '(' | '（' => {
                if depth == 0 {
                    out.push(' ');
                } else {
                    out.push(c);
                }
                depth += 1;
            }
            ')' | '）' => {
                if depth > 0 {
                    depth -= 1;
                    if depth > 0 {
                        out.push(c);
                    } else {
                        out.push(' ');
                    }
                }
            }
            _ => {
                if depth > 0 {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// Legacy labelled environment hint from the item head, e.g. `(env: prod)` or
/// `(环境：remote daily CI)`. Only an explicit label is honoured; free-form
/// summary prose such as `(do not touch prod)` is still ignored.
fn coverage_head_env_hint(head: &str) -> String {
    let meta = coverage_head_metadata(head);
    let low = meta.to_ascii_lowercase();
    for label in ["env:", "env：", "环境:", "环境："] {
        if let Some(pos) = low.find(label) {
            let rest = &meta[pos + label.len()..];
            let value = rest
                .split(|c: char| matches!(c, ';' | '；' | '|' | '(' | ')' | '（' | '）' | '—' | '–'))
                .next()
                .unwrap_or("");
            let value = value.trim();
            if !value.is_empty() {
                return value.to_string();
            }
        }
    }
    String::new()
}

/// Explicit env-owner binding carried in the item head, e.g.
/// `(env: #22361 @fd)`. Only an env hint that starts with `#<task-id>` is a
/// binding; legacy hints such as `(env: local, #18532)` or
/// `(env: source-host, owner #38089 @e2e)` keep their existing prose
/// semantics. A binding is authoritative: malformed ids, zero ids, multiple
/// ids or owners, and stray tokens all fail closed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EnvOwnerBinding {
    None,
    Valid { task_id: i64, owner: Option<String> },
    Invalid,
}

fn coverage_head_env_owner_binding(head: &str) -> EnvOwnerBinding {
    let hint = coverage_head_env_hint(head);
    let trimmed = hint.trim();
    if !trimmed.starts_with('#') {
        return EnvOwnerBinding::None;
    }
    let mut task_ids: Vec<i64> = Vec::new();
    let mut owners: Vec<String> = Vec::new();
    for token in trimmed.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | '，' | '/' | ';' | '；' | '+')
    }) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        if let Some(rest) = token.strip_prefix('#') {
            if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
                return EnvOwnerBinding::Invalid;
            }
            let Ok(id) = rest.parse::<i64>() else {
                return EnvOwnerBinding::Invalid;
            };
            if id <= 0 {
                return EnvOwnerBinding::Invalid;
            }
            task_ids.push(id);
        } else if let Some(owner) = token.strip_prefix('@') {
            if owner.is_empty() || owner.starts_with('@') || owner.starts_with('#') {
                return EnvOwnerBinding::Invalid;
            }
            owners.push(owner.to_ascii_lowercase());
        } else {
            return EnvOwnerBinding::Invalid;
        }
    }
    if task_ids.len() != 1 || owners.len() > 1 {
        return EnvOwnerBinding::Invalid;
    }
    EnvOwnerBinding::Valid { task_id: task_ids[0], owner: owners.into_iter().next() }
}

/// Env hint taken only from the parenthesised group that carries the explicit
/// `env:`/`环境：` label, so unrelated later groups such as `(#33870, gate
/// #33967)` cannot leak task ids into an owner binding.
fn coverage_head_env_hint_scoped(head: &str) -> String {
    let mut groups: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    for c in head.chars() {
        match c {
            '(' | '（' => {
                if depth > 0 {
                    cur.push(c);
                }
                depth += 1;
            }
            ')' | '）' => {
                if depth > 0 {
                    depth -= 1;
                    if depth > 0 {
                        cur.push(c);
                    } else {
                        groups.push(std::mem::take(&mut cur));
                    }
                }
            }
            _ => {
                if depth > 0 {
                    cur.push(c);
                }
            }
        }
    }
    for group in groups {
        let low = group.to_ascii_lowercase();
        for label in ["env:", "env：", "环境:", "环境："] {
            if let Some(pos) = low.find(label) {
                let rest = &group[pos + label.len()..];
                let value = rest
                    .split(|c: char| matches!(c, ';' | '；' | '|' | '(' | ')' | '（' | '）' | '—' | '–'))
                    .next()
                    .unwrap_or("");
                let value = value.trim();
                if !value.is_empty() {
                    return value.to_string();
                }
            }
        }
    }
    String::new()
}

/// Context-aware env-owner binding for legacy env hints that carry an explicit
/// `#<task-id>` after prose, e.g. `(env: source-host, #33285)` or
/// `(env: source-host, owner #38157 @se)`. A strict `#...`-leading binding keeps
/// precedence. Otherwise prose tokens (environment names, `owner`, paths) are
/// tolerated, but an explicit `#<id>` must resolve to a known thread task: a
/// known id is authoritative, an approval/watcher/report/receipt id keeps its
/// legacy prose semantics, and an unknown id fails closed. Multiple ids or
/// owners, zero/malformed ids, and no id at all yield `None` (legacy path).
fn coverage_head_env_owner_binding_ctx(head: &str, ctx: DeferralContext<'_>) -> EnvOwnerBinding {
    match coverage_head_env_owner_binding(head) {
        EnvOwnerBinding::None => {}
        other => return other,
    }
    let hint = coverage_head_env_hint_scoped(head);
    let trimmed = hint.trim();
    if trimmed.is_empty() {
        return EnvOwnerBinding::None;
    }
    let mut task_ids: Vec<i64> = Vec::new();
    let mut owners: Vec<String> = Vec::new();
    for token in trimmed.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | '，' | '/' | ';' | '；' | '+')
    }) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        if let Some(rest) = token.strip_prefix('#') {
            if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
                return EnvOwnerBinding::Invalid;
            }
            let Ok(id) = rest.parse::<i64>() else {
                return EnvOwnerBinding::Invalid;
            };
            if id <= 0 {
                return EnvOwnerBinding::Invalid;
            }
            task_ids.push(id);
        } else if let Some(owner) = token.strip_prefix('@') {
            if owner.is_empty() || owner.starts_with('@') || owner.starts_with('#') {
                return EnvOwnerBinding::Invalid;
            }
            owners.push(owner.to_ascii_lowercase());
        }
    }
    if task_ids.is_empty() {
        return EnvOwnerBinding::None;
    }
    if task_ids.len() != 1 || owners.len() > 1 {
        return EnvOwnerBinding::Invalid;
    }
    let task_id = task_ids[0];
    if ctx.known_task_ids.contains(&task_id) {
        return EnvOwnerBinding::Valid { task_id, owner: owners.into_iter().next() };
    }
    if ctx.approval_msg_ids.contains(&task_id)
        || ctx.watcher_task_ids.contains(&task_id)
        || ctx.terminal_report_ids.contains(&task_id)
        || ctx.queued_receipt_task_ids.contains(&task_id)
    {
        return EnvOwnerBinding::None;
    }
    EnvOwnerBinding::Invalid
}

fn task_owner_matches(task: &ActiveThreadTask, owner: &str) -> bool {
    task.owners.iter().any(|candidate| candidate.eq_ignore_ascii_case(owner))
}

/// Explicit delegation written in the dash-prose tail of an item head, e.g.
/// `— 由 @fd #20409/#21722/#27212 承接（running/queued）` or
/// `— owned by @se #33285 (queued); blocked on ...`. The owner list and task
/// id list bind the item to those active carriers; owners may be omitted when
/// the item cites only ids (`owned by #17105/#17894/#20576/#18532`). Malformed
/// ids/owners fail closed, and an unrecognized prose clause is ignored (`None`)
/// so existing topic/typed matching keeps working.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HeadDelegation {
    None,
    Valid { owners: Vec<String>, task_ids: Vec<i64> },
    Invalid,
}

/// Extract the delegation clause after the dash tail. Chinese `由 ... 承接`
/// and English `owned by ...` (ending at a clause separator) are recognized;
/// any other prose returns `None`.
fn delegation_clause(text: &str) -> Option<String> {
    let tail = text
        .split_once('—')
        .map(|(_, tail)| tail)
        .or_else(|| text.split_once('–').map(|(_, tail)| tail))?;
    if let Some(start) = tail.find('由') {
        let rest = &tail[start + '由'.len_utf8()..];
        if let Some(end) = rest.find("承接") {
            return Some(rest[..end].to_string());
        }
    }
    let low = tail.to_ascii_lowercase();
    if let Some(pos) = low.find("owned by") {
        let rest = &tail[pos + "owned by".len()..];
        let end = rest
            .find(|c: char| matches!(c, ';' | '；' | '，' | '（' | '('))
            .unwrap_or(rest.len());
        return Some(rest[..end].to_string());
    }
    None
}

fn strip_parenthesized_groups(text: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in text.chars() {
        match c {
            '(' | '（' => {
                if depth == 0 {
                    out.push(' ');
                }
                depth += 1;
            }
            ')' | '）' => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            _ => {
                if depth == 0 {
                    out.push(c);
                }
            }
        }
    }
    out
}

fn coverage_head_delegation(head: &str) -> HeadDelegation {
    let Some(clause) = delegation_clause(head) else { return HeadDelegation::None; };
    let cleaned = strip_parenthesized_groups(&clause);
    let mut owners: Vec<String> = Vec::new();
    let mut task_ids: Vec<i64> = Vec::new();
    for raw in cleaned.split(|c: char| {
        c.is_whitespace()
            || matches!(c, '/' | ',' | '，' | '、' | ';' | '；' | '+' | '&' | '。')
    }) {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        if let Some(rest) = token.strip_prefix('@') {
            if rest.is_empty() || rest.starts_with('@') || rest.starts_with('#') {
                return HeadDelegation::Invalid;
            }
            let owner = rest.to_ascii_lowercase();
            if !owners.contains(&owner) {
                owners.push(owner);
            }
        } else if let Some(rest) = token.strip_prefix('#') {
            if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
                return HeadDelegation::Invalid;
            }
            let Ok(id) = rest.parse::<i64>() else { return HeadDelegation::Invalid; };
            if id <= 0 {
                return HeadDelegation::Invalid;
            }
            if !task_ids.contains(&id) {
                task_ids.push(id);
            }
        } else {
            let low = token.to_ascii_lowercase();
            let allowed = matches!(
                low.as_str(),
                "and"
                    | "与"
                    | "和"
                    | "queued"
                    | "running"
                    | "active"
                    | "existing"
                    | "in_progress"
                    | "in-progress"
                    | "已排队"
                    | "运行中"
                    | "活跃"
                    | "既有"
                    | "已存在"
            );
            if !allowed {
                return HeadDelegation::None;
            }
        }
    }
    if task_ids.is_empty() {
        return HeadDelegation::None;
    }
    HeadDelegation::Valid { owners, task_ids }
}

/// True iff an active sibling `task` genuinely covers one open contract item.
/// Enforces typed metadata (#18508 / #25165): invalidated references, untyped
/// text references, wrong contract identity, wrong environment bucket, wrong
/// scope/covers, and terminal/review/msg siblings never count as coverage.
/// When an item declares typed metadata, the covering task must also declare
/// matching typed metadata instead of omitting fields to bypass the gate.
fn task_covers_contract_item(item: &ContractItem, task: &ActiveThreadTask) -> bool {
    task_covers_contract_item_with_known(item, task, &[])
}

fn task_covers_contract_item_with_known(
    item: &ContractItem,
    task: &ActiveThreadTask,
    known_task_ids: &[i64],
) -> bool {
    task_covers_contract_item_ctx(
        item,
        task,
        DeferralContext { known_task_ids, ..DeferralContext::empty() },
    )
}

fn task_covers_contract_item_ctx(
    item: &ContractItem,
    task: &ActiveThreadTask,
    ctx: DeferralContext<'_>,
) -> bool {
    // Typed metadata in the item head is only read from the parenthesised
    // metadata group, never from free-form summary prose. Prose environment
    // hints come from explicit `owner:`/`evidence:` fields only; the head
    // summary routinely mentions unrelated environments (`do not touch prod`).
    let item_meta_text = format!(
        "{} {} {}",
        coverage_head_metadata(&item.head),
        item.owner,
        item.evidence
    );
    let item_prose_env_text = format!(
        "{} {} {}",
        coverage_head_env_hint(&item.head),
        item.owner,
        item.evidence
    );
    // Legacy prose `#<id>` references come from `evidence:` only. The item head
    // is the free-form summary and routinely cites unrelated issue/MR numbers,
    // so scanning it would turn a legitimate sibling into an invalid reference.
    let item_ref_text = item.evidence.as_str();
    if coverage_meta_placeholder(&item.id) {
        return false;
    }
    if coverage_reference_validity(&item_meta_text) == Some(false) {
        return false;
    }
    if coverage_reference_validity(&task.body) == Some(false) {
        return false;
    }
    // Any placeholder or present-but-empty value for a typed key is malformed,
    // even when a later occurrence supplies a valid value.
    for key in ["contract_id", "environment", "scope", "reference", "covers"] {
        if coverage_meta_values(&item_meta_text, key)
            .iter()
            .any(|value| coverage_meta_placeholder(value))
        {
            return false;
        }
        if coverage_meta_values(&task.body, key)
            .iter()
            .any(|value| coverage_meta_placeholder(value))
        {
            return false;
        }
    }
    // Scalar keys use set semantics: conflicting duplicate declarations are
    // malformed instead of letting head/owner/evidence ordering decide.
    let Ok(item_contract) = coverage_meta_scalar(&item_meta_text, "contract_id") else { return false; };
    let Ok(task_contract) = coverage_meta_scalar(&task.body, "contract_id") else { return false; };
    let Ok(item_env_typed) = coverage_meta_scalar(&item_meta_text, "environment") else { return false; };
    let Ok(task_env_typed) = coverage_meta_scalar(&task.body, "environment") else { return false; };
    let Ok(item_scope) = coverage_meta_scalar(&item_meta_text, "scope") else { return false; };
    let Ok(task_scope) = coverage_meta_scalar(&task.body, "scope") else { return false; };
    let Ok(item_reference) = coverage_meta_scalar(&item_meta_text, "reference") else { return false; };
    let Ok(task_reference) = coverage_meta_scalar(&task.body, "reference") else { return false; };

    if let Some(ic) = item_contract.as_deref() {
        match task_contract.as_deref() {
            Some(tc) if ic.eq_ignore_ascii_case(tc) => {}
            _ => return false,
        }
    }
    if let Some(ie) = item_env_typed.as_deref() {
        // A typed item environment requires a matching typed task environment;
        // prose keywords cannot opt out of the typed gate, and typed values
        // compare by exact bucket allowlist rather than substring matching.
        let Some(te) = task_env_typed.as_deref() else { return false; };
        if typed_env_bucket(ie) != typed_env_bucket(te) {
            return false;
        }
    } else if let Some(ie) = coverage_env_bucket(&item_prose_env_text) {
        // Legacy prose buckets only conflict when both sides declare one.
        if let Some(te) = coverage_env_bucket(&task.body) {
            if ie != te {
                return false;
            }
        }
    }
    let item_id_low = item.id.to_ascii_lowercase();
    let item_typed = item_contract.is_some()
        || item_env_typed.is_some()
        || item_scope.is_some()
        || item_reference.is_some();
    match coverage_head_env_owner_binding_ctx(&item.head, ctx) {
        EnvOwnerBinding::Invalid => return false,
        EnvOwnerBinding::Valid { task_id, owner } => {
            let direct = task.id == task_id;
            if !direct {
                // Indirect reference (#32639): the item cites a known task id
                // and this active carrier body references it. Owner binding is
                // enforced when the carrier exposes parsed recipients; legacy
                // carriers without recipient metadata keep the indirect path.
                if !ctx.known_task_ids.contains(&task_id)
                    || !extract_hash_ids(&task.body).contains(&task_id)
                {
                    return false;
                }
                if let Some(owner) = owner.as_deref() {
                    if !task.owners.is_empty() && !task_owner_matches(task, owner) {
                        return false;
                    }
                }
            } else if let Some(owner) = owner.as_deref() {
                // Direct binding enforces recipient ownership only when the
                // carrier exposes parsed recipients; a legacy carrier without
                // recipient metadata is still bound by its task id.
                if !task.owners.is_empty() && !task_owner_matches(task, owner) {
                    return false;
                }
            }
            let evidence_ids = extract_hash_ids(item_ref_text);
            if !evidence_ids.is_empty() && !evidence_ids.contains(&task_id) {
                return false;
            }
            let head_ids = head_status_annotated_task_ids(&item.head);
            if !head_ids.is_empty() && !head_ids.contains(&task_id) {
                return false;
            }
            if let Some(reference) = item_reference.as_deref() {
                let ids = coverage_reference_ids(reference);
                if ids.is_empty() || !ids.contains(&task_id) {
                    return false;
                }
            }
            if let Some(task_reference) = task_reference.as_deref() {
                let ids = coverage_reference_ids(task_reference);
                if ids.len() != 1 || ids[0] != task.id {
                    return false;
                }
            }
            if !item_typed {
                return true;
            }
        }
        EnvOwnerBinding::None => {}
    }
    match coverage_head_delegation(&item.head) {
        HeadDelegation::Invalid => return false,
        HeadDelegation::Valid { owners, task_ids } => {
            // Every cited id must resolve to a known task, pending `@lead`
            // approval message, terminal watcher task, terminal deferral
            // report, or settled receipt task; an unknown reference fails
            // closed instead of letting a partial match cover the item.
            let known = |id: i64| {
                ctx.known_task_ids.contains(&id)
                    || ctx.approval_msg_ids.contains(&id)
                    || ctx.watcher_task_ids.contains(&id)
                    || ctx.terminal_report_ids.contains(&id)
                    || ctx.queued_receipt_task_ids.contains(&id)
            };
            if task_ids.iter().any(|id| !known(*id)) {
                return false;
            }
            let direct = task_ids.contains(&task.id);
            if !direct {
                // Cross-task owner reference (#37397): the item delegates to
                // one or more known owners and this active queued/running
                // carrier explicitly references at least one of them. The
                // cited id set was validated above, so an invalid id such as
                // `#99999` still fails closed.
                let body_ids = extract_hash_ids(&task.body);
                if !task_ids.iter().any(|id| body_ids.contains(id)) {
                    return false;
                }
            }
            if !owners.is_empty()
                && !task.owners.is_empty()
                && !owners.iter().any(|owner| task_owner_matches(task, owner))
            {
                return false;
            }
            return true;
        }
        HeadDelegation::None => {}
    }
    if item_typed && coverage_reference_validity(&task.body) != Some(true) {
        // Typed items require the covering task to validate its reference
        // explicitly; an omitted flag is not an implicit pass.
        return false;
    }
    // A declared task reference must name the task itself. Omitting it stays
    // valid because a dispatcher cannot know the sibling id before the mailbox
    // assigns it; a stale copied reference is rejected.
    if let Some(task_reference) = task_reference.as_deref() {
        let ids = coverage_reference_ids(task_reference);
        if ids.len() != 1 || ids[0] != task.id {
            return false;
        }
    }
    let task_covers = coverage_meta_list(&task.body, "covers");
    let task_names = |wanted: &str| {
        task_scope.as_deref() == Some(wanted) || task_covers.iter().any(|c| c == wanted)
    };
    if task_scope.is_some() || !task_covers.is_empty() {
        let names_item = task_names(item_id_low.as_str())
            || item_scope.as_deref().map(|scope| task_names(scope)).unwrap_or(false);
        if !names_item {
            return false;
        }
    } else if item_typed {
        return false;
    }
    if item_typed {
        // Item reference is optional: the dispatcher often cannot know the
        // sibling task id when the item is written. When declared, it must be
        // typed and name this task; when omitted, the task-side proof
        // (contract_id, environment, scope/covers, reference_valid=true) is
        // conclusive.
        if let Some(reference) = item_reference.as_deref() {
            let ids = coverage_reference_ids(reference);
            return !ids.is_empty() && ids.contains(&task.id);
        }
        return true;
    }
    // MR reference (#32739): an untyped item that names `!<iid>` is carried by
    // an active task citing the same MR even when neither side repeats the
    // item slug (`effective-off-arm-merged` / MR !1435 -> #17894/#32924).
    // Every `#id` cited in the item metadata must resolve to a known task so
    // an invalid reference (`#99999`) still fails closed; environment
    // conflicts and invalidated references were rejected above.
    let item_mr_text = format!(
        "{} {} {}",
        coverage_head_metadata(&item.head),
        item.owner,
        item.evidence
    );
    let item_mr_iids = extract_mr_iids(&item_mr_text);
    if !item_mr_iids.is_empty() {
        let cited = extract_hash_ids(&item_mr_text);
        if cited.iter().all(|id| ctx.known_task_ids.contains(id)) {
            let task_mr_iids = extract_mr_iids(&task.body);
            if item_mr_iids.iter().any(|iid| task_mr_iids.contains(iid)) {
                return true;
            }
        }
    }
    let ids = extract_hash_ids(item_ref_text);
    if !ids.is_empty() {
        return ids.contains(&task.id);
    }
    // A head summary `#<id>` normally never establishes a legacy reference,
    // but an explicit status-only annotation naming an active carrier
    // (`#28975（queued）`, #29695) binds this item to that active task.
    let head_ids = head_status_annotated_task_ids(&item.head);
    if !head_ids.is_empty() {
        return head_ids.contains(&task.id);
    }
    task_names_item_id(&task.body, &item_id_low)
        || task_topic_matches_item(&task.body, &item_id_low)
        || task_matches_item_normalized(&task.body, &item_id_low)
        || {
            // Indirect reference (#32639): an untyped item head cites known
            // task id(s) (`(env: #24911 @fd)`) and the active carrier body
            // references one of them (`#32962` continues `#24911`). Every cited
            // id must resolve to a known task id so invalid references
            // (`#99999`) fail closed; environment conflicts were rejected above.
            let cited = extract_hash_ids(&coverage_head_metadata(&item.head));
            !cited.is_empty()
                && cited.iter().all(|id| ctx.known_task_ids.contains(id))
                && {
                    let task_refs = extract_hash_ids(&task.body);
                    cited.iter().any(|id| task_refs.contains(id))
                }
        }
}

/// Typed dispatch metadata hint for one unowned contract item, extracted only
/// from the item's parenthesised metadata group and explicit owner/evidence
/// fields (never free-form summary prose).
fn contract_item_dispatch_hint(item: &ContractItem) -> String {
    let meta_text = format!(
        "{} {} {}",
        coverage_head_metadata(&item.head),
        item.owner,
        item.evidence
    );
    let mut parts: Vec<String> = Vec::new();
    for key in ["contract_id", "environment", "scope"] {
        if let Ok(Some(value)) = coverage_meta_scalar(&meta_text, key) {
            parts.push(format!("{}={}", key, value));
        }
    }
    if parts.is_empty() {
        item.id.clone()
    } else {
        format!("{} ({})", item.id, parts.join(" "))
    }
}

/// Pending-approval, watcher, inherited-approval, known-task, terminal-report,
/// and downstream context derived from the paginated thread readback. Empty
/// context preserves the pre-#28819 behavior for callers that only have active
/// tasks.
#[derive(Debug, Clone, Copy, Default)]
struct DeferralContext<'a> {
    approval_msg_ids: &'a [i64],
    watcher_task_ids: &'a [i64],
    terminal_report_ids: &'a [i64],
    queued_receipt_task_ids: &'a [i64],
    inherited_approval: Option<&'a InheritedApproval>,
    known_task_ids: &'a [i64],
    downstream_ready: bool,
    /// A done report in the thread registered a time-deferred `relay-wait`
    /// (`after:`). A time-window open item can then defer instead of escalating.
    time_deferred_wait: bool,
}

impl<'a> DeferralContext<'a> {
    fn empty() -> Self {
        Self {
            approval_msg_ids: &[],
            watcher_task_ids: &[],
            terminal_report_ids: &[],
            queued_receipt_task_ids: &[],
            inherited_approval: None,
            known_task_ids: &[],
            downstream_ready: false,
            time_deferred_wait: false,
        }
    }
}

/// True iff an open contract item is satisfied without further dispatch:
/// explicit human approval, a typed deferral, an external deferral (queued
/// `@lead` approval request, done-task async watcher, complete
/// `relay-approve` card), or a valid active carrier. This mirrors
/// `evaluate_open_contract_items_ctx` so the SOTA closure gate names only
/// genuinely unowned work (#24614).
fn open_contract_item_satisfied_ctx(
    item: &ContractItem,
    active_tasks: &[ActiveThreadTask],
    ctx: DeferralContext<'_>,
) -> bool {
    if item.human_approved {
        return true;
    }
    let matching: Vec<&ActiveThreadTask> = active_tasks
        .iter()
        .filter(|task| task_covers_contract_item_ctx(item, task, ctx))
        .collect();
    match item_deferral_kind_ctx(item, ctx) {
        Some(DeferralKind::ApprovalPending) => {
            !matching.is_empty() && matching.iter().all(|task| task_is_read_only(task))
        }
        Some(DeferralKind::ApprovalMessage)
        | Some(DeferralKind::WatcherTask)
        | Some(DeferralKind::ApprovalCard)
        | Some(DeferralKind::OperatorDeferred) => matching.iter().all(|task| task_is_read_only(task)),
        Some(DeferralKind::DownstreamBlocked)
        | Some(DeferralKind::ExternalOwner)
        | Some(DeferralKind::Unrecoverable)
        | Some(DeferralKind::TimeDeferred) => true,
        Some(DeferralKind::OutOfScope)
        | Some(DeferralKind::Unauthorized) => matching.is_empty(),
        None => !matching.is_empty(),
    }
}

fn unowned_open_contract_items_ctx<'a>(
    contract_items: &'a [ContractItem],
    active_tasks: &[ActiveThreadTask],
    ctx: DeferralContext<'_>,
) -> Vec<&'a ContractItem> {
    let mut unowned: Vec<&ContractItem> = Vec::new();
    let mut prior_open = false;
    let mut prior_all_satisfied = true;
    for item in contract_items.iter().filter(|item| !item.done) {
        let item_ctx = DeferralContext {
            downstream_ready: prior_open && prior_all_satisfied,
            ..ctx
        };
        let satisfied = open_contract_item_satisfied_ctx(item, active_tasks, item_ctx);
        if !satisfied {
            unowned.push(item);
            prior_all_satisfied = false;
        }
        prior_open = true;
    }
    unowned
}

fn unowned_open_contract_items<'a>(
    contract_items: &'a [ContractItem],
    active_tasks: &[ActiveThreadTask],
) -> Vec<&'a ContractItem> {
    unowned_open_contract_items_ctx(contract_items, active_tasks, DeferralContext::empty())
}

/// Unowned open items for an already-complete readback, using its queued
/// approval messages and done-task watchers so deferred items are not listed
/// as missing work. Cross-thread tasks are additional active carriers; they
/// never contribute cross-thread deferral ids, which stay thread-local.
fn unowned_open_contract_items_in_readback_with<'a>(
    contract_items: &'a [ContractItem],
    readback: &ThreadReadback,
    cross: Option<&CrossThreadReadback>,
) -> Vec<&'a ContractItem> {
    let approval_ids = readback.pending_approval_msg_ids();
    let watcher_ids = readback.watcher_task_ids();
    let terminal_report_ids = readback.terminal_deferral_report_ids();
    let inherited = readback.inherited_approval();
    let known_task_ids = readback.known_task_ids(cross);
    let queued_receipt_task_ids = readback.queued_receipt_task_ids();
    let ctx = DeferralContext {
        approval_msg_ids: &approval_ids,
        watcher_task_ids: &watcher_ids,
        terminal_report_ids: &terminal_report_ids,
        queued_receipt_task_ids: &queued_receipt_task_ids,
        inherited_approval: Some(&inherited),
        known_task_ids: &known_task_ids,
        downstream_ready: false,
        time_deferred_wait: readback.time_deferred_wait,
    };
    let active_tasks = merged_active_tasks(readback, cross);
    unowned_open_contract_items_ctx(contract_items, &active_tasks, ctx)
}

fn unowned_open_contract_items_in_readback<'a>(
    contract_items: &'a [ContractItem],
    readback: &ThreadReadback,
) -> Vec<&'a ContractItem> {
    unowned_open_contract_items_in_readback_with(contract_items, readback, None)
}

fn unowned_open_contract_items_in_readback_cross_thread<'a>(
    contract_items: &'a [ContractItem],
    readback: &ThreadReadback,
    cross: &CrossThreadReadback,
) -> Vec<&'a ContractItem> {
    unowned_open_contract_items_in_readback_with(contract_items, readback, Some(cross))
}

/// Precise contract-item coverage check. The executable specifications live in
/// the Flowkit harness layer at
/// `docs/samples/relay-acceptance-coverage-typed/RelayAcceptanceCoverageTyped.tla.ts`,
/// `docs/samples/relay-dedup-anchor-pagination/RelayDedupAnchorPagination.tla.ts`,
/// and `docs/samples/relay-dedup-approval-pending/RelayDedupApprovalPending.tla.ts`;
/// the normative in-tree grammar and matching rules live in
/// `docs/agent-runtime.md#acceptance-coverage-and-escalation-dedup`. This
/// predicate additionally enforces that documented grammar (#18508 / #24413 / #25165):
/// - `invReviewOnlyNotCoverage`: only active `task`s count (filtered in `parse_thread_active_work`).
/// - `invAllCoveredOpenNoEscalation` & `invPartialCoverageEscalates`: EVERY open contract item must be covered.
/// - `invInvalidReferenceEscalates`: an open item referencing `#<id>` is covered ONLY if that `#<id>` is active
///   and its task declares a valid reference; untyped text references never cover.
/// - `invEnvMismatchEscalates`: a covering task's environment bucket must not contradict the item's environment bucket.
/// - Typed `contract_id`, `scope`, and `covers` metadata must agree when present (#25165).
/// - Typed `deferral=approval-pending|out-of-scope|unauthorized` with explicit
///   `runnable_in_scope=false` keeps an item open without closing acceptance
///   (#22023 / #23598 / #23600). `approval-pending` requires an active
///   same-contract same-environment `read_only=true` carrier (the preflight
///   owner); any matching non-read-only carrier, missing carrier, covered
///   deferred item, untyped prose deferral, or `runnable_in_scope=true` item
///   retains escalation.
/// - Zero open items never fabricates coverage; an empty result means "no suppression".
/// - A queued `@lead` approval request referenced by an open item defers that
///   item without granting approval; a done task whose latest direct report
///   registered a fenced `relay-wait` defers an item that references it; a
///   complete ```relay-approve card bound to the item defers it as an operator
///   request; narrow operator-gate prose (owner/window designation, deployment
///   authorization, lifting an operator stop order) or `owner: operator`
///   defers an item as an operator gate (#29038). Every deferral keeps the item
///   open and never counts as approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeferralKind {
    ApprovalPending,
    OutOfScope,
    Unauthorized,
    ApprovalMessage,
    WatcherTask,
    ApprovalCard,
    OperatorDeferred,
    ExternalOwner,
    DownstreamBlocked,
    Unrecoverable,
    TimeDeferred,
}

/// True when `phrase` occurs as a standalone token: not glued to a metadata
/// key (`out-of-scope=`), a URL path/query (`.../out-of-scope`,
/// `?out-of-scope`), or an alphanumeric identifier. This keeps hyphenated
/// `key=value`-shaped notes and URLs from turning an executable item into a
/// deferral.
fn contains_standalone_phrase(text: &str, phrase: &str) -> bool {
    let hay = text.to_ascii_lowercase();
    let needle = phrase.to_ascii_lowercase();
    if needle.is_empty() {
        return false;
    }
    let blocked = |c: char| {
        c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '=' | '/' | '?' | '&' | '%')
    };
    let mut offset = 0usize;
    while let Some(rel) = hay[offset..].find(&needle) {
        let start = offset + rel;
        let end = start + needle.len();
        let before_ok = hay[..start].chars().next_back().map(|c| !blocked(c)).unwrap_or(true);
        let after_ok = hay[end..].chars().next().map(|c| !blocked(c)).unwrap_or(true);
        if before_ok && after_ok {
            return true;
        }
        offset = end;
    }
    false
}

/// Narrow prose that declares an operator approval is still pending. Generic
/// `等待操作员授权` stays actionable and escalates; `构建批准` is distinct from
/// the untyped `构建申请` request that must keep escalating.
fn text_operator_pending_approval(text: &str) -> bool {
    text.contains("操作员未确认")
        || text.contains("未确认候选身份")
        || text.contains("构建批准")
}

/// Narrow prose that declares an item out of the original task scope, e.g.
/// `按原任务范围保持 unknown`. Standalone English `out-of-scope` tokens are
/// accepted only away from `key=value` metadata and URL query parameters.
fn text_out_of_scope(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    if t.contains("按原任务范围保持")
        || t.contains("超出本次范围")
        || t.contains("不在本次范围")
        || t.contains("超出范围")
        || t.contains("范围外")
    {
        return true;
    }
    contains_standalone_phrase(t, "out-of-scope")
        || contains_standalone_phrase(t, "out of scope")
}

/// Recognize narrow prose that declares an operator-only gate for one item.
/// Generic `等待操作员授权` stays actionable and escalates; owner/window
/// designation, deployment authorization, human-authorization wording,
/// unresolved or lifted stop orders, pending candidate/build approval (#29279),
/// and standalone `operator-deferred` markers are operator gates
/// (#29038 / #29695).
fn text_operator_deferred(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let low = t.to_ascii_lowercase();
    if t.contains("操作员指定") || t.contains("待操作员指定") || t.contains("需操作员指定") {
        return true;
    }
    // Human-authorization wording carried over from the legacy gate (#29695).
    if t.contains("人工授权")
        || t.contains("人工审批")
        || t.contains("人工审核")
        || low.contains("human authorization")
        || low.contains("human approval")
    {
        return true;
    }
    if text_operator_pending_approval(t) {
        return true;
    }
    let has_operator = t.contains("操作员") || low.contains("operator");
    if has_operator && (t.contains("所有者") || low.contains("owner")) {
        return true;
    }
    if has_operator && (t.contains("窗口") || low.contains("window")) {
        return true;
    }
    // Paired owner/window designation without the literal `操作员`/`operator`
    // word (#29695: `所有者/窗口与 #13089 停令未解除`). Only the paired
    // designation matches so an unrelated `owner #N` plus `window` in free
    // prose cannot defer a covered item.
    if owner_window_designation(t, &low) {
        return true;
    }
    // Explicit unresolved stop order (`停令未解除`, `stop order not lifted`).
    let halt_word = t.contains("停令")
        || t.contains("停止令")
        || low.contains("stop order")
        || low.contains("stop-order")
        || low.contains("halt");
    let halt_unresolved = t.contains("未解除")
        || t.contains("未撤销")
        || t.contains("未取消")
        || t.contains("待解除")
        || t.contains("仍生效")
        || t.contains("仍有效")
        || low.contains("not lifted")
        || low.contains("unresolved")
        || low.contains("still in effect")
        || low.contains("still active");
    if halt_word && halt_unresolved {
        return true;
    }
    if t.contains("操作员停令") || low.contains("operator halt") || low.contains("operator stop order") {
        return true;
    }
    if (t.contains("解除") && (t.contains("停令") || t.contains("停止") || t.contains("暂停")))
        || (low.contains("lift") && (low.contains("stop") || low.contains("halt") || low.contains("pause")))
        || (low.contains("release") && (low.contains("stop order") || low.contains("halt")))
        || low.contains("stopped by operator")
    {
        return true;
    }
    if t.contains("获准部署") || t.contains("部署授权") || t.contains("批准部署") {
        return true;
    }
    if contains_standalone_phrase(t, "operator-deferred")
        || contains_standalone_phrase(t, "operator deferred")
    {
        return true;
    }
    false
}

/// Paired owner/window designation (for example `所有者/窗口`,
/// `所有者与窗口`, `owner/window`) that names an operator-gated scheduling
/// choice.
fn owner_window_designation(text: &str, low: &str) -> bool {
    const PAIRS: &[&str] = &[
        "所有者/窗口",
        "所有者 / 窗口",
        "所有者与窗口",
        "所有者和窗口",
        "所有者及窗口",
        "所有者、窗口",
        "所有者窗口",
        "owner/window",
        "owner / window",
        "owner-window",
        "owner and window",
        "owner & window",
    ];
    PAIRS.iter().any(|pair| text.contains(pair) || low.contains(pair))
}

/// Narrow prose that marks an item as blocked by an earlier open item in the
/// same contract (`阻塞于上两项`, `blocked by the above`). Only recognized while
/// every preceding open item is satisfied; otherwise the downstream item stays
/// actionable and escalates with its prerequisite (#32639).
fn text_downstream_blocked(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let low = t.to_ascii_lowercase();
    [
        "阻塞于上",
        "阻塞于前",
        "依赖上",
        "依赖前",
        "blocked by the above",
        "blocked on the above",
        "blocked by the previous",
        "blocked on the previous",
        "blocked by preceding",
        "blocked on preceding",
        "depends on the above",
        "depends on the previous",
    ]
    .iter()
    .any(|needle| t.contains(needle) || low.contains(needle))
}

/// Narrow prose that marks an item as deferred to a future time window, e.g.
/// `窗口 2026-12-24T23:30:00+08:00（15:30Z）结束后清理` or `window ends at
/// 15:30Z`. The wording alone never defers an item: the caller requires a
/// time-deferred `relay-wait` or an explicit owner task binding.
fn text_time_window_deferred(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let low = t.to_ascii_lowercase();
    let zh_window = t.contains("窗口")
        && (t.contains("结束后")
            || t.contains("结束时")
            || t.contains("窗口结束")
            || t.contains("窗口期结束")
            || t.contains("到期后")
            || t.contains("窗口后"));
    let en_window = low.contains("window")
        && (low.contains("window ends")
            || low.contains("window end")
            || low.contains("at window end")
            || low.contains("after the window")
            || low.contains("window closes"));
    zh_window || en_window
}

/// Narrow prose that marks an item as owned by an external party rather than
/// an executable Relay carrier (`external owner`, `external-owner`,
/// `外部所有者`) or as awaiting an external owner's response (`owner response
/// missing`). Generic `unknown` or `owner #N` never matches, so an unexplained
/// or merely cited item stays actionable and escalates (#32739 / #37397).
fn text_external_owner(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    t.contains("外部所有者")
        || t.contains("外部 owner")
        || contains_standalone_phrase(t, "external-owner")
        || contains_standalone_phrase(t, "external owner")
        || contains_standalone_phrase(t, "owner response missing")
        || contains_standalone_phrase(t, "owner reply missing")
        || contains_standalone_phrase(t, "owner did not respond")
        || contains_standalone_phrase(t, "owner did not reply")
        || contains_standalone_phrase(t, "owner unresponsive")
        || t.contains("所有者未回复")
        || t.contains("所有者无回复")
        || t.contains("所有者未回应")
        || t.contains("owner 未回复")
        || t.contains("owner 无回复")
        || t.contains("owner 未回应")
}

/// Narrow prose that marks an item as unrecoverable rather than actionable
/// (`原快照与 26 条查询不可恢复`). A bare `unknown` never matches, so an
/// unexplained unknown stays actionable and escalates (#32639).
fn text_unrecoverable(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let low = t.to_ascii_lowercase();
    [
        "不可恢复",
        "无法恢复",
        "不可找回",
        "无法找回",
        "不可复原",
        "unrecoverable",
        "irrecoverable",
    ]
    .iter()
    .any(|needle| t.contains(needle) || low.contains(needle))
}

/// True when an item declares typed dispatch metadata (`contract_id=`,
/// `environment=`, `scope=`, or `reference=`). Typed items stay actionable
/// unless they carry an explicit typed `deferral=`; free-form prose such as
/// `阻塞于上两项` or `不可恢复` must not defer them.
fn item_has_typed_metadata(item: &ContractItem) -> bool {
    let meta_text = format!(
        "{} {} {}",
        coverage_head_metadata(&item.head),
        item.owner,
        item.evidence
    );
    ["contract_id", "environment", "scope", "reference"]
        .iter()
        .any(|key| !coverage_meta_values(&meta_text, key).is_empty())
}

/// True when an open item is downstream-blocked by earlier open items.
fn item_downstream_blocked(item: &ContractItem) -> bool {
    let head_text = item.head.strip_prefix(&item.id).unwrap_or(&item.head);
    let item_text = format!("{} {} {}", head_text, item.owner, item.evidence);
    text_downstream_blocked(&item_text)
}

/// True when an open item declares an external owner via an explicit `owner:`
/// field or narrow external-owner prose. The item id is stripped before prose
/// matching so an id such as `external-owner-sync` cannot self-classify.
fn item_external_owner(item: &ContractItem) -> bool {
    let owner_low = item.owner.trim().to_ascii_lowercase();
    if matches!(
        owner_low.as_str(),
        "external-owner" | "external owner" | "外部所有者" | "外部 owner"
    ) {
        return true;
    }
    let head_text = item.head.strip_prefix(&item.id).unwrap_or(&item.head);
    let item_text = format!("{} {} {}", head_text, item.owner, item.evidence);
    text_external_owner(&item_text)
}

/// True when an open item is explicitly unrecoverable rather than actionable.
fn item_unrecoverable(item: &ContractItem) -> bool {
    let head_text = item.head.strip_prefix(&item.id).unwrap_or(&item.head);
    let item_text = format!("{} {} {}", head_text, item.owner, item.evidence);
    text_unrecoverable(&item_text)
}

/// True when an open item declares a future time-window deferral via narrow
/// window-end prose. The item id is stripped before matching.
fn item_time_window_deferred(item: &ContractItem) -> bool {
    let head_text = item.head.strip_prefix(&item.id).unwrap_or(&item.head);
    let item_text = format!("{} {} {}", head_text, item.owner, item.evidence);
    text_time_window_deferred(&item_text)
}

/// True when an open item is operator-deferred by an explicit `owner:` field
/// or narrow operator-gate prose. The item id is stripped before prose matching
/// so an id such as `operator-window-sync` cannot self-classify.
fn item_operator_deferred(item: &ContractItem) -> bool {
    let owner_low = item.owner.trim().to_ascii_lowercase();
    if matches!(
        owner_low.as_str(),
        "operator" | "操作员" | "human" | "resource-owner" | "资源所有者"
    ) {
        return true;
    }
    let head_text = item.head.strip_prefix(&item.id).unwrap_or(&item.head);
    let item_text = format!("{} {} {}", head_text, item.owner, item.evidence);
    text_operator_deferred(&item_text)
}

/// True when an open item declares itself out of the original task scope via
/// narrow prose. The item id is stripped before prose matching.
fn item_out_of_scope(item: &ContractItem) -> bool {
    let head_text = item.head.strip_prefix(&item.id).unwrap_or(&item.head);
    let item_text = format!("{} {} {}", head_text, item.owner, item.evidence);
    text_out_of_scope(&item_text)
}

/// Environment signature for inherited-approval matching. Typed
/// `environment=` wins; otherwise the explicit `env:` head label is normalized
/// through the same allowlist so `env: prod` and `environment=prod` agree and
/// `env: prod` never matches `env: scm`. A missing signature is `None` and
/// only matches another missing signature (fail closed on one-sided hints).
fn item_env_signature(item: &ContractItem) -> Option<String> {
    let meta_text = format!(
        "{} {} {}",
        coverage_head_metadata(&item.head),
        item.owner,
        item.evidence
    );
    if let Ok(Some(typed)) = coverage_meta_scalar(&meta_text, "environment") {
        return Some(typed_env_bucket(&typed));
    }
    let hint = coverage_head_env_hint(&item.head);
    if !hint.is_empty() {
        return Some(typed_env_bucket(&hint));
    }
    coverage_env_bucket(&format!("{} {}", item.owner, item.evidence))
}

/// True iff an open item inherits a pending `relay-approve` card from a
/// same-task-chain or thread-ancestor report. Inheritance never grants
/// approval: it only selects `DeferralKind::ApprovalCard` so the item stays
/// open as operator-deferred. Rules (fail closed):
/// - the item must reference the ancestor report id when it carries any `#id`
///   reference (an invalid `#99999` reference never inherits);
/// - the ancestor report must expose an open item with the same id and
///   compatible environment, or a complete card bound to the item id; or a
///   pending-approval phrase (`构建批准` / `操作员未确认候选身份`) plus an
///   ancestor open item in the same environment when the id was renamed.
fn item_inherits_pending_approval(item: &ContractItem, inherited: &InheritedApproval) -> bool {
    if inherited.reports.is_empty() {
        return false;
    }
    let ref_text = format!("{} {} {}", item.head, item.owner, item.evidence);
    let refs = extract_hash_ids(&ref_text);
    let item_env = item_env_signature(item);
    let head_text = item.head.strip_prefix(&item.id).unwrap_or(&item.head);
    let pending_marker = text_operator_pending_approval(&format!(
        "{} {} {}",
        head_text, item.owner, item.evidence
    ));
    for report in &inherited.reports {
        if !refs.is_empty() && !refs.contains(&report.id) {
            continue;
        }
        if report.items.iter().any(|ancestor| {
            !ancestor.done
                && ancestor.id == item.id
                && item_env_signature(ancestor) == item_env
        }) {
            return true;
        }
        if report.card_items.iter().any(|card_item| card_item == &item.id) {
            return true;
        }
        if pending_marker
            && report
                .items
                .iter()
                .any(|ancestor| !ancestor.done && item_env_signature(ancestor) == item_env)
        {
            return true;
        }
    }
    false
}

/// Typed or external deferral for one open item. Typed `deferral=` requires
/// explicit `runnable_in_scope=false`; missing, prose-only, malformed,
/// placeholder, or conflicting typed values keep the item actionable (fail
/// closed). External deferrals require an explicit reference to a queued
/// `@lead` approval message or a done-task watcher, or a complete bound
/// `relay-approve` card; generic prose alone never defers. Narrow
/// operator-gate prose and explicit `owner: operator` defer an item as
/// `OperatorDeferred` (#29038).
fn item_deferral_kind_ctx(item: &ContractItem, ctx: DeferralContext<'_>) -> Option<DeferralKind> {
    if item.human_approved {
        return None;
    }
    let item_meta_text = format!(
        "{} {} {}",
        coverage_head_metadata(&item.head),
        item.owner,
        item.evidence
    );
    if !coverage_meta_values(&item_meta_text, "deferral").is_empty() {
        let Ok(Some(raw)) = coverage_meta_scalar(&item_meta_text, "deferral") else {
            return None;
        };
        let kind = match raw.as_str() {
            "approval-pending" => DeferralKind::ApprovalPending,
            "out-of-scope" => DeferralKind::OutOfScope,
            "unauthorized" => DeferralKind::Unauthorized,
            _ => return None,
        };
        if matches!(coverage_meta_bool(&item_meta_text, "runnable_in_scope"), Ok(Some(false))) {
            return Some(kind);
        }
        return None;
    }
    if item.approval_card {
        return Some(DeferralKind::ApprovalCard);
    }
    if let Some(inherited) = ctx.inherited_approval {
        if item_inherits_pending_approval(item, inherited) {
            return Some(DeferralKind::ApprovalCard);
        }
    }
    // Scan the full item head plus owner/evidence for external references:
    // #28819 keeps the watcher id in the free-form head tail
    // (`— #22693 无归档指针`), outside the parenthesised metadata group.
    let ref_text = format!("{} {} {}", item.head, item.owner, item.evidence);
    let refs = extract_hash_ids(&ref_text);
    if refs.iter().any(|id| ctx.approval_msg_ids.contains(id)) {
        // An explicit task delegation that names at least one known task owner
        // keeps task coverage (#37397): the pending approval id is one owner
        // among several, not the sole gate. An item that cites approval ids
        // alone (or has no delegation clause) still defers as ApprovalMessage.
        let delegated_to_known_task = match coverage_head_delegation(&item.head) {
            HeadDelegation::Valid { task_ids, .. } => task_ids
                .iter()
                .any(|id| ctx.known_task_ids.contains(id) && !ctx.approval_msg_ids.contains(id)),
            _ => false,
        };
        if !delegated_to_known_task {
            return Some(DeferralKind::ApprovalMessage);
        }
    }
    if refs.iter().any(|id| {
        ctx.watcher_task_ids.contains(id) || ctx.terminal_report_ids.contains(id)
    }) {
        return Some(DeferralKind::WatcherTask);
    }
    if item_out_of_scope(item) {
        return Some(DeferralKind::OutOfScope);
    }
    if !item_has_typed_metadata(item) {
        if item_external_owner(item) {
            return Some(DeferralKind::ExternalOwner);
        }
        if item_unrecoverable(item) {
            return Some(DeferralKind::Unrecoverable);
        }
        if ctx.time_deferred_wait && item_time_window_deferred(item) {
            return Some(DeferralKind::TimeDeferred);
        }
        if ctx.downstream_ready && item_downstream_blocked(item) {
            return Some(DeferralKind::DownstreamBlocked);
        }
    }
    if item_operator_deferred(item) {
        return Some(DeferralKind::OperatorDeferred);
    }
    None
}

/// Only an explicit `read_only=true` active carrier may own an approval-pending
/// item's read-only preflight. Missing, false, malformed, or placeholder flags
/// keep the carrier non-read-only.
fn task_is_read_only(task: &ActiveThreadTask) -> bool {
    matches!(coverage_meta_bool(&task.body, "read_only"), Ok(Some(true)))
}

/// Queued `@lead` approval-request ids referenced by open items whose deferral
/// is a resource-owner approval message. Listed separately from execution
/// coverage: these ids never enter `covered_by`.
fn pending_resource_owner_ids(
    contract_items: &[ContractItem],
    readback: &ThreadReadback,
) -> Vec<i64> {
    let approval_ids = readback.pending_approval_msg_ids();
    let watcher_ids = readback.watcher_task_ids();
    let terminal_report_ids = readback.terminal_deferral_report_ids();
    let inherited = readback.inherited_approval();
    let known_task_ids = readback.known_task_ids(None);
    let queued_receipt_task_ids = readback.queued_receipt_task_ids();
    let ctx = DeferralContext {
        approval_msg_ids: &approval_ids,
        watcher_task_ids: &watcher_ids,
        terminal_report_ids: &terminal_report_ids,
        queued_receipt_task_ids: &queued_receipt_task_ids,
        inherited_approval: Some(&inherited),
        known_task_ids: &known_task_ids,
        downstream_ready: false,
        time_deferred_wait: readback.time_deferred_wait,
    };
    let mut ids: Vec<i64> = Vec::new();
    for item in contract_items.iter().filter(|item| !item.done) {
        if !matches!(
            item_deferral_kind_ctx(item, ctx),
            Some(DeferralKind::ApprovalMessage)
        ) {
            continue;
        }
        let ref_text = format!("{} {} {}", item.head, item.owner, item.evidence);
        for id in extract_hash_ids(&ref_text) {
            if approval_ids.contains(&id) && !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

fn resource_owner_pending_note(ids: &[i64]) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    let list: Vec<String> = ids.iter().map(|id| format!("#{}", id)).collect();
    Some(format!(
        "resource-owner pending (not execution coverage): {}",
        list.join(", ")
    ))
}

/// Per-item acceptance classification. `covered` means an active (queued or
/// running) task carries the item; `external-owner` means a queued `@lead`
/// approval request or complete operator gate owns it; `downstream` means a
/// done task registered an async `relay-wait` report; `deferred` covers typed
/// out-of-scope/unauthorized deferrals; `human-approved` is an explicit
/// structured operator blocker; `uncovered` is actionable and keeps escalation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenItemDisposition {
    class: &'static str,
    covered_ids: Vec<i64>,
    external_ids: Vec<i64>,
    deferred: bool,
}

impl OpenItemDisposition {
    fn uncovered() -> Self {
        Self { class: "uncovered", covered_ids: Vec::new(), external_ids: Vec::new(), deferred: false }
    }
}

fn classify_open_contract_item_ctx(
    item: &ContractItem,
    active_tasks: &[ActiveThreadTask],
    ctx: DeferralContext<'_>,
) -> OpenItemDisposition {
    if item.human_approved {
        // A valid structured ```relay-blocker human-authorization block bound
        // to `item:<id>` keeps the item open without an active carrier
        // (#22591 / #23693 / #23695). It never closes the item.
        return OpenItemDisposition {
            class: "human-approved",
            covered_ids: Vec::new(),
            external_ids: Vec::new(),
            deferred: false,
        };
    }
    let matching: Vec<&ActiveThreadTask> = active_tasks
        .iter()
        .filter(|task| task_covers_contract_item_ctx(item, task, ctx))
        .collect();
    let matching_ids: Vec<i64> = matching.iter().map(|task| task.id).collect();
    let item_refs = || extract_hash_ids(&format!("{} {} {}", item.head, item.owner, item.evidence));
    match item_deferral_kind_ctx(item, ctx) {
        Some(DeferralKind::ApprovalPending) => {
            // Preflight must be owned by an active same-contract
            // same-environment read-only task. A matching non-read-only
            // carrier is a contradiction, and a missing carrier leaves
            // executable preflight unowned; both retain escalation.
            let read_only: Vec<i64> = matching
                .iter()
                .copied()
                .filter(|task| task_is_read_only(task))
                .map(|task| task.id)
                .collect();
            if read_only.is_empty() || read_only.len() != matching.len() {
                return OpenItemDisposition::uncovered();
            }
            OpenItemDisposition {
                class: "covered",
                covered_ids: read_only,
                external_ids: Vec::new(),
                deferred: true,
            }
        }
        Some(DeferralKind::ApprovalMessage) => {
            // External/human-only deferral: the item stays open with no
            // carrier, or with read-only preflight carriers only. A matching
            // non-read-only carrier contradicts the pending approval and fails
            // closed.
            if matching.iter().any(|task| !task_is_read_only(task)) {
                return OpenItemDisposition::uncovered();
            }
            let external_ids: Vec<i64> = item_refs()
                .into_iter()
                .filter(|id| ctx.approval_msg_ids.contains(id))
                .collect();
            OpenItemDisposition {
                class: "external-owner",
                covered_ids: matching_ids,
                external_ids,
                deferred: true,
            }
        }
        Some(DeferralKind::WatcherTask) => {
            if matching.iter().any(|task| !task_is_read_only(task)) {
                return OpenItemDisposition::uncovered();
            }
            let external_ids: Vec<i64> = item_refs()
                .into_iter()
                .filter(|id| {
                    ctx.watcher_task_ids.contains(id)
                        || ctx.terminal_report_ids.contains(id)
                })
                .collect();
            OpenItemDisposition {
                class: "downstream",
                covered_ids: matching_ids,
                external_ids,
                deferred: true,
            }
        }
        Some(DeferralKind::ApprovalCard) | Some(DeferralKind::OperatorDeferred) => {
            if matching.iter().any(|task| !task_is_read_only(task)) {
                return OpenItemDisposition::uncovered();
            }
            OpenItemDisposition {
                class: "external-owner",
                covered_ids: matching_ids,
                external_ids: Vec::new(),
                deferred: true,
            }
        }
        Some(DeferralKind::DownstreamBlocked) => {
            // Blocked by earlier open items: valid only while every preceding
            // open item is satisfied. An active carrier still owns the item;
            // without a carrier the item stays open as downstream-deferred.
            match matching.first() {
                Some(task) => OpenItemDisposition {
                    class: "covered",
                    covered_ids: vec![task.id],
                    external_ids: Vec::new(),
                    deferred: false,
                },
                None => OpenItemDisposition {
                    class: "downstream",
                    covered_ids: Vec::new(),
                    external_ids: Vec::new(),
                    deferred: true,
                },
            }
        }
        Some(DeferralKind::ExternalOwner) => {
            // External-owner prose defers only an unowned item; an active
            // carrier that explicitly names the item still owns it.
            match matching.first() {
                Some(task) => OpenItemDisposition {
                    class: "covered",
                    covered_ids: vec![task.id],
                    external_ids: Vec::new(),
                    deferred: false,
                },
                None => OpenItemDisposition {
                    class: "external-owner",
                    covered_ids: Vec::new(),
                    external_ids: Vec::new(),
                    deferred: true,
                },
            }
        }
        Some(DeferralKind::Unrecoverable) => {
            // Unrecoverable prose defers only an unowned item; an active
            // carrier that explicitly names the item still owns it.
            match matching.first() {
                Some(task) => OpenItemDisposition {
                    class: "covered",
                    covered_ids: vec![task.id],
                    external_ids: Vec::new(),
                    deferred: false,
                },
                None => OpenItemDisposition {
                    class: "deferred",
                    covered_ids: Vec::new(),
                    external_ids: Vec::new(),
                    deferred: true,
                },
            }
        }
        Some(DeferralKind::TimeDeferred) => {
            // A future time window with a registered time-deferred relay-wait
            // defers only an unowned item; an active carrier still owns it.
            match matching.first() {
                Some(task) => OpenItemDisposition {
                    class: "covered",
                    covered_ids: vec![task.id],
                    external_ids: Vec::new(),
                    deferred: false,
                },
                None => OpenItemDisposition {
                    class: "deferred",
                    covered_ids: Vec::new(),
                    external_ids: Vec::new(),
                    deferred: true,
                },
            }
        }
        Some(DeferralKind::OutOfScope) | Some(DeferralKind::Unauthorized) => {
            // out-of-scope / unauthorized: the item stays open without a
            // carrier, but an active carrier claiming it is a contradiction.
            if !matching.is_empty() {
                return OpenItemDisposition::uncovered();
            }
            OpenItemDisposition {
                class: "deferred",
                covered_ids: Vec::new(),
                external_ids: Vec::new(),
                deferred: true,
            }
        }
        None => match matching.first() {
            Some(task) => OpenItemDisposition {
                class: "covered",
                covered_ids: vec![task.id],
                external_ids: Vec::new(),
                deferred: false,
            },
            None => {
                // A settled subtask whose delegation callback receipt is still
                // queued satisfies the item it was explicitly delegated to: the
                // work already ran and the parent has not processed the receipt
                // yet, so escalating would duplicate dispatch.
                let receipt_covered: Vec<i64> = match coverage_head_delegation(&item.head) {
                    HeadDelegation::Valid { task_ids, .. } => task_ids
                        .into_iter()
                        .filter(|id| ctx.queued_receipt_task_ids.contains(id))
                        .collect(),
                    _ => Vec::new(),
                };
                if receipt_covered.is_empty() {
                    OpenItemDisposition::uncovered()
                } else {
                    OpenItemDisposition {
                        class: "covered",
                        covered_ids: receipt_covered,
                        external_ids: Vec::new(),
                        deferred: false,
                    }
                }
            }
        },
    }
}

/// Satisfied open-item summary: `covered_by` lists active carrier ids that own
/// actionable items or read-only approval-pending preflight; `deferred` lists
/// typed-deferred item ids that stay open. `None` means at least one open item
/// is unowned, contradicted, or otherwise not satisfied.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenItemCoverage {
    covered_by: Vec<i64>,
    deferred: Vec<String>,
}

fn evaluate_open_contract_items_ctx(
    contract_items: &[ContractItem],
    active_tasks: &[ActiveThreadTask],
    ctx: DeferralContext<'_>,
) -> Option<OpenItemCoverage> {
    let open_items: Vec<&ContractItem> = contract_items.iter().filter(|i| !i.done).collect();
    if open_items.is_empty() {
        return None;
    }
    let mut coverage = OpenItemCoverage { covered_by: Vec::new(), deferred: Vec::new() };
    let mut prior_open = false;
    let mut prior_all_satisfied = true;
    for item in open_items {
        let item_ctx = DeferralContext {
            downstream_ready: prior_open && prior_all_satisfied,
            ..ctx
        };
        let disposition = classify_open_contract_item_ctx(item, active_tasks, item_ctx);
        if disposition.class == "uncovered" {
            return None;
        }
        for id in disposition.covered_ids {
            if !coverage.covered_by.contains(&id) {
                coverage.covered_by.push(id);
            }
        }
        if disposition.deferred {
            coverage.deferred.push(item.id.clone());
        }
        prior_open = true;
    }
    Some(coverage)
}

/// Per-item classification over a complete readback. Used for escalation notes
/// and tests so covered / external-owner / downstream obligations are visible
/// without closing any open item.
fn classify_open_contract_items(
    contract_items: &[ContractItem],
    readback: &ThreadReadback,
) -> Vec<(String, OpenItemDisposition)> {
    let approval_ids = readback.pending_approval_msg_ids();
    let watcher_ids = readback.watcher_task_ids();
    let terminal_report_ids = readback.terminal_deferral_report_ids();
    let inherited = readback.inherited_approval();
    let known_task_ids = readback.known_task_ids(None);
    let queued_receipt_task_ids = readback.queued_receipt_task_ids();
    let ctx = DeferralContext {
        approval_msg_ids: &approval_ids,
        watcher_task_ids: &watcher_ids,
        terminal_report_ids: &terminal_report_ids,
        queued_receipt_task_ids: &queued_receipt_task_ids,
        inherited_approval: Some(&inherited),
        known_task_ids: &known_task_ids,
        downstream_ready: false,
        time_deferred_wait: readback.time_deferred_wait,
    };
    contract_items
        .iter()
        .filter(|item| !item.done)
        .map(|item| {
            (
                item.id.clone(),
                classify_open_contract_item_ctx(item, &readback.active_tasks, ctx),
            )
        })
        .collect()
}

fn coverage_classification_summary(
    contract_items: &[ContractItem],
    readback: &ThreadReadback,
) -> String {
    classify_open_contract_items(contract_items, readback)
        .into_iter()
        .map(|(id, disposition)| {
            let ids = if !disposition.external_ids.is_empty() {
                disposition.external_ids
            } else {
                disposition.covered_ids
            };
            if ids.is_empty() {
                format!("{}={}", id, disposition.class)
            } else {
                let refs: Vec<String> = ids.iter().map(|value| format!("#{}", value)).collect();
                format!("{}={}({})", id, disposition.class, refs.join(","))
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn evaluate_open_contract_items(
    contract_items: &[ContractItem],
    active_tasks: &[ActiveThreadTask],
) -> Option<OpenItemCoverage> {
    let known_task_ids: Vec<i64> = active_tasks.iter().map(|task| task.id).collect();
    evaluate_open_contract_items_ctx(
        contract_items,
        active_tasks,
        DeferralContext { known_task_ids: &known_task_ids, ..DeferralContext::empty() },
    )
}

/// Per-open-item classification used by replay evidence and SOTA closure:
/// `covered` (active carrier owns it), `operator-deferred` (typed, external,
/// operator-gate, out-of-scope, or inherited pending approval; never closed),
/// or `uncovered` (missing carrier, contradiction, invalid reference, wrong
/// environment, promoted item, or failed lookup). Mirrors
/// `evaluate_open_contract_items_ctx` per item.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenItemClassification {
    id: String,
    label: &'static str,
    carriers: Vec<i64>,
}

fn classify_open_contract_items_ctx(
    contract_items: &[ContractItem],
    active_tasks: &[ActiveThreadTask],
    ctx: DeferralContext<'_>,
) -> Vec<OpenItemClassification> {
    let mut out = Vec::new();
    let mut prior_open = false;
    let mut prior_all_satisfied = true;
    for item in contract_items.iter().filter(|item| !item.done) {
        let item_ctx = DeferralContext {
            downstream_ready: prior_open && prior_all_satisfied,
            ..ctx
        };
        let disposition = classify_open_contract_item_ctx(item, active_tasks, item_ctx);
        if disposition.class == "uncovered" {
            prior_all_satisfied = false;
        }
        let label = if disposition.class == "uncovered" {
            "uncovered"
        } else if disposition.deferred {
            "operator-deferred"
        } else if disposition.class == "covered" {
            "covered"
        } else {
            "operator-deferred"
        };
        out.push(OpenItemClassification {
            id: item.id.clone(),
            label,
            carriers: disposition.covered_ids,
        });
        prior_open = true;
    }
    out
}

/// Classification for an already-fetched readback. An incomplete or
/// unavailable readback cannot prove any active carrier or inherited pending
/// approval, so it classifies against an empty thread (text-declared
/// out-of-scope/operator items still classify as `operator-deferred`) while
/// `evaluate_acceptance_coverage` independently fails closed on lookup state.
fn classify_contract_items_in_readback(
    contract_items: &[ContractItem],
    readback: &ThreadReadback,
) -> Vec<OpenItemClassification> {
    if !readback.is_complete() {
        return classify_open_contract_items_ctx(contract_items, &[], DeferralContext::empty());
    }
    let approval_ids = readback.pending_approval_msg_ids();
    let watcher_ids = readback.watcher_task_ids();
    let terminal_report_ids = readback.terminal_deferral_report_ids();
    let inherited = readback.inherited_approval();
    let known_task_ids = readback.known_task_ids(None);
    let queued_receipt_task_ids = readback.queued_receipt_task_ids();
    let ctx = DeferralContext {
        approval_msg_ids: &approval_ids,
        watcher_task_ids: &watcher_ids,
        terminal_report_ids: &terminal_report_ids,
        queued_receipt_task_ids: &queued_receipt_task_ids,
        inherited_approval: Some(&inherited),
        known_task_ids: &known_task_ids,
        downstream_ready: false,
        time_deferred_wait: readback.time_deferred_wait,
    };
    classify_open_contract_items_ctx(contract_items, &readback.active_tasks, ctx)
}

fn all_open_contract_items_covered(
    contract_items: &[ContractItem],
    active_tasks: &[ActiveThreadTask],
) -> Vec<i64> {
    evaluate_open_contract_items(contract_items, active_tasks)
        .map(|coverage| coverage.covered_by)
        .unwrap_or_default()
}

/// Coverage may suppress escalation only when open contract items are the sole
/// pending obligation. `all_open_contract_items_covered` returns `Vec::new()`
/// unless every open item matched, so a non-empty `covered_by` means full
/// coverage. `env_scope_gap` is only produced when no contract items exist
/// today, but the explicit guard keeps the obligation split correct if that
/// detector broadens.
fn coverage_suppression_eligible(
    open_contract_items: usize,
    incomplete_successor: Option<&str>,
    env_scope_gap: Option<&str>,
    covered_by: &[i64],
) -> bool {
    open_contract_items > 0
        && incomplete_successor.is_none()
        && env_scope_gap.is_none()
        && !covered_by.is_empty()
}

/// Parse a successor value only when it is a pure `#<id>` list separated by
/// commas, semicolons, or whitespace. Prose, placeholders, or partial tokens
/// fail closed so an incidental `#<id>` never resolves a carrier (#23693).
fn successor_hash_ids(text: &str) -> Option<Vec<i64>> {
    let mut ids: Vec<i64> = Vec::new();
    let mut token = String::new();
    let flush = |token: &mut String, ids: &mut Vec<i64>| -> bool {
        if token.is_empty() { return true; }
        let raw = token.trim().to_string();
        token.clear();
        let Some(digits) = raw.strip_prefix('#') else { return false; };
        if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) { return false; }
        let Ok(id) = digits.parse::<i64>() else { return false; };
        if id <= 0 { return false; }
        if !ids.contains(&id) { ids.push(id); }
        true
    };
    for c in text.chars() {
        if c.is_whitespace() || matches!(c, ',' | ';') {
            if !flush(&mut token, &mut ids) { return None; }
        } else {
            token.push(c);
        }
    }
    if !flush(&mut token, &mut ids) { return None; }
    if ids.is_empty() { None } else { Some(ids) }
}

/// True when a parenthesised annotation contains only task-status tokens
/// (for example `queued @flowkit, existing` or `运行中`). Agent handles are
/// ignored; any prose token makes the annotation non-status.
fn annotation_is_status_only(annotation: &str) -> bool {
    let mut saw_status = false;
    for raw in annotation.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；' | '/' | '|' | '、')
    }) {
        let token = raw
            .trim()
            .trim_matches(|c: char| matches!(c, '`' | '*' | '(' | ')' | '（' | '）' | '[' | ']'));
        if token.is_empty() || token.starts_with('@') {
            continue;
        }
        let low = token.to_ascii_lowercase();
        if !annotation_status_token(&low) {
            return false;
        }
        saw_status = true;
    }
    saw_status
}

fn annotation_status_token(low: &str) -> bool {
    matches!(
        low,
        "queued"
            | "running"
            | "active"
            | "existing"
            | "open"
            | "pending"
            | "in_progress"
            | "in-progress"
            | "已排队"
            | "排队"
            | "运行中"
            | "活跃"
            | "既有"
            | "已存在"
            | "进行中"
            | "待执行"
            | "执行中"
    )
}

/// True when a parenthesised successor annotation explicitly records an
/// already-existing authorized successor (`pre-existing authorized successor;
/// no duplicate created`), not an unresolved prose obligation. It never
/// replaces the active/external carrier check: the referenced ids still must
/// resolve to active carriers, pending approvals, watchers, or queued receipts.
fn annotation_is_existing_successor(annotation: &str) -> bool {
    let low = annotation.to_ascii_lowercase();
    if ["等待", "waiting", "blocked", "pending", "待授权", "待审批"]
        .iter()
        .any(|marker| low.contains(marker))
    {
        return false;
    }
    if ["pre-existing", "preexisting", "authorized successor", "no duplicate", "既有", "已存在"]
        .iter()
        .any(|marker| low.contains(marker))
    {
        return true;
    }
    low.split(|c: char| !c.is_ascii_alphanumeric()).any(|token| token == "existing")
}

/// True when an annotation names an active carrier state (`queued`, `running`,
/// ...), as opposed to merely `existing`/`pending`.
fn annotation_names_active_state(annotation: &str) -> bool {
    annotation
        .split(|c: char| {
            c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；' | '/' | '|' | '、')
        })
        .any(|raw| {
            let token = raw
                .trim()
                .trim_matches(|c: char| matches!(c, '`' | '*' | '(' | ')' | '（' | '）' | '[' | ']'));
            if token.is_empty() || token.starts_with('@') {
                return false;
            }
            matches!(
                token.to_ascii_lowercase().as_str(),
                "queued"
                    | "running"
                    | "active"
                    | "in_progress"
                    | "in-progress"
                    | "已排队"
                    | "排队"
                    | "运行中"
                    | "活跃"
                    | "进行中"
                    | "待执行"
                    | "执行中"
            )
        })
}

/// Active-carrier references written as `#<id>（queued）` / `#<id> (running)`
/// in an item head. A head reference counts only when its parenthesised
/// annotation is status-only and names an active state, so unrelated `#N`
/// mentions or prose annotations never establish coverage.
fn head_status_annotated_task_ids(head: &str) -> Vec<i64> {
    let chars: Vec<char> = head.chars().collect();
    let mut ids: Vec<i64> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] != '#' {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut j = start;
        while j < chars.len() && chars[j].is_ascii_digit() {
            j += 1;
        }
        if j == start {
            i += 1;
            continue;
        }
        let digits: String = chars[start..j].iter().collect();
        let Ok(id) = digits.parse::<i64>() else {
            i = j;
            continue;
        };
        let mut k = j;
        while k < chars.len() && chars[k].is_whitespace() {
            k += 1;
        }
        if id <= 0 || k >= chars.len() || !matches!(chars[k], '(' | '（') {
            i = j;
            continue;
        }
        let mut depth = 0usize;
        let mut ann = String::new();
        let mut closed = false;
        while k < chars.len() {
            let c = chars[k];
            if matches!(c, '(' | '（') {
                depth += 1;
                if depth > 1 {
                    ann.push(c);
                }
            } else if matches!(c, ')' | '）') {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                if depth == 0 {
                    closed = true;
                    k += 1;
                    break;
                }
                ann.push(c);
            } else {
                ann.push(c);
            }
            k += 1;
        }
        if closed && annotation_is_status_only(&ann) && annotation_names_active_state(&ann) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        i = if k > i { k } else { i + 1 };
    }
    ids
}

/// Parse an annotated successor list such as
/// `#17105（配对采样，等 #18532）；#22693（DCDN 原语料）` (#28819). Each entry
/// is `#<id>` optionally followed by a parenthesised annotation; ids inside
/// annotations are collected too. An unclosed final annotation is tolerated
/// because `parse_successor_declaration` strips the trailing closing paren
/// from the declared value. Status-only annotations such as
/// `#28975 (queued @flowkit, existing)` (#29695) are carrier status, not
/// prose, and do not require an external approval/watcher id. Prose outside
/// annotations, placeholders, or unbalanced groups fail closed. Returns
/// `(ids, annotated)`.
fn parse_successor_entries(text: &str) -> Option<(Vec<i64>, bool)> {
    if let Some(ids) = successor_hash_ids(text) {
        return Some((ids, false));
    }
    let chars: Vec<char> = text.chars().collect();
    let is_sep = |c: char| c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；' | '、');
    let mut ids: Vec<i64> = Vec::new();
    let mut annotated = false;
    let push_id = |id: i64, ids: &mut Vec<i64>| {
        if id > 0 && !ids.contains(&id) {
            ids.push(id);
        }
    };
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && is_sep(chars[i]) {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] != '#' {
            return None;
        }
        i += 1;
        let start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let digits: String = chars[start..i].iter().collect();
        let id = digits.parse::<i64>().ok()?;
        if id <= 0 {
            return None;
        }
        push_id(id, &mut ids);
        let mut k = i;
        while k < chars.len() && chars[k].is_whitespace() {
            k += 1;
        }
        if k < chars.len() && matches!(chars[k], '(' | '（') {
            i = k;
            let mut stack: Vec<char> = Vec::new();
            let mut ann = String::new();
            let mut closed = false;
            while i < chars.len() {
                let c = chars[i];
                if c == '(' {
                    stack.push(')');
                    if stack.len() > 1 {
                        ann.push(c);
                    }
                } else if c == '（' {
                    stack.push('）');
                    if stack.len() > 1 {
                        ann.push(c);
                    }
                } else if c == ')' || c == '）' {
                    let Some(expected) = stack.pop() else { return None; };
                    if c != expected {
                        return None;
                    }
                    if stack.is_empty() {
                        closed = true;
                        i += 1;
                        break;
                    }
                    ann.push(c);
                } else {
                    ann.push(c);
                }
                i += 1;
            }
            if !closed && stack.len() != 1 {
                return None;
            }
            if !annotation_is_status_only(&ann) && !annotation_is_existing_successor(&ann) {
                annotated = true;
            }
            for extra in extract_hash_ids(&ann) {
                push_id(extra, &mut ids);
            }
            if closed && i < chars.len() && !is_sep(chars[i]) {
                return None;
            }
        } else if i < chars.len() && !is_sep(chars[i]) {
            return None;
        }
    }
    if ids.is_empty() {
        None
    } else {
        Some((ids, annotated))
    }
}

/// End-to-end suppression decision used by `process_task`: counts only open
/// contract items (done items never count), requires every open item to be
/// owned or explicitly deferred, and keeps successor or environment-scope
/// obligations from being suppressed. `Some(ids)` suppresses escalation and
/// keeps every item open; `ids` may be empty when all open items are typed
/// deferrals without a carrier.
fn acceptance_coverage_decision_ctx(
    contract_items: &[ContractItem],
    active_tasks: &[ActiveThreadTask],
    approval_msg_ids: &[i64],
    watcher_task_ids: &[i64],
    terminal_report_ids: &[i64],
    queued_receipt_task_ids: &[i64],
    inherited_approval: Option<&InheritedApproval>,
    known_task_ids: &[i64],
    time_deferred_wait: bool,
    incomplete_successor: Option<&str>,
    env_scope_gap: Option<&str>,
) -> Option<Vec<i64>> {
    let open_items: Vec<&ContractItem> = contract_items.iter().filter(|i| !i.done).collect();
    let open_contract_items = open_items.len();
    if env_scope_gap.is_some() {
        return None;
    }
    let active_ids: Vec<i64> = active_tasks.iter().map(|t| t.id).collect();
    let is_external = |id: i64| {
        approval_msg_ids.contains(&id)
            || watcher_task_ids.contains(&id)
            || terminal_report_ids.contains(&id)
            || queued_receipt_task_ids.contains(&id)
    };
    if open_contract_items == 0 {
        // A report with no open relay-contract items may still declare an
        // existing successor (`#22147 (pre-existing authorized successor; no
        // duplicate created)`). Resolve it against the same active/external
        // carriers as a normal successor; zero open items alone never grants
        // coverage, so `coverage_suppression_eligible(0, ...)` stays false.
        let successor = incomplete_successor?;
        let (ids, annotated) = parse_successor_entries(successor)?;
        if ids.is_empty() {
            return None;
        }
        if ids.iter().any(|id| !active_ids.contains(id) && !is_external(*id)) {
            return None;
        }
        if annotated && !ids.iter().any(|id| is_external(*id)) {
            return None;
        }
        let resolved: Vec<i64> =
            ids.iter().copied().filter(|id| active_ids.contains(id)).collect();
        if resolved.is_empty() && !ids.iter().any(|id| is_external(*id)) {
            return None;
        }
        return Some(resolved);
    }
    let ctx = DeferralContext {
        approval_msg_ids,
        watcher_task_ids,
        terminal_report_ids,
        queued_receipt_task_ids,
        inherited_approval,
        known_task_ids,
        downstream_ready: false,
        time_deferred_wait,
    };
    let coverage = evaluate_open_contract_items_ctx(contract_items, active_tasks, ctx)?;
    // All-human-approved items satisfy the item obligation (usually handled
    // earlier by `is_human_auth_blocked_only`), but a concrete resolved id is
    // still required before suppressing that legacy path.
    let all_human_approved = open_items.iter().all(|i| i.human_approved);
    if coverage.covered_by.is_empty() && coverage.deferred.is_empty() && !all_human_approved {
        return None;
    }
    // A successor is a real pending obligation unless every referenced `#<id>`
    // resolves to an active carrier task, a queued `@lead` approval request, a
    // done-task async watcher, or a settled subtask whose delegation callback
    // receipt is still queued (#23693 / #28819). Fail closed on unparseable or
    // partially visible successor lists.
    let mut resolved_ids = coverage.covered_by;
    if let Some(successor) = incomplete_successor {
        let (ids, annotated) = parse_successor_entries(successor)?;
        if ids.iter().any(|id| !active_ids.contains(id) && !is_external(*id)) {
            return None;
        }
        if annotated && !ids.iter().any(|id| is_external(*id)) {
            // An annotated successor is accepted only when at least one
            // referenced id is a pending approval, registered async watcher,
            // or queued receipt; a purely prose annotation fails closed (#20576).
            return None;
        }
        for id in ids {
            if active_ids.contains(&id) && !resolved_ids.contains(&id) {
                resolved_ids.push(id);
            }
        }
    }
    if resolved_ids.is_empty() {
        // Typed/external deferrals satisfy the obligation without a carrier
        // while keeping every item open; human-approval-only coverage does not.
        if coverage.deferred.is_empty() {
            return None;
        }
        return Some(resolved_ids);
    }
    if coverage_suppression_eligible(open_contract_items, None, env_scope_gap, &resolved_ids) {
        Some(resolved_ids)
    } else {
        None
    }
}

fn acceptance_coverage_decision(
    contract_items: &[ContractItem],
    active_tasks: &[ActiveThreadTask],
    incomplete_successor: Option<&str>,
    env_scope_gap: Option<&str>,
) -> Option<Vec<i64>> {
    acceptance_coverage_decision_ctx(
        contract_items,
        active_tasks,
        &[],
        &[],
        &[],
        &[],
        None,
        &[],
        false,
        incomplete_successor,
        env_scope_gap,
    )
}

/// Backwards-compatible wrapper returning the resolved carrier ids, or an
/// empty vector when escalation is retained.
fn acceptance_coverage_suppresses_escalation(
    contract_items: &[ContractItem],
    active_tasks: &[ActiveThreadTask],
    incomplete_successor: Option<&str>,
    env_scope_gap: Option<&str>,
) -> Vec<i64> {
    acceptance_coverage_decision(
        contract_items,
        active_tasks,
        incomplete_successor,
        env_scope_gap,
    )
    .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CoverageVerdict {
    Covered(Vec<i64>),
    Uncovered,
    LookupUnavailable,
    ReadbackIncomplete,
}

/// Three-state coverage decision for one paginated thread lookup. A transport
/// or parse failure is `LookupUnavailable` and must not create a new review;
/// only a complete readback can prove coverage or confirmed non-coverage.
fn evaluate_acceptance_coverage_core(
    contract_items: &[ContractItem],
    readback: &ThreadReadback,
    cross: Option<&CrossThreadReadback>,
    incomplete_successor: Option<&str>,
    env_scope_gap: Option<&str>,
) -> CoverageVerdict {
    match readback.lookup_state {
        LookupState::Unavailable => return CoverageVerdict::LookupUnavailable,
        LookupState::Incomplete => return CoverageVerdict::ReadbackIncomplete,
        LookupState::Available => {
            // A readback with zero fetched pages is never evidence of an empty
            // thread; fail closed instead of confirming non-coverage.
            if !readback.is_complete() {
                return CoverageVerdict::ReadbackIncomplete;
            }
            if let Some(cross) = cross {
                match cross.lookup_state {
                    LookupState::Unavailable => return CoverageVerdict::LookupUnavailable,
                    LookupState::Incomplete => return CoverageVerdict::ReadbackIncomplete,
                    LookupState::Available => {
                        if !cross.is_complete() {
                            return CoverageVerdict::ReadbackIncomplete;
                        }
                    }
                }
            }
            let active_tasks = merged_active_tasks(readback, cross);
            let approval_ids = readback.pending_approval_msg_ids();
            let watcher_ids = readback.watcher_task_ids();
            let terminal_report_ids = readback.terminal_deferral_report_ids();
            let queued_receipt_task_ids = readback.queued_receipt_task_ids();
            let inherited = readback.inherited_approval();
            let known_task_ids = readback.known_task_ids(cross);
            match acceptance_coverage_decision_ctx(
                contract_items,
                &active_tasks,
                &approval_ids,
                &watcher_ids,
                &terminal_report_ids,
                &queued_receipt_task_ids,
                Some(&inherited),
                &known_task_ids,
                readback.time_deferred_wait,
                incomplete_successor,
                env_scope_gap,
            ) {
                Some(covered) => CoverageVerdict::Covered(covered),
                None => CoverageVerdict::Uncovered,
            }
        }
    }
}

fn evaluate_acceptance_coverage(
    contract_items: &[ContractItem],
    readback: &ThreadReadback,
    incomplete_successor: Option<&str>,
    env_scope_gap: Option<&str>,
) -> CoverageVerdict {
    evaluate_acceptance_coverage_core(contract_items, readback, None, incomplete_successor, env_scope_gap)
}

/// Same verdict with cross-thread active tasks from `GET /v1/state` merged in.
/// Cross-thread carriers suppress duplicate dispatch only; they never close an
/// open item or resolve a thread-local deferral.
fn evaluate_acceptance_coverage_cross_thread(
    contract_items: &[ContractItem],
    readback: &ThreadReadback,
    cross: &CrossThreadReadback,
    incomplete_successor: Option<&str>,
    env_scope_gap: Option<&str>,
) -> CoverageVerdict {
    evaluate_acceptance_coverage_core(contract_items, readback, Some(cross), incomplete_successor, env_scope_gap)
}

/// Parse all authoritative human (`from == "lead"`) directives from one
/// `GET /v1/messages/<root>` page, excluding control/progress/shutdown messages
/// and `current_msg_id`. Callers that need the whole thread merge every page
/// through `parse_thread_page`; no root/latest truncation is applied.
fn parse_thread_lead_directives(json_text: &str, current_msg_id: i64) -> Vec<(i64, String)> {
    let mut out = parse_thread_page(json_text, current_msg_id).lead_directives;
    out.sort_by_key(|(id, _)| *id);
    out
}

/// Render the prompt block for authoritative human (`lead`) directives. A
/// complete readback with no directives is the only authoritative empty case.
/// Any incomplete/unavailable readback surfaces an explicit UNKNOWN warning
/// (plus partial directives recovered so far) instead of silently returning
/// an empty block.
fn render_lead_directive_block(thread_root: i64, readback: &ThreadReadback) -> String {
    if readback.is_complete() {
        if readback.lead_directives.is_empty() {
            return String::new();
        }
        let mut lines = vec![format!(
            "\nAuthoritative Human (`lead`) Directives in Thread #{} (MUST OBEY — never contradict or re-investigate constraints already decided by lead):",
            thread_root
        )];
        for (id, body) in &readback.lead_directives {
            lines.push(format!("- [#{}] {}", id, body));
        }
        return lines.join("\n");
    }
    let state = match readback.lookup_state {
        LookupState::Unavailable => "unavailable",
        LookupState::Incomplete => "incomplete",
        LookupState::Available => "incomplete (no pages fetched)",
    };
    let mut lines = vec![format!(
        "\nWARNING: Authoritative Human (`lead`) Directives in Thread #{} are UNKNOWN — thread readback {} (pages read: {}){}; do not assume no earlier human constraints exist and re-check the thread before contradicting prior decisions.",
        thread_root, state, readback.pages_fetched, readback.detail_suffix()
    )];
    if !readback.lead_directives.is_empty() {
        lines.push("Partial human (`lead`) directives recovered before the lookup stopped (incomplete set):".to_string());
        for (id, body) in &readback.lead_directives {
            lines.push(format!("- [#{}] {}", id, body));
        }
    }
    lines.join("\n")
}

/// Fetch all human (`lead`) directives in `thread_root` so delegated agents across
/// multi-hop handoffs NEVER lose earlier user constraints (e.g. "ignore legacy nodes",
/// "defer DDL", "use updated consume id"). Uses the same paginated, bounded-timeout
/// readback as coverage lookup so a large thread or slow response never silently
/// drops directives; lookup failures emit an explicit UNKNOWN warning.
fn preflight_thread_lead_directives(cfg: &Config, thread_root: i64, current_msg_id: i64) -> String {
    if thread_root <= 0 || thread_root == current_msg_id
        || cfg.server.trim().is_empty() || cfg.ca.trim().is_empty() || cfg.cert.trim().is_empty() || cfg.key.trim().is_empty()
    {
        return String::new();
    }
    let readback = fetch_thread_readback(cfg, thread_root, current_msg_id);
    let root = if readback.root > 0 { readback.root } else { thread_root };
    render_lead_directive_block(root, &readback)
}

/// Extract all `report #<id>` IDs referenced by `Delegated subtask #... finished (report #<id>, ...)`
/// callbacks (supports both single and coalesced multi-callback messages).
fn extract_forwarded_report_ids(body: &str) -> Vec<i64> {
    let mut ids: Vec<i64> = Vec::new();
    for needle in ["finished (report #", ", report #", ", task #"] {
        let mut rest = body;
        while let Some(pos) = rest.find(needle) {
            rest = &rest[pos + needle.len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = digits.parse::<i64>() {
                if id > 0 && !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

/// Index of the first value byte after `"key" :` (whitespace tolerated),
/// returning None when the key is absent. Used to read nested report JSON.
fn json_value_index(text: &str, key: &str) -> Option<usize> {
    let pat = format!("\"{}\"", key);
    let mut offset = 0usize;
    while let Some(rel) = text[offset..].find(&pat) {
        let key_end = offset + rel + pat.len();
        let after_key = &text[key_end..];
        let ws1 = after_key.len() - after_key.trim_start().len();
        let trimmed1 = &after_key[ws1..];
        if let Some(rest) = trimmed1.strip_prefix(':') {
            let ws2 = rest.len() - rest.trim_start().len();
            return Some(key_end + ws1 + 1 + ws2);
        }
        offset = key_end;
    }
    None
}

/// Slice a balanced JSON object value for `"key": {...}`, respecting strings.
fn json_object_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let start = json_value_index(text, key)?;
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'{') { return None; }
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if esc { esc = false; }
            else if b == b'\\' { esc = true; }
            else if b == b'"' { in_str = false; }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 { return Some(&text[start..=i]); }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// Slice the JSON objects directly inside `"key": [ ... ]`.
fn json_object_array_field<'a>(text: &'a str, key: &str) -> Vec<&'a str> {
    let Some(start) = json_value_index(text, key) else { return Vec::new(); };
    if text.as_bytes().get(start) != Some(&b'[') { return Vec::new(); }
    split_message_objects(&text[start + 1..])
}

/// Parse a JSON array of strings for `"key": [ ... ]` with escape decoding.
fn json_string_array_field(text: &str, key: &str) -> Vec<String> {
    let Some(start) = json_value_index(text, key) else { return Vec::new(); };
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'[') { return Vec::new(); }
    let mut out = Vec::new();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b']' => break,
            b'"' => {
                i += 1;
                let mut raw: Vec<u8> = Vec::new();
                while i < bytes.len() {
                    let b = bytes[i];
                    if b == b'\\' {
                        i += 1;
                        if i >= bytes.len() { break; }
                        match bytes[i] {
                            b'n' => raw.push(b'\n'),
                            b'r' => raw.push(b'\r'),
                            b't' => raw.push(b'\t'),
                            b'"' => raw.push(b'"'),
                            b'\\' => raw.push(b'\\'),
                            other => raw.push(other),
                        }
                    } else if b == b'"' {
                        break;
                    } else {
                        raw.push(b);
                    }
                    i += 1;
                }
                out.push(String::from_utf8_lossy(&raw).to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// Render a forwarded report as a self-contained review packet: status, diff
/// summary and patch, deterministic applet receipts (`notes`), and narrative.
/// Built by the requesting loop so a reviewer on another repo/worktree can
/// judge the change without rediscovering the diff or hand-rolling applet checks.
fn render_forwarded_report_packet(rid: i64, raw_body: &str) -> Option<String> {
    let stripped = inline_images::strip_inline_images(raw_body);
    let body = stripped.trim();
    if body.is_empty() { return None; }
    if !body.starts_with('{') {
        return Some(format!("\n--- Auto-forwarded context from report #{} ---\n{}", rid, body));
    }
    let status = runner::json_str_field(body, "status").unwrap_or_default();
    let chip = runner::json_str_field(body, "chip").unwrap_or_default();
    let narrative = inline_images::strip_inline_images(&runner::json_str_field(body, "narrative").unwrap_or_default());
    let notes = json_string_array_field(body, "notes");
    let diff = json_object_field(body, "diff");
    let mut out = format!("\n--- Auto-forwarded context from report #{} ---", rid);
    let mut has_payload = false;
    if !status.is_empty() {
        has_payload = true;
        out.push_str(&format!("\nstatus: {}", status));
        if !chip.is_empty() { out.push_str(&format!(" ({})", chip)); }
    }
    if let Some(d) = diff {
        let sha = runner::json_str_field(d, "sha256").unwrap_or_default();
        let adds = runner::json_number_field(d, "adds").unwrap_or(0);
        let dels = runner::json_number_field(d, "dels").unwrap_or(0);
        let truncated = runner::json_bool_field(d, "truncated").unwrap_or(false);
        let files = json_object_array_field(d, "files");
        has_payload = true;
        out.push_str(&format!(
            "\ndiff: sha256={} files={} (+{} -{}){}",
            if sha.is_empty() { "unknown" } else { sha.as_str() },
            files.len(), adds, dels,
            if truncated { " truncated" } else { "" }
        ));
        for f in files {
            let path = runner::json_str_field(f, "path").unwrap_or_default();
            let fa = runner::json_number_field(f, "adds").unwrap_or(0);
            let fd = runner::json_number_field(f, "dels").unwrap_or(0);
            if !path.is_empty() {
                out.push_str(&format!("\n  - {} (+{} -{})", path, fa, fd));
            }
        }
        if let Some(patch) = runner::json_str_field(d, "patch") {
            if !patch.trim().is_empty() {
                out.push_str("\ndiff patch:\n```diff\n");
                out.push_str(patch.trim_end());
                out.push_str("\n```");
            }
        }
    }
    if !notes.is_empty() {
        has_payload = true;
        out.push_str("\ndeterministic receipts / notes:");
        for note in &notes {
            out.push_str(&format!("\n  - {}", note));
        }
    }
    if !narrative.trim().is_empty() {
        has_payload = true;
        out.push_str("\nnarrative:\n");
        out.push_str(narrative.trim());
    }
    if !has_payload {
        out.push('\n');
        out.push_str(body);
    }
    out.push('\n');
    Some(out)
}

/// Auto-resolve referenced `report #<id>` bodies from the mailbox over mTLS so
/// lightweight reference callbacks carry full context into the receiving
/// agent's prompt without ever duplicating report text in Raft or the FE timeline.
fn preflight_forwarded_reports(cfg: &Config, body: &str) -> String {
    let rids = extract_forwarded_report_ids(body);
    if rids.is_empty() || cfg.server.trim().is_empty() || cfg.ca.trim().is_empty() || cfg.cert.trim().is_empty() || cfg.key.trim().is_empty() {
        return String::new();
    }
    let urls = parse_server_urls(&cfg.server);
    let mut blocks: Vec<String> = Vec::new();
    for rid in rids.into_iter().take(6) {
        for base in &urls {
            let url = format!("{}/v1/messages/{}", base.trim_end_matches('/'), rid);
            let Ok((status, text)) = fetch_http_body(cfg, &url) else { continue };
            if status != 200 { continue; }
            // Response is {"root":...,"messages":[...]} — locate the entry with `"id":<rid>`
            let id_marker = format!("\"id\":{}", rid);
            let slice = text.find(&id_marker).map(|p| &text[p..]).unwrap_or(&text);
            let raw_body = runner::json_str_field(slice, "body").unwrap_or_default();
            if raw_body.is_empty() { continue; }
            if let Some(packet) = render_forwarded_report_packet(rid, &raw_body) {
                blocks.push(packet);
            }
            break;
        }
    }
    blocks.join("\n")
}

/// Best-effort live team awareness from `GET /v1/pulse` (<2 KiB, 2s timeout):
/// shows online teammates, slot utilization, active tasks, and last completions.
/// Falls back to the static local harness roster when unreachable.
fn preflight_team_pulse(cfg: &Config) -> String {
    if cfg.server.trim().is_empty() || cfg.ca.trim().is_empty() || cfg.cert.trim().is_empty() || cfg.key.trim().is_empty() {
        return String::new();
    }
    let url = format!("{}/v1/pulse", cfg.server.trim_end_matches('/'));
    let out = Command::new("curl")
        .args(["--noproxy", "*", "-sS", "-m", "2",
               "--cacert", &cfg.ca, "--cert", &cfg.cert, "--key", &cfg.key, &url])
        .output();
    let Ok(o) = out else { return String::new() };
    if !o.status.success() { return String::new() };
    let body = String::from_utf8_lossy(&o.stdout);
    if !body.trim().starts_with('{') { return String::new(); }
    let mut lines: Vec<String> = Vec::new();
    if let Some(pos) = body.find("\"live\":[") {
        let rest = &body[pos + 8..];
        if let Some(end) = rest.find(']') {
            let chunk = &rest[..end];
            let mut count = 0;
            for item in chunk.split("},{") {
                let from = runner::json_str_field(item, "from").unwrap_or_default();
                let head = runner::json_str_field(item, "head").unwrap_or_default();
                if from.is_empty() || from == cfg.name || head.is_empty() { continue; }
                lines.push(format!("  @{} LIVE: {}", from, one_line(&head, 110)));
                count += 1;
                if count >= 6 { break; }
            }
        }
    }
    if let Some(pos) = body.find("\"recent_reports\":[") {
        let rest = &body[pos + 18..];
        if let Some(end) = rest.find(']') {
            let chunk = &rest[..end];
            let mut count = 0;
            for item in chunk.split("},{") {
                let from = runner::json_str_field(item, "from").unwrap_or_default();
                let preview = runner::json_str_field(item, "preview").unwrap_or_default();
                if from.is_empty() || preview.is_empty() { continue; }
                lines.push(format!("  @{} recent: {}", from, one_line(&preview, 96)));
                count += 1;
                if count >= 4 { break; }
            }
        }
    }
    if lines.is_empty() { return String::new(); }
    format!("\nLive squad pulse (avoid duplicate work; coordinate via ```relay-dispatch):\n{}", lines.join("\n"))
}

fn prompt_for(cfg: &Config, t: &Task, wt: Option<&TaskWorktree>) -> String {
    prompt_for_mode(cfg, t, wt, false)
}

/// omp-style append-only prompt builder:
/// - First turn (`is_resume = false`): static workspace/tools/roster rules first,
///   dynamic pulse/nmem hits appended at the tail for maximum prefix-cache reuse.
/// - Resumed turn (`is_resume = true`): skip static boilerplate already in the
///   session cache; keep only the message, thread anchor, and live pulse tail.
fn prompt_for_mode(cfg: &Config, t: &Task, wt: Option<&TaskWorktree>, is_resume: bool) -> String {
    // Inline image data URLs from the web composer are decoded to scratch files
    // so the agent prompt carries a readable path instead of megabytes of base64.
    let image_dir = if cfg.session_dir.trim().is_empty() {
        None
    } else {
        Some(std::path::PathBuf::from(&cfg.session_dir).join("relay-images"))
    };
    let image_prefix = format!("msg-{}-{}", t.id, if cfg.name.is_empty() { "agent" } else { cfg.name.as_str() });
    let materialized = inline_images::materialize_inline_images(image_dir.as_deref(), &image_prefix, &t.body);
    let body = materialized.body.as_str();
    let thread = if t.reply_to > 0 { format!("\nThis message replies to #{}; keep the thread coherent.", t.reply_to) } else { String::new() };
    let handoff = if t.depth > 0 {
        format!("\nThis task was handed off by {} (depth {}{}). Treat the work above as context you inherited.",
            t.from, t.depth,
            if t.chain.is_empty() { String::new() } else { format!(", chain: {}", t.chain.join(" -> ")) })
    } else {
        String::new()
    };
    let workspace = match wt {
        Some(w) => format!("Task worktree: {} (isolated git worktree of {} at {})",
            w.path, w.repo, &w.base_oid[..w.base_oid.len().min(12)]),
        None => format!("Shared workdir: {}", cfg.workdir),
    };
    let pulse = preflight_team_pulse(cfg);
    let forwarded_ctx = preflight_forwarded_reports(cfg, body);
    let thread_root = resolve_thread_root(cfg, t.id, t.reply_to);
    let lead_directives = preflight_thread_lead_directives(cfg, thread_root, t.id);
    if is_resume && t.kind != "review" {
        return format!(
            "[relay mailbox message #{} from {} · kind {}{}]\n{}{}{}\n\n---\nReply to {}. {}.{}",
            t.id, t.from, t.kind, format!("{}{}", handoff, thread), body, forwarded_ctx, lead_directives, cfg.reply_to, workspace, pulse
        );
    }
    let tools = if cfg.tools_hint.trim().is_empty() {
        String::new()
    } else {
        format!("\nHarness tools for your role (prefer these over hand-rolled commands): {}.", cfg.tools_hint.trim())
    };
    let orchestrate = if cfg.allow_dispatch && !role_cannot_dispatch_kind(cfg, &t.kind) && (t.depth as u32) < cfg.max_dispatch_depth && cfg.max_dispatch_per_turn > 0 {
        let infra_rule = if cfg.name != "flowkit" {
            " If a harness tool (*-lint / *_ops) is missing, broken, or awkward, you may work around it to finish this task, but emit a ```relay-dispatch block to @flowkit with the repro and expected contract so the foundation improves."
        } else {
            ""
        };
        let sota_rule = if cfg.agent_tier == "sota" {
            " SOTA Review & Parallel Dispatch mode: when reviewing multi-topic or cross-repo work, decompose unclosed contract items by domain/repo ownership and fan out parallel ```relay-dispatch blocks across distinct IDLE specialists (check Live squad pulse; e.g. @gw for Gateway, @velox for Velox/C++, @fd for FringeDB/Java, @se for TiView/SQL/Cube/online obs, @e2e for Baton/E2E replay, @flowkit for harness/nmem, @opencode for fast read-only checks). NEVER dump unrelated multi-repo items into one monolithic queued task on an already-busy agent."
        } else {
            ""
        };
        format!(
            "\nSelf-orchestration: you may delegate up to {} parallel sub-task(s) (depth {}/{}) to teammates by emitting fenced ```relay-dispatch blocks with `to: @agent`, `kind: task`, and `body: ...`.{}{}",
            cfg.max_dispatch_per_turn, t.depth, cfg.max_dispatch_depth, infra_rule, sota_rule
        )
    } else {
        String::new()
    };
    let roster = preflight_team_roster(cfg);
    let capacity_board = if cfg.allow_dispatch && !role_cannot_dispatch_kind(cfg, &t.kind) {
        scheduler::format_capacity_board(&fetch_squad_snapshot(cfg), &cfg.name)
    } else {
        String::new()
    };
    let code_notes_hint = if t.kind == "review" {
        "\nCode review mode: the prompt carries the review packet (changed files, diff patch, deterministic applet receipts, report narrative). Judge it directly in ONE round; never dispatch another agent or ask for another review round (a FAIL bounces straight back to the requesting executor). Use the deterministic applets instead of hand-rolled checks: `code-lint check --file <f>`, `md-lint check <files>`, `mr-lint check --file <mr-body.md> --branch <branch>`, `nmem-lint check --input <draft.md> --unit-type <t> --profile <p>`; for MR delivery use `mr-deliver`. If the receipts are green and the diff has no correctness, ownership/lifecycle, edge-case, or regression defect, return `VERDICT: PASS`; otherwise return `VERDICT: FAIL` with concrete `path:line` findings and the exact minimal fix (no redesign, no new scope). Keep notes in a ```relay-notes block. End your reply with an explicit line `VERDICT: PASS` or `VERDICT: FAIL` (or a ```relay-verdict JSON block `{\"verdict\":\"pass\"|\"fail\",\"findings\":[...]}`); a missing verdict is escalated to the human."
    } else {
        "\nWhen you edit code, briefly annotate each changed file in a fenced ```relay-notes block (`path: why changed + risk/verification`). For benchmarks/comparisons, emit a fenced ```relay-chart JSON block (`{\"type\":\"bar\"|\"line\"|\"stat\",\"title\":\"...\",\"unit\":\"ms\",\"labels\":[...],\"series\":[{\"name\":\"...\",\"values\":[...]}]}`) for interactive visualization."
    };
    let role_hint = if cfg.role.trim() == "reviewer" && t.kind == "review" {
        "\nReviewer role: you are the dedicated reviewer. Read-only verdict only: do not edit code, do not dispatch other agents (no buck-passing) and do not ask the requester to re-review an unchanged diff; report findings with concrete `path:line` evidence and state PASS or FAIL in your final summary."
    } else if cfg.role.trim() == "reviewer" {
        "\nReviewer task mode: audit requirements and code/reports read-only (do not edit product code directly), build a `relay-contract` checklist, and emit parallel ```relay-dispatch blocks to the owning idle specialists for every uncovered finding so action closes instead of stalling."
    } else if role_cannot_dispatch_kind(cfg, &t.kind) {
        "\nSelf-iteration role: propose changes, run the repository gates, self-repair bounded failures, then report concrete evidence. Do not dispatch other agents; review of your diff goes through the dedicated reviewer."
    } else {
        ""
    };
    let nmem_ctx = preflight_nmem(body);
    let obelisk_ctx = obelisk::preflight_obelisk(cfg, body);
    format!(
        "[relay mailbox message #{} from {} · kind {}{}]\n{}{}{}\n\n---\nReply with your concrete result/status; your reply is posted to {}. {}. Agent '{}' (harness '{}'), group '{}'.{}{}{}{}{}{}{}{}{}",
        t.id, t.from, t.kind, format!("{}{}", handoff, thread), body, forwarded_ctx, lead_directives, cfg.reply_to, workspace, cfg.name, cfg.harness_name, cfg.groups, tools, roster, capacity_board, orchestrate, role_hint, code_notes_hint, obelisk_ctx, nmem_ctx, pulse
    )
}

/// Run one task end to end: sync, worktree, thread-bound session, prompt, trace, execution gate, dispatches, cleanup, report, finish.
fn process_task(
    cfg: &Config,
    c: *mut MbpClient,
    t: &Task,
    slot: u32,
    join_barrier: &Arc<Mutex<JoinBarrier>>,
    active_watchers: &Arc<AtomicUsize>,
    cancels: &Arc<Mutex<std::collections::HashMap<i64, Arc<CancelHandle>>>>,
    active_server_idx: &Arc<AtomicUsize>,
    log: &mut Logger,
) -> bool {
    let _lease_keeper = LeaseKeeper::start(cfg.clone(), t.id, Arc::clone(&t.cancel), Arc::clone(active_server_idx));
    let thread_root = resolve_thread_root(cfg, t.id, t.reply_to);
    // Review tasks are stateless: every review gets its own fresh runner session so
    // historical review context from earlier rounds never leaks into a new review.
    let session_key = if t.kind == "review" {
        format!("review-{}", t.id)
    } else {
        thread_session_key(thread_root)
    };

    // Emit an immediate heartbeat before sync/worktree prep so the FE shows the task right away.
    if cfg.progress_secs > 0 {
        let note = format!("#{} · 0s · preparing workspace{}", t.id,
            if cfg.concurrency > 1 { format!(" · slot {}", slot + 1) } else { String::new() });
        post_progress(c, &cfg.name, &cfg.reply_to, &note, t.id);
    }

    // Keep shared harness repos (e.g. flowkit) fast-forwarded when clean, and
    // remember which were fetched so worktree preparation does not fetch the
    // same repository a second time in one task.
    let synced_repos: Vec<String> = cfg
        .sync_repos
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .collect();
    for repo in &synced_repos {
        match worktree::sync_repo_ff(repo) {
            Ok(msg) => log.log(&format!("task #{} slot {}: {}", t.id, slot, msg)),
            Err(e) => log.log(&format!("task #{} slot {}: sync {} warning: {}", t.id, slot, repo, e)),
        }
    }
    let worktree_repo_fetched = synced_repos
        .iter()
        .any(|repo| worktree::repos_match(repo, &cfg.worktree_repo));

    let mut task_cfg = cfg.clone();
    let task_wt = if !cfg.worktree_repo.trim().is_empty() {
        let root = if cfg.worktree_root.trim().is_empty() {
            format!("{}/tasks", cfg.workdir)
        } else {
            cfg.worktree_root.clone()
        };
        let wt_result = if worktree_repo_fetched {
            worktree::prepare_for_slot_after_fetch(&cfg.worktree_repo, &cfg.worktree_base, &root, thread_root, slot)
        } else {
            worktree::prepare_for_slot(&cfg.worktree_repo, &cfg.worktree_base, &root, thread_root, slot)
        };
        match wt_result {
            Ok(wt) => {
                let short = &wt.base_oid[..wt.base_oid.len().min(12)];
                log.log(&format!("task #{} slot {} (session {}): worktree {} at {} (base {})",
                    t.id, slot, session_key, if wt.reused { "reused" } else { "ready" }, wt.path, short));
                task_cfg.workdir = wt.path.clone();
                Some(wt)
            }
            Err(e) => {
                log.log(&format!("releasing message #{} after worktree prepare failure: {}", t.id, e));
                release_task(c, &cfg.name, t.id, log);
                thread::sleep(Duration::from_secs(5));
                return false;
            }
        }
    } else {
        None
    };

    let f = flavor(&task_cfg);
    let t0 = Instant::now();
    if task_cfg.progress_secs > 0 {
        let note = format!("Started working on #{} ({}{})…", t.id, task_cfg.harness_name,
            if task_cfg.concurrency > 1 { format!(" · slot {}", slot + 1) } else { String::new() });
        post_progress(c, &task_cfg.name, &task_cfg.reply_to, &note, t.id);
    }

    let mut rl_attempts: u32 = 0;
    let mut gate_retries: u32 = 0;
    let mut gate_notes: Vec<String> = Vec::new();
    let mut primary_output = String::new();
    let (mut active_tier, initial_model) = tier::select_initial_tier(&task_cfg, &t.kind, &t.body);
    if !initial_model.is_empty() && task_cfg.model != initial_model {
        log.log(&format!("task #{}: tier routing selected {} ({})", t.id, active_tier.label(), initial_model));
        task_cfg.model = initial_model;
    }
    let ctx_meta_path = context::context_meta_path(&task_cfg.session_dir, &task_cfg.name, &session_key);
    let existing_ctx = if t.kind == "review" {
        None
    } else {
        context::read_context_record(&ctx_meta_path)
    };
    let ctx_decision = context::evaluate_context_fit(
        existing_ctx.as_ref(),
        &task_cfg.workdir,
        &t.kind,
        &t.body,
        now_epoch_secs(),
    );
    let ctx_reused = ctx_decision.action == context::ContextAction::Reuse;
    if !ctx_reused && t.kind != "review" && (existing_ctx.is_some() || read_session_id(&task_cfg, &session_key).is_some()) {
        log.log(&format!(
            "task #{}: context_fit -> fresh (p={:.2}, reason={}); rotating session {}",
            t.id, ctx_decision.prob, ctx_decision.reason, session_key
        ));
        rotate_session(&task_cfg, &session_key);
    } else if ctx_reused {
        log.log(&format!(
            "task #{}: context_fit -> reuse (p={:.2}, reason={}) for session {}",
            t.id, ctx_decision.prob, ctx_decision.reason, session_key
        ));
    }
    // Build the prompt after context-fit rotation: a rotated session must get
    // the full fresh-session prompt (including Obelisk evidence), not the
    // resumed-session minimal tail.
    let is_resume = supports_resume(f) && read_session_id(&task_cfg, &session_key).is_some();
    let prompt = prompt_for_mode(&task_cfg, t, task_wt.as_ref(), is_resume);
    let mut active_prompt = prompt.clone();

    let mut result = loop {
        // Align with any process-wide rate-limit cooldown triggered by sibling slots.
        let shared_rem = remaining_rate_limit_cooldown_secs();
        if shared_rem > 0 {
            let stagger = (slot as u64).saturating_mul(3);
            let until = now_epoch_secs().saturating_add(shared_rem + stagger);
            let label = format!("shared cooldown (slot {})", slot + 1);
            if !wait_rate_limit_cooldown(c, &task_cfg, t.id, &t.cancel, &label, until, log) {
                break RunResult {
                    output: String::new(), succeeded: false, timed_out: false, cancelled: true,
                    spawn_error: None, error_detail: String::new(), stderr_tail: String::new(),
                    trace_tail: "!! cancelled during rate-limit cooldown".into(),
                };
            }
        }
        let res = run_cli(&task_cfg, c, t.id, &active_prompt, &session_key, task_wt.as_ref(), Arc::clone(&t.cancel), log);
        let rate_limited = should_retry_rate_limit(&res);
        if rate_limited && rl_attempts < task_cfg.rate_limit_retries {
            let detail = if !res.error_detail.is_empty() { res.error_detail.as_str() } else { res.stderr_tail.as_str() };
            let wait_secs = rate_limit_backoff_secs(rl_attempts, detail, task_cfg.rate_limit_max_wait_secs, (t.id as u64).wrapping_add(slot as u64));
            let until = bump_rate_limit_cooldown(wait_secs);
            rl_attempts += 1;
            let label = format!("retrying {}/{}", rl_attempts, task_cfg.rate_limit_retries);
            log.log(&format!("task #{} hit API rate limit ({}); backoff {}s ({})", t.id, one_line(detail, 120), wait_secs, label));
            if !wait_rate_limit_cooldown(c, &task_cfg, t.id, &t.cancel, &label, until, log) {
                break RunResult {
                    output: res.output, succeeded: false, timed_out: false, cancelled: true,
                    spawn_error: None, error_detail: res.error_detail, stderr_tail: res.stderr_tail,
                    trace_tail: res.trace_tail,
                };
            }
            if supports_resume(f) && read_session_id(&task_cfg, &session_key).is_some() {
                active_prompt = "The previous attempt hit an API rate limit and paused. Please continue from where you left off without redoing completed work.".into();
            } else {
                active_prompt = prompt.clone();
            }
            continue;
        }
        // Execution-path gate (mirrors web/spec/execution_gate.ts): intercept
        // deterministic lint / empty-report failures before releasing status=ok.
        if res.succeeded && !res.cancelled && !res.timed_out {
            if primary_output.is_empty() && !res.output.trim().is_empty() {
                primary_output = res.output.clone();
            }
            let verdict = evaluate_execution_gate(&task_cfg, task_wt.as_ref(), &res);
            gate_notes = verdict.notes;
            if !verdict.passed {
                if gate_repair_retry_allowed(&res, gate_retries, task_cfg.max_gate_retries) {
                    gate_retries += 1;
                    let receipt = verdict.failures.join("; ");
                    if let Some((next_tier, strong_model)) = tier::escalate_on_receipt(active_tier, &receipt, &task_cfg) {
                        log.log(&format!(
                            "task #{}: escalating {} -> {} ({}) on deterministic failure receipt",
                            t.id, active_tier.label(), next_tier.label(), strong_model
                        ));
                        active_tier = next_tier;
                        task_cfg.model = strong_model;
                    }
                    log.log(&format!(
                        "task #{} failed execution gate (retry {}/{}): {}",
                        t.id, gate_retries, task_cfg.max_gate_retries, receipt
                    ));
                    if task_cfg.progress_secs > 0 {
                        let pnote = format!("#{} · gate repair {}/{}: {}", t.id, gate_retries, task_cfg.max_gate_retries, one_line(&verdict.failures[0], 100));
                        post_progress(c, &task_cfg.name, &task_cfg.reply_to, &pnote, t.id);
                    }
                    active_prompt = gate_repair_prompt(&verdict.failures, gate_retries, task_cfg.max_gate_retries);
                    continue;
                }
                let mut degraded = res;
                if gate_retries > 0 {
                    degraded.output = merge_gate_repair_output(&primary_output, &degraded.output);
                }
                degraded.succeeded = false;
                if provider_billing_detail(&degraded).is_none() {
                    degraded.error_detail = format!("execution gate failed: {}", verdict.failures.join("; "));
                }
                break degraded;
            }
            if gate_retries > 0 {
                let mut merged = res;
                merged.output = merge_gate_repair_output(&primary_output, &merged.output);
                break merged;
            }
        }
        break res;
    };
    if let Some(err) = result.spawn_error.as_ref() {
        if let Some(wt) = task_wt.as_ref() {
            let _ = worktree::finalize(wt);
        }
        log.log(&format!("releasing message #{} after runner spawn failure: {}", t.id, err));
        // The work never ran, so hand it back instead of failing it.
        release_task(c, &task_cfg.name, t.id, log);
        thread::sleep(Duration::from_secs(5));
        return false;
    }
    result.output = unwrap_nested_report_json(&result.output);
    let billing_detail = provider_billing_detail(&result);
    log.log(&format!("task #{} done in {}s succeeded={} out_bytes={} slot={} session={} rl_retries={}",
        t.id, t0.elapsed().as_secs(), result.succeeded, result.output.len(), slot, session_key, rl_attempts));

    let mut notes: Vec<String> = Vec::new();
    if let Some(detail) = billing_detail.as_deref() {
        notes.push(format!(
            "operator blocker: provider billing error ({}) — automatic retries and review skipped",
            one_line(detail, 160)
        ));
        log.log(&format!(
            "task #{}: provider billing error ({}); routing to operator blocker without gate repair or review",
            t.id, one_line(detail, 180)
        ));
    }
    if rl_attempts > 0 {
        if result.succeeded {
            notes.push(format!("rate limit: recovered after {} automatic retry(s)", rl_attempts));
        } else if !result.cancelled && (is_rate_limit_error(&result.error_detail) || is_rate_limit_error(&result.stderr_tail)) {
            notes.push(format!("rate limit: exhausted {} automatic retries (session preserved)", rl_attempts));
        }
    }
    if let Some(sid) = if supports_resume(f) { read_session_id(&task_cfg, &session_key) } else { None } {
        notes.push(format!("session: {} ({})", session_key, &sid[..sid.len().min(12)]));
    } else if f == Flavor::PiJson {
        notes.push(format!("session: {} (pi)", session_key));
    }
    let incomplete_successor = if (result.succeeded || timeout_complete_report(&result)) && !result.cancelled {
        resolve_incomplete_successor(&result.output, &result.trace_tail)
    } else {
        None
    };
    if let Some(ref succ) = incomplete_successor {
        notes.push(format!("followup: incomplete (successor={})", one_line(succ, 120)));
    }
    let diff_summary = task_wt.as_ref().and_then(|wt| worktree::collect_diff(wt, 24 * 1024));
    let diff_hash = diff_summary.as_ref().map(|d| d.hash.clone());
    if let Some(d) = diff_summary.as_ref() {
        notes.push(format!("diff: {} file(s) (+{} -{})", d.files.len(), d.adds, d.dels));
    }
    let docs_attached: Vec<worktree::DocAttachment> = task_wt
        .as_ref()
        .map(|wt| {
            let dfiles = diff_summary.as_ref().map(|d| d.files.as_slice()).unwrap_or(&[]);
            worktree::collect_docs(wt, &result.output, dfiles, 12, 512 * 1024, 1024 * 1024)
        })
        .unwrap_or_default();
    if !docs_attached.is_empty() {
        notes.push(format!("docs: {} attached", docs_attached.len()));
    }
    for gnote in &gate_notes {
        notes.push(gnote.clone());
    }
    if gate_retries > 0 {
        if result.succeeded {
            notes.push(format!("gate: repaired after {} retry(s)", gate_retries));
        } else if !result.cancelled {
            notes.push(format!("gate: failed after {} retry(s)", gate_retries));
        }
    }
    if let Some(wt) = task_wt.as_ref() {
        match worktree::finalize(wt) {
            Ok(disp) => {
                let note = disp.note();
                log.log(&format!("task #{} slot {}: {}", t.id, slot, note));
                notes.push(note);
            }
            Err(e) => {
                let note = format!("worktree cleanup error ({}): {}", wt.path, e);
                log.log(&format!("task #{} slot {}: {}", t.id, slot, note));
                notes.push(note);
            }
        }
    }
    let mut dispatched_targets: Vec<String> = Vec::new();
    let mut dispatched_ids: Vec<i64> = Vec::new();
    let mut next_chain = t.chain.clone();
    if !next_chain.iter().any(|n| n == &cfg.name) { next_chain.push(cfg.name.clone()); }
    let explore_specs = explore::parse_explore_specs(&result.output);
    for spec in &explore_specs {
        notes.push(format!(
            "explore: {} branches (cap {} tok, oracle: {})",
            spec.hypotheses.len(),
            human_tokens(spec.branch_token_cap),
            if spec.oracle.is_empty() { "manual" } else { spec.oracle.as_str() }
        ));
    }
    let thread_usage_after = read_thread_usage(cfg, &session_key);
    if !result.cancelled && t.kind != "review" {
        let next_ctx = context::build_next_record(
            existing_ctx.as_ref(),
            ctx_reused,
            &task_cfg.workdir,
            &t.kind,
            &t.body,
            now_epoch_secs(),
            result.succeeded,
        );
        context::write_context_record(&ctx_meta_path, &next_ctx);
    }
    if t.kind != "review" {
        notes.push(format!(
            "context_fit: {} (p={:.2}, {})",
            if ctx_reused { "reuse" } else { "fresh" },
            ctx_decision.prob,
            ctx_decision.reason
        ));
    }
    if let Some(telem) = usage_telemetry_note(&thread_usage_after, cfg.thread_token_cap) {
        notes.push(telem);
    }
    let dispatch_budget_ok = can_dispatch(thread_usage_after.input_tokens, cfg.thread_token_cap);
    if cfg.allow_dispatch && output_side_effects_allowed(&result) {
        let incoming_turn = extract_dialogue_turn(&t.body);
        let parsed_dispatches = if dispatch_budget_ok {
            let mut ds = parse_dispatches(&result.output);
            ds.extend(parse_discussions(&result.output, incoming_turn));
            ds
        } else {
            let suppressed = parse_dispatches(&result.output);
            if !suppressed.is_empty() {
                let msg = format!(
                    "budget: thread wrap-up reached ({} / {}), suppressed {} dispatch(es)",
                    human_tokens(thread_usage_after.input_tokens),
                    human_tokens(cfg.thread_token_cap),
                    suppressed.len()
                );
                log.log(&msg);
                notes.push(msg);
            }
            Vec::new()
        };
        let batch_pairs: Vec<(String, String)> = parsed_dispatches.iter()
            .map(|d| (d.to.clone(), d.body.clone()))
            .collect();
        let sched_plan = if !batch_pairs.is_empty() {
            scheduler::plan_dispatch_batch(&batch_pairs, &cfg.name, &fetch_squad_snapshot(cfg))
        } else {
            Vec::new()
        };
        for (i, mut d) in parsed_dispatches.into_iter().enumerate() {
            if let Some(plan) = sched_plan.get(i) {
                if plan.rerouted {
                    let old_at = d.to.trim().to_string();
                    d.to = plan.assigned_to.clone();
                    let trimmed_body = d.body.trim_start();
                    if let Some(rest) = trimmed_body.strip_prefix(&old_at) {
                        d.body = format!("{}{}", plan.assigned_to, rest);
                    } else if !trimmed_body.starts_with(&plan.assigned_to) {
                        d.body = format!("{} {}", plan.assigned_to, trimmed_body);
                    }
                    log.log(&format!("scheduler rerouted dispatch: {}", plan.reason));
                    notes.push(format!("scheduler: {}", plan.reason));
                }
            }
            match check_dispatch_for_kind(&d, &cfg.name, t.depth, &next_chain, i, cfg, &t.kind) {
                Ok(()) => {
                    let to = d.to.trim().to_string();
                    let kind = if d.kind.trim().is_empty() { "task" } else { d.kind.trim() };
                    let next_depth = dispatch_next_depth(cfg, t.depth);
                    match retry_send_ex(c, &cfg.name, &to, d.body.trim(), kind, t.id,
                                        next_depth, &chain_csv(&next_chain), log) {
                        Some(id) => {
                            dispatched_targets.push(to.clone());
                            dispatched_ids.push(id);
                            log.log(&format!("dispatched #{} -> {} (depth {})", id, to, next_depth));
                            notes.push(format!("dispatched {} (depth {}, message #{})", to, next_depth, id));
                        }
                        None => notes.push(format!("dispatch to {} failed to send", to)),
                    }
                }
                Err(why) => {
                    log.log(&format!("dispatch blocked: {} ({})", d.to, why));
                    notes.push(format!("dispatch to {} blocked: {}", d.to.trim(), why));
                }
            }
        }
    }
    if dispatched_ids.len() >= 2 {
        join_barrier.lock().unwrap().register_fanout(
            t.id,
            &dispatched_ids,
            thread_root,
            t.depth,
            next_chain.clone(),
        );
        notes.push(format!("fanout: awaiting {} parallel subtasks", dispatched_ids.len()));
    }
    let prior_yields = extract_wait_yield_count(&t.body);
    let has_async_wait = if billing_detail.is_some() {
        false
    } else {
        schedule_relay_wait_with_yields(
            &result.output,
            result.cancelled,
            cfg,
            t.id,
            thread_root,
            t.depth,
            prior_yields,
            chain_csv(&next_chain),
            task_cfg.workdir.clone(),
            active_watchers,
            cancels,
            active_server_idx,
            log,
            &mut notes,
        )
    };
    let contract_items = if billing_detail.is_some() {
        Vec::new()
    } else {
        parse_contract_items(&result.output)
    };
    let open_contract_items = contract_items.iter().filter(|i| !i.done).count();
    let env_scope_gap = detect_env_scope_gap(&t.body, &result.output, &contract_items);
    if let Some(gap) = env_scope_gap {
        notes.push(gap.to_string());
    }
    if let Some(cnote) = contract_summary_note(&contract_items) {
        notes.push(cnote);
    }
    // Record any structured ```relay-feedback blocks into the maintained numbered ledger.
    if output_side_effects_allowed(&result) {
        let feedbacks = parse_feedbacks(&result.output);
        if !feedbacks.is_empty() && cfg.feedback_ledger.trim().is_empty() {
            log.log(&format!("task #{}: relay-feedback skipped: feedback_ledger is not configured", t.id));
            notes.push("relay-feedback skipped: feedback_ledger not configured".to_string());
        } else {
            for fb in feedbacks.into_iter().take(3) {
                match record_feedback_ledger(&cfg.feedback_ledger, &cfg.name, &fb) {
                    Ok((fid, fpath)) => {
                        log.log(&format!("task #{}: recorded relay-feedback #{} ({}/{}) at {}", t.id, fid, fb.category, fb.severity, fpath));
                        notes.push(format!("feedback #{} ({}/{}) -> {}", fid, fb.category, fb.severity, fpath));
                    }
                    Err(e) => {
                        log.log(&format!("task #{}: relay-feedback record failed: {}", t.id, e));
                        notes.push(format!("relay-feedback failed: {}", one_line(&e, 120)));
                    }
                }
            }
        }
    }
    let mut pending_review: Option<(String, &'static str, String)> = None;
    let mut budget_human_escalation: Option<(i64, usize)> = None;
    let mut dedup_human_escalation: Option<(i64, String)> = None;
    let mut prior_review_diff_hashes: Vec<String> = Vec::new();
    let mut prior_review_count: usize = 0;
    let mut prior_review_complete = false;
    let mut prior_review_escalated = false;
    let mut prior_review_root = thread_root;
    if cfg.allow_dispatch && !has_async_wait && billing_detail.is_none() {
        let human_auth_only = is_human_auth_blocked_only(
            incomplete_successor.as_deref(),
            &contract_items,
            env_scope_gap,
            &result,
        );
        let gate = escalation_gate_state(
            human_auth_only,
            incomplete_successor.as_deref(),
            open_contract_items,
            env_scope_gap,
            dispatched_ids.len(),
        );
        let mut retain_escalation = gate.pending_obligation;
        if let Some(note) = human_auth_skip_note(human_auth_only, dispatched_ids.len()) {
            notes.push(note.to_string());
            log.log(&format!("task #{}: all open items await operator authorization — keeping incomplete without auto-escalation", t.id));
        }
        // Thread-level escalation dedup + hard review budget (#18508 / #24413 / #25007):
        // (1) Cap total auto-reviews per thread at MAX_THREAD_AUTO_REVIEWS (3) to eliminate 200-msg churn.
        // (2) Suppress escalation when every open contract item is genuinely covered by an active sibling `task`.
        let mut thread_review_budget_exhausted = false;
        let mut defer_review_for_lookup_unavailable = false;
        let mut deferred_lookup_unavailable: Option<(i64, usize, String)> = None;
        let mut uncovered_contract_items: Vec<String> = Vec::new();
        let mut successor_covered = false;
        if retain_escalation || !result.succeeded {
            // Read the whole thread from the mailbox-authoritative root instead of
            // trusting the local session anchor (#22591 / #23693 / #23695). A
            // transport/parse failure is lookup-unavailable: it can never prove
            // coverage or fabricate "no active tasks" (#23941), so a clean
            // incomplete report defers auto-escalation without a new review while
            // genuine execution failures still route to a reviewer.
            let readback = fetch_thread_readback(&task_cfg, thread_root, t.id);
            let readback_root = if readback.root > 0 { readback.root } else { thread_root };
            let review_count = readback.review_count;
            prior_review_count = review_count;
            prior_review_diff_hashes = readback.review_diff_hashes.clone();
            prior_review_complete = readback.is_complete();
            prior_review_escalated = readback.review_escalated;
            prior_review_root = readback_root;
            let clean_incomplete = coverage_eligible_report(&result);
            successor_covered = clean_incomplete
                && successor_resolves_to_readback_carrier(incomplete_successor.as_deref(), &readback);
            if readback.is_complete() && review_count >= MAX_THREAD_AUTO_REVIEWS {
                thread_review_budget_exhausted = true;
                notes.push(format!(
                    "escalation halted: thread #{} reached auto-review budget ({}/{})",
                    readback_root, review_count, MAX_THREAD_AUTO_REVIEWS
                ));
                log.log(&format!(
                    "task #{}: halting auto-escalation — thread #{} reached auto-review budget ({}/{})",
                    t.id, readback_root, review_count, MAX_THREAD_AUTO_REVIEWS
                ));
                if !readback.review_escalated {
                    budget_human_escalation = Some((readback_root, review_count));
                }
                retain_escalation = false;
            } else if retain_escalation && clean_incomplete {
                if result.timed_out {
                    notes.push("timeout: complete report evaluated for acceptance coverage".to_string());
                }
                let pending_resource_owner = pending_resource_owner_ids(&contract_items, &readback);
                if readback.is_complete() {
                    if let Some(note) = resource_owner_pending_note(&pending_resource_owner) {
                        notes.push(note);
                    }
                }
                let cross_readback = if readback.is_complete() {
                    Some(fetch_cross_thread_readback(&task_cfg, t.id))
                } else {
                    None
                };
                let detail_suffix = format!(
                    "{}{}",
                    readback.detail_suffix(),
                    cross_readback.as_ref().map(CrossThreadReadback::detail_suffix).unwrap_or_default()
                );
                let verdict = match cross_readback.as_ref() {
                    Some(cross) => evaluate_acceptance_coverage_cross_thread(
                        &contract_items,
                        &readback,
                        cross,
                        incomplete_successor.as_deref(),
                        env_scope_gap,
                    ),
                    None => evaluate_acceptance_coverage(
                        &contract_items,
                        &readback,
                        incomplete_successor.as_deref(),
                        env_scope_gap,
                    ),
                };
                match verdict {
                    CoverageVerdict::Covered(covered_by) => {
                        let classification =
                            coverage_classification_summary(&contract_items, &readback);
                        notes.push(format!(
                            "coverage classification: thread #{} {}",
                            readback_root, classification
                        ));
                        log.log(&format!(
                            "task #{}: coverage classification thread #{} — {}",
                            t.id, readback_root, classification
                        ));
                        if covered_by.is_empty() {
                            notes.push(format!(
                                "escalation skipped: thread #{} open item(s) are deferred (typed, external, or operator) with no active carrier",
                                readback_root
                            ));
                            log.log(&format!(
                                "task #{}: skipping auto-escalation — thread #{} open item(s) are deferred (typed, external, or operator) with no active carrier",
                                t.id, readback_root
                            ));
                        } else {
                            let summary: Vec<String> = covered_by.iter().take(4).map(|id| format!("#{}", id)).collect();
                            notes.push(format!(
                                "escalation skipped: thread #{} obligations covered by active task(s) {}",
                                readback_root, summary.join(", ")
                            ));
                            log.log(&format!(
                                "task #{}: skipping auto-escalation — thread #{} obligations covered by active task(s) {}",
                                t.id, readback_root, summary.join(", ")
                            ));
                        }
                        retain_escalation = false;
                    }
                    CoverageVerdict::Uncovered => {
                        let classification =
                            coverage_classification_summary(&contract_items, &readback);
                        notes.push(format!(
                            "coverage classification: thread #{} {} (actionable uncovered items retain escalation)",
                            readback_root, classification
                        ));
                        uncovered_contract_items = match cross_readback.as_ref() {
                            Some(cross) => unowned_open_contract_items_in_readback_cross_thread(
                                &contract_items,
                                &readback,
                                cross,
                            ),
                            None => unowned_open_contract_items_in_readback(&contract_items, &readback),
                        }
                        .into_iter()
                        .map(contract_item_dispatch_hint)
                        .collect();
                        log.log(&format!(
                            "task #{}: thread #{} lookup complete{} — coverage classification {} — no active carrier covers open items, retaining escalation route (pages read: {})",
                            t.id, readback_root, detail_suffix, classification, readback.pages_fetched
                        ));
                    }
                    CoverageVerdict::LookupUnavailable => {
                        defer_review_for_lookup_unavailable = true;
                        uncovered_contract_items = contract_items
                            .iter()
                            .filter(|item| !item.done && !item.human_approved)
                            .map(contract_item_dispatch_hint)
                            .collect();
                        notes.push(format!(
                            "coverage classification: thread #{} unknown — lookup unavailable{} (pages read: {}; not empty coverage or review_count=0)",
                            readback_root, readback.detail_suffix(), readback.pages_fetched
                        ));
                        deferred_lookup_unavailable = Some((
                            readback_root,
                            readback.pages_fetched,
                            detail_suffix.clone(),
                        ));
                    }
                    CoverageVerdict::ReadbackIncomplete => {
                        uncovered_contract_items = contract_items
                            .iter()
                            .filter(|item| !item.done && !item.human_approved)
                            .map(contract_item_dispatch_hint)
                            .collect();
                        notes.push(format!(
                            "coverage classification: thread #{} unknown — readback incomplete{} (pages read: {}; retaining escalation route)",
                            readback_root, readback.detail_suffix(), readback.pages_fetched
                        ));
                        log.log(&format!(
                            "task #{}: thread #{} readback incomplete{} — coverage classification unknown, retaining escalation route (pages read: {})",
                            t.id, readback_root, detail_suffix, readback.pages_fetched
                        ));
                    }
                }
            } else if readback.lookup_state == LookupState::Unavailable {
                log.log(&format!(
                    "task #{}: thread #{} lookup unavailable{} — retaining escalation route for execution failure (pages read: {})",
                    t.id, readback_root, readback.detail_suffix(), readback.pages_fetched
                ));
            } else if readback.lookup_state == LookupState::Incomplete {
                log.log(&format!(
                    "task #{}: thread #{} readback incomplete{} — retaining escalation route (pages read: {})",
                    t.id, readback_root, readback.detail_suffix(), readback.pages_fetched
                ));
            } else if readback.lookup_state == LookupState::Available {
                log.log(&format!(
                    "task #{}: thread #{} lookup complete — pages read: {}",
                    t.id, readback_root, readback.pages_fetched
                ));
            }
        }
        // Action-Closure Gate: when a dispatch-capable agent exits with an
        // unfinished `successor_id` or open `relay-contract` and no dispatch /
        // `relay-wait` (or a partial dispatch that left verified unowned items),
        // run a 1-shot fast continuation on the same session to emit concrete
        // dispatches instead of silently dropping the baton or escalating to a
        // code reviewer that cannot dispatch (#100324).
        let closure_depth_ok =
            task_cfg.agent_tier == "sota" || t.depth < task_cfg.max_dispatch_depth as i32;
        if t.kind != "review"
            && dispatch_budget_ok
            && closure_depth_ok
            && sota_closure_gate_enabled(
                &gate,
                retain_escalation,
                defer_review_for_lookup_unavailable,
                task_cfg.agent_tier.as_str(),
                &result,
            )
        {
            let cap_board = scheduler::format_capacity_board(&fetch_squad_snapshot(&task_cfg), &cfg.name);
            let why = incomplete_successor.as_deref()
                .or(env_scope_gap)
                .unwrap_or("open relay-contract items remain");
            let dispatch_context = if dispatched_ids.is_empty() {
                "without emitting any `relay-dispatch` or `relay-wait` block"
            } else {
                "while a partial `relay-dispatch` left unowned open items"
            };
            let unowned_summary = if uncovered_contract_items.is_empty() {
                String::new()
            } else {
                format!(
                    "\nRemaining unowned items: {}.\nEvery ```relay-dispatch block MUST carry typed metadata `contract_id=<contract> environment=<env> scope=<item> covers=<item> reference_valid=true` and dispatch only those unowned items.",
                    uncovered_contract_items.join(", ")
                )
            };
            let repair_prompt = format!(
                "[SOTA Action-Closure Gate for #{}]\nYour report declared unfinished work (`{}`) {}.\n\
                 Do NOT leave unfinished work stranded. Emit concrete fenced ```relay-dispatch blocks now to idle specialists for the remaining unowned items only (never re-dispatch covered or pending-owner items), or a valid ```relay-wait block when the work depends on an external condition. A valid block needs `resume:` plus either `after: <seconds>` (10-7200) or `check: <shell>` with optional `interval: <seconds>` (10-300) and `timeout: <seconds>` (30-7200); otherwise state `successor_id: none` if genuinely no follow-up is needed.{}{}",
                t.id, one_line(why, 180), dispatch_context, unowned_summary, cap_board
            );
            log.log(&format!("task #{}: SOTA Action-Closure Gate triggered ({}); requesting concrete dispatch(es) or relay-wait", t.id, one_line(why, 120)));
            let gate_res = run_cli(&task_cfg, c, t.id, &repair_prompt, &session_key, task_wt.as_ref(), Arc::clone(&t.cancel), log);
            let ClosureGateOutput { dispatches: extra, wait_registered, cancelled } = consume_closure_gate_output(
                &gate_res,
                cfg,
                t.id,
                thread_root,
                t.depth,
                chain_csv(&next_chain),
                task_cfg.workdir.clone(),
                active_watchers,
                cancels,
                active_server_idx,
                log,
                &mut notes,
            );
            let pairs: Vec<(String, String)> = extra.iter().map(|d| (d.to.clone(), d.body.clone())).collect();
            let plan = if !pairs.is_empty() {
                scheduler::plan_dispatch_batch(&pairs, &cfg.name, &fetch_squad_snapshot(&task_cfg))
            } else {
                Vec::new()
            };
            let mut added = 0usize;
            for (i, mut d) in extra.into_iter().enumerate() {
                if let Some(p) = plan.get(i) {
                    if p.rerouted {
                        let old_at = d.to.trim().to_string();
                        d.to = p.assigned_to.clone();
                        let tb = d.body.trim_start();
                        if let Some(rest) = tb.strip_prefix(&old_at) {
                            d.body = format!("{}{}", p.assigned_to, rest);
                        } else if !tb.starts_with(&p.assigned_to) {
                            d.body = format!("{} {}", p.assigned_to, tb);
                        }
                        notes.push(format!("scheduler: {}", p.reason));
                    }
                }
                if check_dispatch_for_kind(&d, &cfg.name, t.depth, &next_chain, i, &task_cfg, &t.kind).is_ok() {
                    let to = d.to.trim().to_string();
                    let kind = if d.kind.trim().is_empty() { "task" } else { d.kind.trim() };
                    let next_depth = dispatch_next_depth(&task_cfg, t.depth);
                    if let Some(id) = retry_send_ex(c, &cfg.name, &to, d.body.trim(), kind, t.id, next_depth, &chain_csv(&next_chain), log) {
                        dispatched_targets.push(to.clone());
                        dispatched_ids.push(id);
                        added += 1;
                        log.log(&format!("sota-closure-gate dispatched #{} -> {} (depth {})", id, to, next_depth));
                        notes.push(format!("dispatched {} (depth {}, message #{})", to, next_depth, id));
                    }
                }
            }
            if added > 0 && dispatched_ids.len() >= 2 {
                join_barrier.lock().unwrap().register_fanout(
                    t.id,
                    &dispatched_ids,
                    thread_root,
                    t.depth,
                    next_chain.clone(),
                );
                notes.push(format!("fanout: awaiting {} parallel subtasks", dispatched_ids.len()));
            }
            if closure_gate_suppresses_escalation(added, wait_registered, cancelled) {
                retain_escalation = false;
                if added > 0 {
                    notes.push(format!("sota_closure_gate: recovered {} dispatch(es)", added));
                }
            }
        }
        if retain_escalation {
            if let Some((root, pages, detail)) = deferred_lookup_unavailable.as_ref() {
                notes.push(format!(
                    "escalation deferred: followup: incomplete (thread #{} lookup unavailable{}; keeping existing queue without a new review, pages read: {})",
                    root, detail, pages
                ));
                log.log(&format!(
                    "task #{}: thread #{} lookup unavailable{} — keeping existing queue without a new review (pages read: {})",
                    t.id, root, detail, pages
                ));
            }
        }
        if auto_review_permitted(defer_review_for_lookup_unavailable, thread_review_budget_exhausted) {
            let duplicate_diff = review_diff_already_reviewed(
                diff_hash.as_deref(),
                prior_review_complete,
                &prior_review_diff_hashes,
            ).then_some(diff_hash.as_deref().unwrap_or_default());
            if let Some(h) = duplicate_diff {
                let short = &h[..h.len().min(12)];
                notes.push(format!(
                    "review deduped: diff_hash {} already reviewed in thread #{}; no duplicate review",
                    short, prior_review_root
                ));
                log.log(&format!(
                    "task #{}: review deduped — diff_hash {} already reviewed in thread #{}; retaining escalation route for a human decision",
                    t.id, short, prior_review_root
                ));
                if !prior_review_escalated {
                    dedup_human_escalation = Some((prior_review_root, short.to_string()));
                }
            } else if should_skip_readonly_contract_review(
                result.succeeded,
                diff_hash.as_deref(),
                open_contract_items,
                prior_review_count,
                prior_review_complete,
            ) {
                notes.push(format!(
                    "review skipped: read-only status report (no diff) on thread #{} with {} prior review(s)",
                    prior_review_root, prior_review_count
                ));
                log.log(&format!(
                    "task #{}: skipping repetitive read-only L1 review on thread #{} (no diff, prior_reviews={})",
                    t.id, prior_review_root, prior_review_count
                ));
            } else if let Some(reviewer) = escalation_target_tiered(
                &task_cfg,
                t,
                &next_chain,
                &result,
                retain_escalation,
                open_contract_items,
                env_scope_gap.is_some(),
            ) {
                let esc_to = format!("@{}", reviewer);
                let is_l1_review = !task_cfg.l1_review_agent.trim().is_empty()
                    && reviewer == task_cfg.l1_review_agent.trim().trim_start_matches('@');
                let review_tier_label = if is_l1_review { "L1 fast review" } else { "SOTA review" };
                let reason = escalation_review_reason(
                    incomplete_successor.as_deref(),
                    successor_covered,
                    &uncovered_contract_items,
                    open_contract_items,
                    &result,
                    dispatched_ids.len(),
                );
                dispatched_targets.push(esc_to.clone());
                notes.push(format!("escalating review -> {} (depth {})", esc_to, t.depth + 1));
                pending_review = Some((esc_to, review_tier_label, reason));
            }
        }
    }

    let review_verdict: Option<(ReviewVerdict, &'static str)> = if t.kind == "review" {
        let (verdict, source) = parse_review_verdict(&result.output, &result.trace_tail);
        notes.push(format!("verdict: {} ({})", verdict.as_str(), source));
        log.log(&format!("task #{} review verdict={} source={}", t.id, verdict.as_str(), source));
        Some((verdict, source))
    } else {
        None
    };
    if let Some(note) = tool_usage_note(&result.trace_tail) {
        notes.push(note);
    }
    if TERM_SIGNAL.load(Ordering::SeqCst) {
        // Process is shutting down via SIGTERM/SIGINT: lease was released back to queued
        // for the restarted agent, so skip posting a spurious "stopped by operator" report.
        return false;
    }
    // First-principles completion gate: a clean report (no structured
    // obligation and no dispatch/wait) must still not drop work that the
    // canonical Relay Todo module infers as open. The Todo module evaluates
    // the task prompt plus this provisional report; if it finds open work, the
    // loop schedules a continuation task instead of ending the lineage.
    let mut todo_gate_items: Vec<TodoGateItem> = Vec::new();
    let mut todo_review_target: Option<String> = None;
    let clean_terminal_candidate = result.succeeded
        && t.kind != "review"
        && billing_detail.is_none()
        && !has_async_wait
        && incomplete_successor.is_none()
        && open_contract_items == 0
        && env_scope_gap.is_none()
        && dispatched_ids.is_empty()
        && pending_review.is_none()
        && budget_human_escalation.is_none();
    if clean_terminal_candidate {
        let draft_reply = report_json_with_diff(&cfg.name, &result, &notes, diff_summary.as_ref(), &docs_attached);
        let mut eval_err: Option<String> = None;
        let mut gate_items = match evaluate_todo_gate(&cfg.name, t, &draft_reply) {
            Ok(items) => items,
            Err(e) => {
                log.log(&format!(
                    "task #{}: todo gate evaluator unavailable (falling back to native continuation detector): {}",
                    t.id, one_line(&e, 160)
                ));
                eval_err = Some(e);
                Vec::new()
            }
        };
        // Native safety net: the canonical Todo module returns continuation items,
        // and this detector still fires if node/script is unavailable on the host
        // or an older module build did not classify a pending-next-step report.
        if gate_items.is_empty() {
            if let Some(ev) = report_pending_continuation(&result.output) {
                gate_items.push(TodoGateItem {
                    id: format!("{}:continuation", t.id),
                    category: "continuation".to_string(),
                    priority: "P1".to_string(),
                    agent: cfg.name.clone(),
                    title: format!("task #{} report ends with pending next step", t.id),
                    evidence: ev,
                    suggested_prompt: "Continue the pending next step now; if waiting on an external condition, register a legal relay-wait block (check/after/interval/timeout/resume); track multi-step acceptance in a relay-contract block with evidence.".to_string(),
                    lifecycle: "open".to_string(),
                });
                if eval_err.is_some() {
                    log.log(&format!("task #{}: native continuation fallback caught pending next step", t.id));
                }
            }
        }
        if !gate_items.is_empty() {
            let review_items = todo_items_requiring_review(&gate_items);
            let summary = gate_items
                .iter()
                .map(|i| format!("{}:{} ({})", i.category, i.id, i.lifecycle))
                .collect::<Vec<_>>()
                .join(", ");
            if !review_items.is_empty() {
                todo_gate_items = review_items;
                if let Some(reviewer) = todo_review_agent(&task_cfg, &cfg.name) {
                    notes.push(format!(
                        "todo_gate: P0 candidates {} — routed for review confirmation (@{})",
                        summary, reviewer
                    ));
                    todo_review_target = Some(reviewer);
                } else {
                    notes.push(format!(
                        "todo_gate: P0 candidates {} — no reviewer configured; left unconfirmed",
                        summary
                    ));
                }
                log.log(&format!(
                    "task #{}: P0 todo candidates ({}) — review confirmation required",
                    t.id, one_line(&summary, 160)
                ));
            } else {
                notes.push(format!(
                    "todo_gate: advisory candidates {} — logged for Attention panel (no LLM review)",
                    summary
                ));
                log.log(&format!(
                    "task #{}: advisory todo candidates ({}) — skipped LLM review confirmation",
                    t.id, one_line(&summary, 160)
                ));
            }
        }
    }
    let mut reply = report_json_with_diff(&cfg.name, &result, &notes, diff_summary.as_ref(), &docs_attached);
    if let Some((verdict, source)) = review_verdict {
        reply = attach_review_verdict_json(reply, verdict, source);
    }
    match retry_send(c, &cfg.name, &cfg.reply_to, &reply, "report", t.id, log) {
        Some(rid) => {
            log.log(&format!("posted report #{} replying to #{}", rid, t.id));
            if let Some((esc_to, review_tier_label, reason)) = pending_review {
                // Structured reference review: reply directly to report `#rid` instead of
                // duplicating the original prompt and full report body in Raft & FE (#21907).
                // The reviewer's `relay-loop` resolves `report #<rid>` into a self-contained
                // review packet (diff + applet receipts + narrative) and returns one direct
                // PASS/FAIL verdict; a FAIL bounces straight back to this executor.
                let esc_body = build_review_request_body(
                    review_tier_label,
                    &cfg.name,
                    &task_cfg.agent_tier,
                    t.id,
                    rid,
                    &reason,
                    diff_hash.as_deref(),
                );
                if let Some(eid) = retry_send_ex(
                    c, &cfg.name, &esc_to, &esc_body, "review", rid,
                    t.depth + 1, &chain_csv(&next_chain), log,
                ) {
                    log.log(&format!("escalated review for task #{} (report #{}) -> {} (depth {}, message #{})", t.id, rid, esc_to, t.depth + 1, eid));
                }
            }
            if cfg.allow_dispatch && !result.cancelled {
                if let Some(caller) = delegate_caller(t, &cfg.name, cfg.max_dispatch_depth, &dispatched_targets) {
                    let outcome = if result.succeeded { "ok" } else if result.timed_out { "timeout" } else { "error" };
                    // Structured reference forward: point to report `#rid` via `reply_to` instead of
                    // duplicating the report body in Raft & FE. The receiving agent's `relay-loop`
                    // automatically resolves and injects report `#rid` into its prompt context.
                    let cb_body = format!(
                        "@{} Delegated subtask #{} finished (report #{}, status={}) by {}.\n\nContinue from report #{}.",
                        caller,
                        t.id,
                        rid,
                        outcome,
                        cfg.name,
                        rid
                    );
                    let cb_to = format!("@{}", caller);
                    let cb_depth = callback_depth(t.depth);
                    if let Some(cb_id) = retry_send_ex(
                        c, &cfg.name, &cb_to, &cb_body, "msg", rid,
                        cb_depth, &chain_csv(&next_chain), log,
                    ) {
                        log.log(&format!("callback #{} -> {} for report #{} (depth {})", cb_id, cb_to, rid, cb_depth));
                    }
                }
            }
            if let Some(reviewer) = todo_review_target.take() {
                let mut body = todo_review_prompt(&cfg.name, t.id, rid, &todo_gate_items);
                if let Some(h) = diff_hash.as_deref() {
                    body.push_str(&format!("\ndiff_hash={}", h));
                }
                let to = format!("@{}", reviewer);
                if let Some(eid) = retry_send_ex(
                    c, &cfg.name, &to, &body, "review", rid,
                    t.depth + 1, &chain_csv(&next_chain), log,
                ) {
                    log.log(&format!(
                        "todo confirmation review #{} -> {} for task #{} (report #{})",
                        eid, to, t.id, rid
                    ));
                }
            }
            finish_task(c, &cfg.name, t.id, true, log);
            if let Some((verdict, _source)) = review_verdict {
                if verdict != ReviewVerdict::Pass {
                    let rb = fetch_thread_readback(&task_cfg, thread_root, t.id);
                    let rounds = rb.review_count.max(1);
                    let human_due = rounds >= MAX_THREAD_AUTO_REVIEWS || verdict == ReviewVerdict::Unknown;
                    log.log(&format!(
                        "review #{} verdict={} rounds={}/{} human_due={}",
                        t.id, verdict.as_str(), rounds, MAX_THREAD_AUTO_REVIEWS, human_due
                    ));
                    if human_due && !rb.review_escalated {
                        let body = format!(
                            "review #{} verdict {} ({} of {} rounds, report #{}); human decision required.",
                            t.id, verdict.as_str(), rounds, MAX_THREAD_AUTO_REVIEWS, rid
                        );
                        if let Some(eid) = retry_send_ex(c, &cfg.name, &cfg.reply_to, &body, "review_escalation", t.id, 0, "", log) {
                            log.log(&format!("review escalation #{} for review #{} (verdict {})", eid, t.id, verdict.as_str()));
                        }
                    } else if !human_due {
                        if let Some(target) = review_bounce_target(t, &cfg.name) {
                            let spill_dir = Path::new(&cfg.workdir).join(".tmp/relay-overflow");
                            let findings = truncate_reply_with_spill(
                                result.output.trim(),
                                4000,
                                Some(&spill_dir),
                                &format!("review-{}", t.id),
                            );
                            let body = format!(
                                "@{} Review FAILED (review #{}, report #{}, round {}/{}). Fix the findings below and report again with concrete verification evidence.\n\n{}",
                                target, t.id, rid, rounds, MAX_THREAD_AUTO_REVIEWS, findings
                            );
                            if let Some(bid) = retry_send_ex(
                                c, &cfg.name, &format!("@{}", target), &body, "task", t.id,
                                t.depth.max(1), &chain_csv(&t.chain), log,
                            ) {
                                log.log(&format!("review bounce #{} -> @{} for review #{} (round {}/{})", bid, target, t.id, rounds, MAX_THREAD_AUTO_REVIEWS));
                            }
                        }
                    }
                }
            }
            if let Some((root, short)) = dedup_human_escalation {
                let body = format!(
                    "review deduped: diff_hash {} unchanged in thread #{}; human decision required (report #{}).",
                    short, root, rid
                );
                if let Some(eid) = retry_send_ex(c, &cfg.name, &cfg.reply_to, &body, "review_escalation", t.id, 0, "", log) {
                    log.log(&format!("review dedupe escalation #{} for thread #{} (diff_hash {})", eid, root, short));
                }
            }
            if let Some((root, rounds)) = budget_human_escalation {
                let body = format!(
                    "thread #{} reached auto-review budget ({}/{}); human decision required (report #{}).",
                    root, rounds, MAX_THREAD_AUTO_REVIEWS, rid
                );
                if let Some(eid) = retry_send_ex(c, &cfg.name, &cfg.reply_to, &body, "review_escalation", t.id, 0, "", log) {
                    log.log(&format!("review budget escalation #{} for thread #{} ({}/{})", eid, root, rounds, MAX_THREAD_AUTO_REVIEWS));
                }
            }
            true
        }
        None => {
            log.log("could not post report; leaving message unacked");
            thread::sleep(Duration::from_secs(2));
            false
        }
    }
}

struct SendClient(*mut MbpClient);
unsafe impl Send for SendClient {}

/// RAII slot accounting guard: guarantees `in_flight`, `threads`, `cancels`,
/// and `active` are always released even if `process_task` panics.
struct SlotGuard {
    task_id: i64,
    active: Arc<AtomicUsize>,
    in_flight: Arc<Mutex<std::collections::HashSet<i64>>>,
    threads: Arc<Mutex<std::collections::HashMap<i64, i64>>>,
    cancels: Arc<Mutex<std::collections::HashMap<i64, Arc<CancelHandle>>>>,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = self.in_flight.lock() { g.remove(&self.task_id); }
        if let Ok(mut g) = self.threads.lock() { g.remove(&self.task_id); }
        if let Ok(mut g) = self.cancels.lock() { g.remove(&self.task_id); }
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

fn worker_loop(
    cfg: Config,
    slot: u32,
    rx: Arc<Mutex<mpsc::Receiver<Task>>>,
    active: Arc<AtomicUsize>,
    active_watchers: Arc<AtomicUsize>,
    turns: Arc<AtomicI64>,
    last_activity: Arc<Mutex<Instant>>,
    stop: Arc<AtomicBool>,
    in_flight: Arc<Mutex<std::collections::HashSet<i64>>>,
    cancels: Arc<Mutex<std::collections::HashMap<i64, Arc<CancelHandle>>>>,
    threads: Arc<Mutex<std::collections::HashMap<i64, i64>>>,
    join_barrier: Arc<Mutex<JoinBarrier>>,
    active_server_idx: Arc<AtomicUsize>,
) {
    let urls = parse_server_urls(&cfg.server);
    let mut cur_idx = active_server_idx.load(Ordering::SeqCst) % urls.len().max(1);
    let (cca, ccert, ckey, ccn) = (cstr(&cfg.ca), cstr(&cfg.cert), cstr(&cfg.key), cstr(&cfg.server_cn));
    let raw = unsafe { mbp_new(cstr(&urls[cur_idx]).as_ptr(), cca.as_ptr(), ccert.as_ptr(), ckey.as_ptr(), ccn.as_ptr()) };
    if raw.is_null() { eprintln!("worker {}: mbp_new failed", slot); return; }
    let mut client = SendClient(raw);
    let mut log = Logger::new(&cfg.log_file);
    loop {
        let task = {
            let guard = rx.lock().unwrap();
            guard.recv()
        };
        let Ok(task) = task else { break };
        let desired_idx = active_server_idx.load(Ordering::SeqCst) % urls.len().max(1);
        if desired_idx != cur_idx {
            let nc = unsafe { mbp_new(cstr(&urls[desired_idx]).as_ptr(), cca.as_ptr(), ccert.as_ptr(), ckey.as_ptr(), ccn.as_ptr()) };
            if !nc.is_null() {
                unsafe { mbp_free(client.0); }
                client = SendClient(nc);
                cur_idx = desired_idx;
            }
        }
        let _slot_guard = SlotGuard {
            task_id: task.id,
            active: Arc::clone(&active),
            in_flight: Arc::clone(&in_flight),
            threads: Arc::clone(&threads),
            cancels: Arc::clone(&cancels),
        };
        let ok = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            process_task(&cfg, client.0, &task, slot, &join_barrier, &active_watchers, &cancels, &active_server_idx, &mut log)
        })) {
            Ok(v) => v,
            Err(_) => {
                log.log(&format!("task #{} slot {}: worker caught panic; releasing slot cleanly", task.id, slot));
                false
            }
        };
        // process_task finishes the task itself (done/failed/released); _slot_guard
        // guarantees slot accounting is released on normal return or panic.
        if ok { turns.fetch_add(1, Ordering::SeqCst); }
        *last_activity.lock().unwrap() = Instant::now();
        drop(_slot_guard);
        if stop.load(Ordering::SeqCst) { break; }
    }
    unsafe { mbp_free(client.0) };
}

fn preflight_missing_tools(cfg: &Config) -> Vec<String> {
    let mut missing = Vec::new();
    for raw in cfg.tools_hint.split(|c: char| c == ',' || c.is_whitespace()) {
        let name = raw.trim();
        if name.is_empty() || !name.ends_with("-lint") {
            continue;
        }
        if !runner_in_path(name) && !missing.iter().any(|m| m == name) {
            missing.push(name.to_string());
        }
    }
    for core in ["nmem", "codebase-memory-mcp"] {
        if !runner_in_path(core) && !missing.iter().any(|m| m == core) {
            missing.push(core.to_string());
        }
    }
    missing
}

/// Maximum automatic todo-gate continuations for one task lineage before the
/// loop escalates to a human instead of re-dispatching forever.
/// Pick the configured reviewer for heuristic Todo confirmation: L1 first, then
/// escalation reviewer; never the executor itself. Returns None when none exists.
fn pick_todo_review_agent(l1: &str, escalation: &str, executor: &str) -> Option<String> {
    for raw in [l1, escalation] {
        let name = raw.trim().trim_start_matches('@');
        if !name.is_empty() && name != executor {
            return Some(name.to_string());
        }
    }
    None
}

fn todo_review_agent(cfg: &Config, executor: &str) -> Option<String> {
    pick_todo_review_agent(&cfg.l1_review_agent, &cfg.escalation_agent, executor)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TodoGateItem {
    id: String,
    category: String,
    priority: String,
    agent: String,
    title: String,
    evidence: String,
    suggested_prompt: String,
    lifecycle: String,
}

/// Extract the JSON objects inside a named array field. Used only for the
/// fixed, small output of `scripts/todo-eval.mjs`.
fn split_json_array_objects<'a>(json_text: &'a str, key: &str) -> Vec<&'a str> {
    let pat = format!("\"{}\"", key);
    let mut offset = 0usize;
    while let Some(rel) = json_text[offset..].find(&pat) {
        let key_end = offset + rel + pat.len();
        let after_key = &json_text[key_end..];
        if let Some(after_colon) = after_key.trim_start().strip_prefix(':') {
            let value = after_colon.trim_start();
            if value.starts_with('[') {
                return split_message_objects(&value[1..]);
            }
        }
        offset = key_end;
    }
    Vec::new()
}

/// Locate a repository asset relative to the running binary, cwd, or
/// `RELAY_REPO_ROOT`. The deployed binary lives under the repository, while
/// tests run from the crate directory.
fn find_repo_asset(rel: &str) -> Option<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(v) = env::var("RELAY_REPO_ROOT") {
        if !v.trim().is_empty() {
            roots.push(std::path::PathBuf::from(v));
        }
    }
    if let Ok(cwd) = env::current_dir() {
        roots.push(cwd);
    }
    if let Some(exe) = self_exe_path() {
        let mut cur = exe.parent().map(|p| p.to_path_buf());
        while let Some(p) = cur {
            roots.push(p.clone());
            cur = p.parent().map(|x| x.to_path_buf());
        }
    }
    for root in roots {
        let candidate = root.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Match only an actual pending-work heading after its `#` marks: `下一步` /
/// `后续计划` / `Next steps` / `Remaining work` / `Follow-up` / `Todo list`.
/// Generic evidence headings such as `## Todo gate 回归探针` must not match,
/// and bare `#123` message references are never headings.
fn future_heading_match(after_hashes: &str) -> bool {
    let rest = after_hashes.trim_start();
    if !after_hashes.starts_with(|c: char| c == ' ' || c == '\t') {
        return false;
    }
    let low = rest.to_lowercase();
    let prefixes = [
        "下一步", "后续动作", "后续计划", "后续步骤", "后续工作", "后续安排", "后续",
        "待办事项", "待办清单", "待办工作",
        "next step", "next action", "remaining work", "remaining task", "remaining item", "remaining",
        "follow-up", "follow up", "todo list", "todo items", "todo", "to-do list",
    ];
    for p in prefixes {
        if let Some(tail) = low.strip_prefix(p) {
            let tail = tail.trim();
            if tail.is_empty() || tail.starts_with(':') || tail.starts_with('：') || tail.starts_with('-') {
                return true;
            }
        }
    }
    false
}

/// Native fallback detector for a clean report that narrates pending future
/// work without structured obligations. Mirrors detectPendingContinuation in
/// web/src/lib/todo.ts at sentence granularity so evaluator failures never
/// strand a lineage.
fn report_pending_continuation(narrative: &str) -> Option<String> {
    let contains_any = |hay: &str, needles: &[&str]| needles.iter().any(|n| hay.contains(n));
    let normalized = narrative.replace("\r\n", "\n");
    let mut prose_lines: Vec<String> = Vec::new();
    let mut in_fence = false;
    for line in normalized.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("todo_gate:") || trimmed.starts_with("session:")
            || trimmed.starts_with("followup:") || trimmed.starts_with("trace:")
            || trimmed.starts_with("[relay-todo") || trimmed.starts_with("dispatched ")
        {
            continue;
        }
        // Inline code often contains `!1664` or `#123`: never treat its punctuation
        // or leading '#' as sentence/heading structure.
        let mut cleaned = String::with_capacity(line.len());
        let mut in_code = false;
        for ch in line.chars() {
            if ch == '`' { in_code = !in_code; cleaned.push(' '); }
            else if in_code { cleaned.push(' '); }
            else { cleaned.push(ch); }
        }
        prose_lines.push(cleaned);
    }
    let prose = prose_lines.join("\n");
    let mut units: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in prose.chars() {
        if ch == '\n' || matches!(ch, '。' | '！' | '？' | '!' | '?') {
            if !cur.trim().is_empty() {
                units.push(cur.trim().to_string());
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        units.push(cur.trim().to_string());
    }
    let negative = [
        "post-merge", "after merge", "[pipeline][after merge]", "按策略不轮询", "按团队规则记录一次",
        "待办已完成", "待办已闭环", "已验收收口", "已闭环", "完成收口", "不再等待", "不再轮询", "不再触发", "不再跟进", "不再派发", "不再重跑", "不再执行", "不再继续",
        "不再需要", "不再处理", "不等待", "未等待", "未 emit relay-wait", "未触发", "未执行", "不重试",
        "不重复派发", "不轮询", "不重跑", "不阻塞", "不阻断", "未重挂", "无需", "不需要", "无下一步",
        "没有下一步", "无后续", "无待", "没有待", "无部署", "无 open mr", "无评审阻塞", "并非", "尚未",
        "仍未", "也未", "尚无", "未达到", "由触发方", "本报告发布后", "本会话", "旧进程", "旧二进制",
        "旧 inode", "自然切换", "自然重启", "自动切到新二进制", "任务结束后自动", "platform-owned",
        "再只读读回", "人工请求时", "merged directly", "per team policy", "watcher", "nothing pending",
        "nothing remaining", "no further", "no next steps", "no remaining", "without waiting", "will not",
        "won't",
    ];
    for unit in units {
        if unit.chars().count() < 4 {
            continue;
        }
        let low = unit.to_lowercase();
        if contains_any(&low, &negative) {
            continue;
        }
        let trimmed = low.trim_start();
        let heading_hit = {
            let rest = trimmed.trim_start_matches('#');
            let has_heading_shape = future_heading_match(rest);
            has_heading_shape
        };
        let strong_hit = contains_any(&low, &[
            "下一动作", "下一步动作", "下一步计划", "下一步行动", "后续动作", "后续计划",
            "next action", "next step", "follow-up action",
        ]);
        let cont_hit = contains_any(&low, &[
            "继续等待", "等待下一步", "稍后继续", "届时继续", "继续完成", "继续跟进", "继续观测",
            "继续监控", "继续部署", "继续验证", "自动继续", "自动合并", "自动部署", "完成后再", "结束后再",
        ]);
        let zh_wait_kw = contains_any(&low, &["等待"]) || (low.contains('待') && !low.contains("待办"));
        let zh_wait_target = contains_any(&low, &[
            "完成", "结束", "通过", "合入", "就绪", "返回", "结果", "构建", "ci", "mr", "merge",
            "审批", "授权", "通知", "窗口", "终态",
        ]);
        let zh_after = contains_any(&low, &[
            "完成后", "结束后", "通过后", "构建完成后", "部署后", "就绪后", "届时", "随后", "稍后",
            "后续再", "下一步再",
        ]);
        let zh_action = contains_any(&low, &[
            "再", "就", "会", "将", "立即", "自动", "继续", "执行", "部署", "验证", "合并", "观测",
            "重启", "触发", "拉取", "更新", "推送", "检查", "运行", "收集", "读取", "回报", "确认",
            "修复", "升级", "安装", "采样", "抓取", "同步", "清理", "重跑", "收口", "标记", "发布",
        ]);
        let en_wait = contains_any(&low, &[
            "waiting for", "waiting on", "waiting until", "awaiting", "pending build", "pending ci",
            "pending merge", "pending deploy", "pending completion", "pending verification", "pending result",
            "pending response", "pending approval", "wait until",
        ]);
        let en_future = (low.contains("once ")
            && contains_any(&low, &["green", "complete", "passes", "finishes", "merges", "lands"]))
            || (contains_any(&low, &[
                "will merge", "will deploy", "will verify", "will continue", "will check", "will report",
                "will rerun", "will retry",
            ]) && contains_any(&low, &[" once ", " after ", " when "]));
        let hit = heading_hit
            || strong_hit
            || cont_hit
            || (((zh_wait_kw && zh_wait_target) || zh_after) && zh_action)
            || en_wait
            || en_future;
        if hit {
            return Some(one_line(&unit, 220));
        }
    }
    None
}

fn parse_todo_gate_output(text: &str) -> Vec<TodoGateItem> {
    let mut out = Vec::new();
    for chunk in split_json_array_objects(text, "todos") {
        let id = runner::json_str_field(chunk, "id").unwrap_or_default();
        let category = runner::json_str_field(chunk, "category").unwrap_or_default();
        let lifecycle = runner::json_str_field(chunk, "lifecycle")
            .unwrap_or_else(|| "open".to_string());
        if id.is_empty() || category.is_empty() {
            continue;
        }
        // A done, already-running, or already-queued Todo is not stranded work.
        if matches!(lifecycle.as_str(), "done" | "queued" | "running") {
            continue;
        }
        // Review SLA is surfaced separately by the mailbox/escalation path.
        if category == "review_sla" {
            continue;
        }
        out.push(TodoGateItem {
            id,
            category,
            priority: runner::json_str_field(chunk, "priority").unwrap_or_default(),
            agent: runner::json_str_field(chunk, "agent").unwrap_or_default(),
            title: runner::json_str_field(chunk, "title").unwrap_or_default(),
            evidence: runner::json_str_field(chunk, "evidence").unwrap_or_default(),
            suggested_prompt: runner::json_str_field(chunk, "suggestedPrompt").unwrap_or_default(),
            lifecycle,
        });
    }
    out
}

fn todo_eval_command(input: &str) -> Result<String, String> {
    let script = find_repo_asset("scripts/todo-eval.mjs")
        .ok_or_else(|| "scripts/todo-eval.mjs not found".to_string())?;
    let module = find_repo_asset("web/dist/lib/todo.js")
        .ok_or_else(|| "web/dist/lib/todo.js not found".to_string())?;
    let mut child = Command::new("node")
        .arg(&script)
        .arg(&module)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn node: {}", e))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input.as_bytes())
            .map_err(|e| format!("write todo-eval stdin: {}", e))?;
    }
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_secs(8) => {
                thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("todo-eval timed out after 8s".to_string());
            }
            Err(e) => return Err(format!("wait todo-eval: {}", e)),
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("read todo-eval output: {}", e))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "todo-eval exit {}: {}",
            output.status.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".into()),
            one_line(err.trim(), 240)
        ));
    }
    String::from_utf8(output.stdout).map_err(|e| format!("todo-eval stdout: {}", e))
}

/// Build the task/report pair the Todo module should evaluate. This is a
/// task-local projection of the same message shape the web Todo module reads:
/// the task prompt defines the requested work, the provisional report is the
/// just-finished agent output. Other historical thread reports are irrelevant
/// to whether this task dropped an open obligation.
fn todo_gate_input_json(cfg_name: &str, t: &Task, provisional_report: &str) -> String {
    let root = format!(
        "{{\"id\":{},\"from\":{},\"kind\":\"task\",\"to\":[\"@{}\"],\"state\":\"done\",\"reply_to\":0,\"ts\":0,\"body\":{}}}",
        t.id,
        json_string(&t.from),
        cfg_name,
        json_string(&t.body),
    );
    let report = format!(
        "{{\"id\":{},\"from\":{},\"kind\":\"report\",\"to\":[\"#byte-devops\"],\"state\":\"done\",\"reply_to\":{},\"ts\":{},\"body\":{}}}",
        t.id + 1,
        json_string(cfg_name),
        t.id,
        now_epoch_secs().saturating_mul(1000),
        json_string(provisional_report),
    );
    format!("{{\"messages\":[{},{}],\"live_progress\":[]}}", root, report)
}

fn evaluate_todo_gate(cfg_name: &str, t: &Task, provisional_report: &str) -> Result<Vec<TodoGateItem>, String> {
    let input = todo_gate_input_json(cfg_name, t, provisional_report);
    let out = todo_eval_command(&input)?;
    if runner::json_bool_field(&out, "ok") == Some(false) {
        return Err("todo-eval returned ok=false".to_string());
    }
    Ok(parse_todo_gate_output(&out))
}

/// Review prompt for heuristic Todo candidates. The Todo scanner is advisory:
/// the review framework confirms whether any candidate is real open work; a
/// `VERDICT: FAIL` bounces back to the executor through the normal review path.
fn todo_review_prompt(
    executor: &str,
    task_id: i64,
    report_id: i64,
    items: &[TodoGateItem],
) -> String {
    let mut details = String::new();
    for item in items.iter().take(6) {
        details.push_str(&format!(
            "- [{}] {} (id={}, priority={}, lifecycle={})\n  evidence: {}\n  candidate action: {}\n",
            item.category,
            one_line(&item.title, 160),
            item.id,
            item.priority,
            item.lifecycle,
            one_line(&item.evidence, 260),
            one_line(&item.suggested_prompt, 240),
        ));
    }
    format!(
        "[todo-confirmation review] @{} Task #{} report #{} closed cleanly without structured open obligations, \n\
         but the heuristic Todo scanner proposed the unconfirmed candidates below. The review packet (diff, \n\
         deterministic applet receipts, narrative) is auto-attached from report #{}. Confirm them against the task, \n\
         report, packet and evidence. Do not invent new scope and do not dispatch another agent: decide directly in ONE round.\n\n{}\n\
         Return a structured verdict:\n\
         - `VERDICT: PASS` if every candidate is already closed / a false positive (brief evidence);\n\
         - `VERDICT: FAIL` with concrete findings if any candidate is real open work; the harness bounces the findings \n\
           straight back to @{} as a task.",
        executor, task_id, report_id, report_id, details, executor
    )
}

fn main() {
    let cfg = parse_args();
    let mut log = Logger::new(&cfg.log_file);
    let _ = fs::create_dir_all(&cfg.workdir);
    let _ = fs::create_dir_all(&cfg.session_dir);
    let bin = runner_binary(&cfg);
    if !runner_in_path(bin) {
        log.log(&format!("preflight failed: runner '{}' not found in PATH; refusing to register", bin));
        std::process::exit(1);
    }
    let missing_tools = preflight_missing_tools(&cfg);
    if missing_tools.is_empty() {
        log.log(&format!("preflight ok: runner={} lint+core tools present in PATH", bin));
    } else {
        log.log(&format!("preflight warn: runner={} missing tools in PATH: {}", bin, missing_tools.join(", ")));
    }
    log.log(&format!("start: name={} harness={} runner={} model={} server={} reply_to={} slots={} turn_timeout={}s turn_silence_kill={}s turn_cap={}s",
                     cfg.name, cfg.harness_name, cfg.runner, cfg.model, cfg.server, cfg.reply_to, cfg.concurrency,
                     cfg.turn_timeout_secs, cfg.turn_silence_kill_secs, cfg.turn_cap_secs));
    let server_urls = parse_server_urls(&cfg.server);
    let active_server_idx = Arc::new(AtomicUsize::new(0));
    let mut server_idx: usize = 0;
    let mut consec_poll_errs: u32 = 0;
    let (cca, ccert, ckey, ccn) = (cstr(&cfg.ca), cstr(&cfg.cert), cstr(&cfg.key), cstr(&cfg.server_cn));
    let mut c = unsafe { mbp_new(cstr(&server_urls[0]).as_ptr(), cca.as_ptr(), ccert.as_ptr(), ckey.as_ptr(), ccn.as_ptr()) };
    if c.is_null() { eprintln!("mbp_new failed"); std::process::exit(1); }
    let (cname, charness, ccaps, cgroups, ctopics) = (cstr(&cfg.name), cstr(&cfg.harness_name), cstr(&cfg.caps), cstr(&cfg.groups), cstr(&cfg.topics));
    let mut registered = false;
    for attempt in 1..=30 {
        let rc = unsafe { mbp_register_slots(c, cname.as_ptr(), charness.as_ptr(), ccaps.as_ptr(),
                                             cgroups.as_ptr(), ctopics.as_ptr(), cfg.concurrency as c_int) };
        if rc == 0 { registered = true; break; }
        log.log(&format!("register attempt {} failed: {}", attempt, last_err(c)));
        thread::sleep(Duration::from_millis(1000));
    }
    if !registered { log.log("could not register; giving up"); unsafe { mbp_free(c) }; std::process::exit(1); }
    log.log(&format!("registered with {} slot(s); waiting for tasks", cfg.concurrency));

    let (tx, rx) = mpsc::channel::<Task>();
    let rx = Arc::new(Mutex::new(rx));
    let active = Arc::new(AtomicUsize::new(0));
    let active_watchers = Arc::new(AtomicUsize::new(0));
    let turns = Arc::new(AtomicI64::new(0));
    let last_activity = Arc::new(Mutex::new(Instant::now()));
    let stop = Arc::new(AtomicBool::new(false));
    // The mailbox hands out unacked messages, so a task stays visible to later
    // polls while a worker runs it. Track what is already in flight.
    let in_flight = Arc::new(Mutex::new(std::collections::HashSet::<i64>::new()));
    // Running message id -> the message it replies to, so a control message may
    // name either the task or its thread root.
    let threads_map = Arc::new(Mutex::new(std::collections::HashMap::<i64, i64>::new()));

    let cancels: Arc<Mutex<std::collections::HashMap<i64, Arc<CancelHandle>>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    // A message this agent will not act on stays queued; log it once, not on
    // every poll.
    let skipped: Arc<Mutex<std::collections::HashSet<i64>>> =
        Arc::new(Mutex::new(std::collections::HashSet::new()));
    let barrier_path = format!("{}/{}.join_barrier.tsv", cfg.session_dir, cfg.name);
    let join_barrier: Arc<Mutex<JoinBarrier>> = Arc::new(Mutex::new(JoinBarrier::load_persistent(barrier_path)));
    let mut workers = Vec::new();
    for slot in 0..cfg.concurrency {
        let (cfg_w, rx_w) = (cfg.clone(), Arc::clone(&rx));
        let (active_w, watchers_w, turns_w) = (Arc::clone(&active), Arc::clone(&active_watchers), Arc::clone(&turns));
        let (act_w, stop_w) = (Arc::clone(&last_activity), Arc::clone(&stop));
        let threads_w = Arc::clone(&threads_map);
        let inflight_w = Arc::clone(&in_flight);
        let cancels_w = Arc::clone(&cancels);
        let join_w = Arc::clone(&join_barrier);
        let srv_idx_w = Arc::clone(&active_server_idx);
        workers.push(thread::spawn(move || worker_loop(cfg_w, slot, rx_w, active_w, watchers_w, turns_w, act_w, stop_w, inflight_w, cancels_w, threads_w, join_w, srv_idx_w)));
    }

    unsafe {
        signal(SIGUSR1, handle_sigusr1);
        signal(SIGTERM, handle_sigterm);
        signal(SIGINT, handle_sigterm);
    }
    let exe_path = self_exe_path();
    let start_bin_fp = exe_path.as_deref().and_then(binary_fingerprint);
    let mut update_pending = false;
    let mut drain_claim_paused = false;
    let mut drain_overdue_logged = false;
    let mut drain_is_sigusr1 = false;
    let mut drain_started_at: Option<Instant> = None;
    let drain_marker = format!("/tmp/relay-draining-{}", cfg.name);
    if env::var_os("RELAY_ROLLING_SUCCESSOR").is_none() {
        let _ = fs::remove_file(&drain_marker);
    }
    let is_rolling_successor = env::var_os("RELAY_ROLLING_SUCCESSOR").is_some();
    let rolling_args: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    let mut rolling_spawn_attempts: u32 = 0;
    let mut rolling_spawned = false;
    let mut rolling_last_attempt: Option<Instant> = None;
    let mut rolling_child: Option<std::process::Child> = None;
    let mut rolling_spawned_at: Option<Instant> = None;
    let mut rolling_drain_requested = false;
    let mut last_update_check = Instant::now();
    let mut last_gc_check = Instant::now() - Duration::from_secs(1800);
    let mut first_started: Option<Instant> = None;
    loop {
        if TERM_SIGNAL.load(Ordering::SeqCst) {
            stop.store(true, Ordering::SeqCst);
            let active_cancels: Vec<Arc<CancelHandle>> = cancels.lock().unwrap().values().cloned().collect();
            for tok in active_cancels {
                tok.request_stop();
            }
            let inflight_ids: Vec<i64> = in_flight.lock().unwrap().iter().copied().collect();
            for tid in &inflight_ids {
                release_task(c, &cfg.name, *tid, &mut log);
            }
            let _ = fs::remove_file(&drain_marker);
            log.log(&format!("SIGTERM/SIGINT received — released {} in-flight lease(s); exiting cleanly", inflight_ids.len()));
            break;
        }
        if last_gc_check.elapsed() >= Duration::from_secs(1800) {
            last_gc_check = Instant::now();
            let pct = worktree::disk_usage_pct(&cfg.worktree_root)
                .or_else(|| worktree::disk_usage_pct(&cfg.workdir))
                .unwrap_or(0);
            let ttl_secs: u64 = if pct >= 85 { 4 * 3600 } else { 24 * 3600 };
            let active_roots: std::collections::HashSet<i64> = threads_map.lock().unwrap().values().copied().collect();
            let wt_n = if !cfg.worktree_root.trim().is_empty() {
                worktree::gc_stale_worktrees(&cfg.worktree_repo, &cfg.worktree_root, &active_roots, ttl_secs)
            } else {
                0
            };
            let wd_n = if cfg.workdir.contains("/relay-agents/work/") {
                worktree::gc_stale_workdir_scratch(&cfg.workdir, ttl_secs)
            } else {
                0
            };
            if wt_n > 0 || wd_n > 0 || pct >= 90 {
                log.log(&format!(
                    "disk-gc: disk_used={}% ttl={}h reclaimed worktrees={} workdir_scratch={}",
                    pct, ttl_secs / 3600, wt_n, wd_n
                ));
            }
        }
        if !update_pending && DRAIN_SIGNAL.load(Ordering::SeqCst) {
            update_pending = true;
            drain_claim_paused = true;
            drain_is_sigusr1 = true;
            drain_started_at = Some(Instant::now());
            let _ = fs::write(&drain_marker, format!("{}\n", std::process::id()));
            let cur = active.load(Ordering::SeqCst);
            log.log(&format!("SIGUSR1 drain requested — stopping new claims; waiting for {} active slot(s) to finish", cur));
        }
        if let (Some(path), Some(fp)) = (exe_path.as_deref(), start_bin_fp) {
            if !update_pending && last_update_check.elapsed() >= Duration::from_secs(15) {
                last_update_check = Instant::now();
                if binary_update_ready(path, fp, Duration::from_secs(3)) {
                    update_pending = true;
                    drain_claim_paused = true;
                    drain_started_at = Some(Instant::now());
                    let _ = fs::write(&drain_marker, format!("{}\n", std::process::id()));
                    let cur = active.load(Ordering::SeqCst);
                    if cur > 0 {
                        log.log(&format!("binary updated on disk ({}) — bounded drain ({}s max) for {} active slot(s)",
                                         path.display(), MAX_AUTO_DRAIN_SECS, cur));
                    } else {
                        log.log(&format!("binary updated on disk ({}) — idle, exiting for auto-restart", path.display()));
                    }
                }
            }
        }
        // Claims never come back to an outdated image: the gate is derived from
        // `drain_action`, so crossing the 180s deadline can only add an
        // escalation line, never reopen claiming.
        let drain_step = drain_action(
            drain_claim_paused,
            drain_is_sigusr1,
            drain_started_at.map(|started| started.elapsed()),
            Duration::from_secs(MAX_AUTO_DRAIN_SECS),
            drain_overdue_logged,
        );
        drain_claim_paused = drain_step != DrainAction::Claim;
        if drain_step == DrainAction::PausedOverdue {
            drain_overdue_logged = true;
            log.log(&format!(
                "auto-update drain exceeded {}s with {} active slot(s) and {} async watcher(s) still running; claims stay paused for this outdated image, a bounded rolling successor serves new work, and this process exits once its in-flight work is idle",
                MAX_AUTO_DRAIN_SECS,
                active.load(Ordering::SeqCst),
                active_watchers.load(Ordering::SeqCst),
            ));
        }
        if drain_marker_removable(drain_step, is_rolling_successor) {
            // Not draining: drop a stale marker left by an earlier drain. A
            // rolling successor inherits the outdated parent's marker until the
            // parent exits.
            let _ = fs::remove_file(&drain_marker);
        }
        if let Some(child) = rolling_child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                log.log(&format!("rolling successor pid={} exited ({})", child.id(), status));
                rolling_child = None;
                rolling_spawned = false;
                rolling_spawned_at = None;
                rolling_last_attempt = Some(Instant::now());
                rolling_drain_requested = false;
            }
        }
        let auto_drain_overdue = !drain_is_sigusr1
            && drain_started_at
                .map(|started| started.elapsed() >= Duration::from_secs(MAX_AUTO_DRAIN_SECS))
                .unwrap_or(false);
        if !rolling_spawned
            && rolling_successor_action(
                drain_is_sigusr1,
                auto_drain_overdue,
                rolling_spawn_attempts,
                rolling_last_attempt.map(|at| at.elapsed()),
            ) == RollingAction::Spawn
        {
            rolling_spawn_attempts += 1;
            rolling_last_attempt = Some(Instant::now());
            match exe_path.as_deref() {
                Some(path) => match spawn_rolling_successor(path, &rolling_args) {
                    Ok(child) => {
                        rolling_spawned = true;
                        rolling_spawned_at = Some(Instant::now());
                        log.log(&format!(
                            "rolling successor spawned pid={} from {} (attempt {}/{}) while old image drains {} active slot(s) and {} async watcher(s)",
                            child.id(), path.display(), rolling_spawn_attempts, MAX_ROLLING_SPAWN_ATTEMPTS,
                            active.load(Ordering::SeqCst), active_watchers.load(Ordering::SeqCst),
                        ));
                        rolling_child = Some(child);
                    }
                    Err(error) => {
                        log.log(&format!(
                            "rolling successor spawn failed (attempt {}/{}): {}",
                            rolling_spawn_attempts, MAX_ROLLING_SPAWN_ATTEMPTS, error,
                        ));
                    }
                },
                None => {
                    log.log("rolling successor spawn skipped: current executable path unavailable");
                }
            }
        }
        if update_pending
            && active.load(Ordering::SeqCst) == 0
            && active_watchers.load(Ordering::SeqCst) == 0
            && in_flight.lock().unwrap().is_empty()
        {
            // systemd's default KillMode=control-group reaps every process in
            // the unit when the main process exits. Ask the rolling successor
            // to drain and exit first so the supervisor restart never kills a
            // turn or lease that the successor still owns.
            let mut waiting_for_rolling = false;
            if let Some(child) = rolling_child.as_mut() {
                waiting_for_rolling = true;
                // Give a freshly spawned child time to install its SIGUSR1
                // handler before asking it to drain.
                let signal_ready = rolling_spawned_at
                    .map(|at| at.elapsed() >= Duration::from_secs(2))
                    .unwrap_or(true);
                if !rolling_drain_requested && signal_ready {
                    rolling_drain_requested = true;
                    let pid = child.id() as i32;
                    // SAFETY: kill(2) with the pid of the child we spawned.
                    let rc = unsafe { kill(pid, SIGUSR1) };
                    if rc == 0 {
                        log.log(&format!(
                            "old drain idle; sent SIGUSR1 to rolling successor pid={} to finish its turns before old exit",
                            pid
                        ));
                    } else {
                        log.log(&format!(
                            "old drain idle; failed to signal rolling successor pid={} (rc={}); waiting for it to exit",
                            pid, rc
                        ));
                    }
                }
            }
            if !waiting_for_rolling {
                let _ = fs::remove_file(&drain_marker);
                log.log("all slots and async wait watchers idle; exiting cleanly for supervisor auto-update restart");
                break;
            }
        }
        let done = turns.load(Ordering::SeqCst);
        let idle_since = *last_activity.lock().unwrap();
        if self_exit_due(done, cfg.max_turns, idle_since, first_started, cfg.idle_exit_secs, cfg.wait_kickoff_secs) {
            if cfg.max_turns > 0 && done >= cfg.max_turns {
                log.log(&format!("reached max turns ({})", cfg.max_turns));
            } else if done > 0 {
                log.log("idle; exiting");
            } else {
                log.log("no kickoff; exiting");
            }
            break;
        }
        if first_started.is_none() { first_started = Some(Instant::now()); }
        let free = (cfg.concurrency as usize).saturating_sub(active.load(Ordering::SeqCst));
        let inflight_n = in_flight.lock().unwrap().len();
        // Ask for in-flight + free + coalescing lookahead so sibling callbacks for the
        // same thread are seen together and coalesced into one turn.
        let want = (free + inflight_n + 8).clamp(8, 100) as c_int;
        let mut msgs: *mut MbpMsg = std::ptr::null_mut();
        let mut n: c_int = 0;
        // Always long-poll (bounded to <=15s so presence stays fresh inside the
        // 45s online window): claimed tasks are leased and skipped by the server,
        // so a saturated agent wakes immediately when a control or shutdown arrives.
        let poll_wait = if drain_claim_paused { 1500 } else { cfg.wait_ms.clamp(0, 15000) } as c_int;
        let rc = unsafe { mbp_poll(c, cname.as_ptr(), poll_wait, want, &mut msgs, &mut n) };
        if rc == -2 { log.log("mailbox reports agent closed (410); exiting"); break; }
        if rc != 0 {
            consec_poll_errs = consec_poll_errs.saturating_add(1);
            let wait_s = poll_backoff_secs(consec_poll_errs);
            log.log(&format!("poll failed (err #{}, backoff {}s): {}", consec_poll_errs, wait_s, last_err(c)));
            if server_urls.len() > 1 && consec_poll_errs >= 2 {
                server_idx = (server_idx + 1) % server_urls.len();
                let next_url = &server_urls[server_idx];
                let nc = unsafe { mbp_new(cstr(next_url).as_ptr(), cca.as_ptr(), ccert.as_ptr(), ckey.as_ptr(), ccn.as_ptr()) };
                if !nc.is_null() {
                    unsafe { mbp_free(c); }
                    c = nc;
                    active_server_idx.store(server_idx, Ordering::SeqCst);
                    log.log(&format!("failover: switched relay endpoint -> {}", next_url));
                    let _ = unsafe { mbp_register_slots(c, cname.as_ptr(), charness.as_ptr(), ccaps.as_ptr(), cgroups.as_ptr(), ctopics.as_ptr(), cfg.concurrency as c_int) };
                }
            }
            thread::sleep(Duration::from_secs(wait_s));
            continue;
        }
        consec_poll_errs = 0;
        let mut dispatched = 0usize;
        // Release any fan-in barrier that exceeded idle join_timeout_secs or 2h hard cap (even when mailbox is quiet).
        if !drain_claim_paused {
            let timed_out_joins = join_barrier.lock().unwrap().collect_timed_out(
                Duration::from_secs(cfg.join_timeout_secs),
                Duration::from_secs(7200),
            );
            for (gid, jbody, jreply, jdepth, jchain) in timed_out_joins {
                if active.load(Ordering::SeqCst) < cfg.concurrency as usize {
                    active.fetch_add(1, Ordering::SeqCst);
                    let token = Arc::new(CancelHandle::new());
                    cancels.lock().unwrap().insert(gid, Arc::clone(&token));
                    threads_map.lock().unwrap().insert(gid, jreply);
                    log.log(&format!("fan-in join barrier timed out for parent #{}; waking coordinator", gid));
                    let _ = tx.send(Task { id: gid, from: "relay-join".into(), kind: "msg".into(), body: jbody, reply_to: jreply, depth: jdepth, chain: jchain, cancel: token });
                    dispatched += 1;
                }
            }
        }
        if n <= 0 || msgs.is_null() { continue; }
        let raw_batch: Vec<PolledMsg> = (0..n as usize).map(|i| unsafe {
            let m = &*msgs.add(i);
            let cstr_or = |p: *mut c_char| if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().to_string() };
            PolledMsg {
                id: m.id,
                from: cstr_or(m.from),
                kind: cstr_or(m.kind),
                body: cstr_or(m.body),
                reply_to: m.reply_to,
                depth: m.depth as i32,
                chain: cstr_or(m.chain).split(',').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect(),
                recipients: cstr_or(m.recipients).split(',').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect(),
                absorbed_ids: Vec::new(),
            }
        }).collect();
        let polled_batch = if drain_claim_paused {
            raw_batch
        } else {
            coalesce_same_thread_callbacks(raw_batch, &cfg.name, |mid, rep| resolve_thread_root(&cfg, mid, rep))
        };
        let mut skipped_for_drain = false;
        for pm in polled_batch {
            let PolledMsg { id, from, kind, body, reply_to, depth, chain, recipients, absorbed_ids } = pm;
            if drain_claim_paused && kind != "shutdown" && kind != "control" {
                // Bounded drain active: leave regular work queued without spamming poll logs.
                skipped_for_drain = true;
                continue;
            }
            if !absorbed_ids.is_empty() {
                log.log(&format!("coalesced {} same-thread callback(s) {:?} into #{}", absorbed_ids.len(), absorbed_ids, id));
            }
            if kind == "shutdown" || kind == "control" {
                log.log(&format!("message #{} from={} kind={} reply_to={} depth={} bytes={}",
                                 id, from, kind, reply_to, depth, body.len()));
            }
            if kind == "shutdown" {
                log.log(&format!("shutdown message #{} received; exiting", id));
                consume(c, &cfg, id, &mut log);
                stop.store(true, Ordering::SeqCst);
                break;
            }
            if kind == "control" {
                let lower = body.trim().to_ascii_lowercase();
                let target = body.split_whitespace()
                    .find_map(|w| w.trim_start_matches('#').parse::<i64>().ok());
                if lower.starts_with("compact") {
                    if let Some(tid) = target {
                        let root = resolve_thread_root(&cfg, tid, tid);
                        let key = thread_session_key(root);
                        if flavor(&cfg) == Flavor::PiJson {
                            let cfg_c = cfg.clone();
                            let log_file = cfg.log_file.clone();
                            thread::spawn(move || {
                                let mut clog = Logger::new(&log_file);
                                compact_pi_session(&cfg_c, &key, &cfg_c.workdir, &mut clog);
                            });
                            log.log(&format!("control #{}: compact requested for session {}", id, thread_session_key(root)));
                        } else {
                            log.log(&format!("control #{}: runner {} auto-compacts natively (session {})", id, cfg.runner, key));
                        }
                    } else {
                        log.log(&format!("control #{}: compact missing task id in {:?}", id, body));
                    }
                    consume(c, &cfg, id, &mut log);
                    continue;
                }
                // "stop <task-id>" interrupts the runner for that task.
                let target = body.split_whitespace()
                    .find_map(|w| w.trim_start_matches('#').parse::<i64>().ok());
                match target {
                    Some(tid) => {
                        // The operator may name the thread root instead of the
                        // running message; both mean "stop that work".
                        // Stop means "stop this work": the named task and every
                        // running task inside its thread.
                        let hits = {
                            let cancels = cancels.lock().unwrap();
                            let threads = threads_map.lock().unwrap();
                            let mut out: Vec<(i64, Arc<CancelHandle>)> = Vec::new();
                            if let Some(tok) = cancels.get(&tid) { out.push((tid, Arc::clone(tok))); }
                            for (task, root) in threads.iter() {
                                if *root == tid && *task != tid {
                                    if let Some(tok) = cancels.get(task) {
                                        out.push((*task, Arc::clone(tok)));
                                    }
                                }
                            }
                            out
                        };
                        if hits.is_empty() {
                            log.log(&format!("control #{}: task #{} is not running", id, tid));
                        } else {
                            for (task, tok) in &hits {
                                tok.request_stop();
                                log.log(&format!("control #{}: stop requested for task #{}", id, task));
                            }
                        }
                    }
                    None => log.log(&format!("control #{}: unrecognized body {:?}", id, body)),
                }
                consume(c, &cfg, id, &mut log);
                continue;
            }
            if !cfg.trigger_kinds_vec().iter().any(|k| k == &kind) {
                if !note_skip(&skipped, id) {
                    log.log(&format!("skip message #{} (kind {} not enabled here)", id, kind));
                }
                continue;
            }
            if !should_trigger_for_mentions(&cfg.name, &body, depth) {
                let direct = is_direct_recipient(&cfg.name, &recipients);
                if direct {
                    // Explicitly addressed to this agent, but the body names a
                    // different agent: consume it instead of leaving a poison
                    // queue entry that every poll returns forever.
                    if !note_skip(&skipped, id) {
                        log.log(&format!("skip direct message #{} (body mentions another agent); consuming to clear queue", id));
                    }
                    consume(c, &cfg, id, &mut log);
                    continue;
                }
                // The mailbox narrows a broadcast to the agents it names, so
                // this is a legacy or malformed message: leave it queued for
                // whoever it names instead of consuming it for them.
                if !note_skip(&skipped, id) {
                    log.log(&format!("skip message #{} (addressed to another agent)", id));
                }
                continue;
            }
            let mut body = body;
            let mut reply_to = reply_to;
            let mut depth = depth;
            let mut chain = chain;
            if kind == "msg" {
                if let Some(child_id) = parse_callback_subtask_id(&body) {
                    match join_barrier.lock().unwrap().ingest_callback(child_id, &from, &body) {
                        JoinAction::PassThrough => {}
                        JoinAction::Hold { settled, expected } => {
                            log.log(&format!("fan-in barrier holding callback #{} (subtask #{}, {}/{} settled)", id, child_id, settled, expected));
                            consume(c, &cfg, id, &mut log);
                            continue;
                        }
                        JoinAction::IgnoreLate => {
                            log.log(&format!("fan-in barrier ignoring late callback #{} (subtask #{})", id, child_id));
                            consume(c, &cfg, id, &mut log);
                            continue;
                        }
                        JoinAction::Release { combined_body, reply_to: jreply, depth: jdepth, chain: jchain } => {
                            log.log(&format!("fan-in barrier released on callback #{} (subtask #{})", id, child_id));
                            body = combined_body;
                            reply_to = jreply;
                            depth = jdepth;
                            chain = jchain;
                        }
                    }
                }
            }
            if active.load(Ordering::SeqCst) >= cfg.concurrency as usize {
                // Every slot is busy: leave new tasks queued, log once per id, and avoid tight spin.
                if !note_skip(&skipped, id) {
                    log.log(&format!("skip message #{} (no free slot)", id));
                }
                thread::sleep(Duration::from_millis(500));
                continue;
            }
            {
                let mut seen = in_flight.lock().unwrap();
                if !seen.insert(id) {
                    if !note_skip(&skipped, id) {
                        log.log(&format!("skip message #{} (already in flight)", id));
                    }
                    continue;
                }
            }
            // Serialize tasks sharing the same thread_root within this agent so two
            // concurrent slots never collide on the same Codex/Claude/Agy session lock
            // ("thread-store conflict: already has an active writer") or worktree.
            let msg_root = resolve_thread_root(&cfg, id, reply_to);
            if has_active_thread_session(&threads_map.lock().unwrap(), msg_root) {
                in_flight.lock().unwrap().remove(&id);
                if !note_skip(&skipped, id) {
                    log.log(&format!("defer message #{} (thread t{} already active in another slot)", id, msg_root));
                }
                continue;
            }
            // Execution permission is the lease, not the queue entry: the log
            // serializes claims, so a redelivered or replayed message can never
            // run twice. Losing the race is a normal, silent outcome.
            if !claim_task(c, &cfg.name, id, claim_lease_ms(&cfg), &mut log) {
                in_flight.lock().unwrap().remove(&id);
                continue;
            }
            for aid in &absorbed_ids {
                consume(c, &cfg, *aid, &mut log);
            }
            log.log(&format!("message #{} from={} kind={} reply_to={} depth={} bytes={}",
                             id, from, kind, reply_to, depth, body.len()));
            active.fetch_add(1, Ordering::SeqCst);
            let token = Arc::new(CancelHandle::new());
            cancels.lock().unwrap().insert(id, Arc::clone(&token));
            threads_map.lock().unwrap().insert(id, msg_root);
            if let Err(e) = tx.send(Task { id, from, kind, body, reply_to, depth, chain, cancel: token }) {
                log.log(&format!("worker channel closed: {}", e));
                active.fetch_sub(1, Ordering::SeqCst);
                in_flight.lock().unwrap().remove(&id);
                threads_map.lock().unwrap().remove(&id);
                cancels.lock().unwrap().remove(&id);
                break;
            }
            dispatched += 1;
        }
        unsafe { mbp_msgs_free(msgs, n) };
        // Every returned message was already in flight: back off instead of
        // spinning on the same queue head.
        if dispatched == 0 {
            thread::sleep(Duration::from_millis(if skipped_for_drain { 1500 } else { 150 }));
        }
        if stop.load(Ordering::SeqCst) { break; }
    }

    stop.store(true, Ordering::SeqCst);
    drop(tx);
    for w in workers { let _ = w.join(); }
    log.log(&format!("done: turns={} slots={}", turns.load(Ordering::SeqCst), cfg.concurrency));
    unsafe { mbp_free(c) };
}

impl Config {
    fn trigger_kinds_vec(&self) -> Vec<String> {
        self.trigger_kinds.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    }
}

#[cfg(test)]
mod tests;
