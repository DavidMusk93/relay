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

mod preflight;
mod runner;
mod scheduler;
mod sha256;
mod worktree;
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
    model: String,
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
    idle_exit_secs: u64,
    wait_kickoff_secs: u64,
    wait_ms: i64,
    turn_timeout_secs: u64,
    turn_silence_kill_secs: u64,
    turn_cap_secs: u64,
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
            preamble_mode: "first".into(), model: String::new(), thinking: String::new(),
            caps: String::new(), groups: String::new(), topics: String::new(), reply_to: String::new(),
            workdir: String::new(), worktree_repo: String::new(), worktree_base: String::new(), worktree_root: String::new(),
            feedback_ledger: String::new(),
            sync_repos: String::new(), tools_hint: String::new(), post_lint: true,
            session_dir: String::new(), preamble: String::new(),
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
                 Waiting & reporting: do NOT run bare `sleep N` (N>=30) to pace status updates or blindly wait for jobs — relay-loop reports 1-minute progress pulses automatically; prefer condition waits (`wait $pid`, `while kill -0`, `tail -f | grep -m1`) or emit a `relay-wait` fenced block (`check:`, `interval:`, `timeout:`, `after:`, `resume:`) to release your concurrency slot while relay-loop polls externally and resumes your bound session on completion. \
                 Long-horizon completion & ownership: (1) never declare done (`successor_id: none`) while any requested acceptance item lacks concrete verification evidence; (2) enforce environment-scope closure: local CI/build pass NEVER closes remote/daily/scheduled CI, permission approval, E2E, or prod/seed rollout — track each item explicitly in a ```relay-contract block (`- [ ] item-example (contract_id=contract-example environment=local scope=item-example) — summary` / `- [x] item-example — evidence`; these example values are placeholders, replace them with the real item and contract ids and never copy them), where a covering ```relay-dispatch body carries `contract_id=contract-example environment=local scope=item-example covers=item-example reference_valid=true`; omit `reference=` on an item or dispatch body unless the real sibling/task id is already known (when present it must equal that task's own id, never another task's id and never your own message id); (3) on cross-repo blockers or missing capabilities (missing config switch, hardcoded budget/limit, missing test hook, unmerged MR), immediately `relay-dispatch` an ACTIONABLE IMPLEMENTATION task (code + test + MR) to the owning specialist — NEVER waste a turn sending a passive read-only confirmation ping — and continue parallelizable work; (4) once pre-merge CI is `all_passed`, ignore `review_not_passed` and merge directly — never wait for or poll post-merge CI; (5) drain/stop background probes before emitting the final report so no stale wakeup overwrites it; (6) minimal-approval & action-first principle: your isolated task worktree (`slot-*` / `task-*`) ALREADY has full write/test/commit/MR authority — NEVER claim missing worktree authorization or return a read-only check when assigned an implementation/fix task; implement the code + tests + MR directly. NEVER ask human approval for routine engineering work (isolated worktrees, code edits, local/CI unit tests, `tla-ts`, offline E2E, MR creation/merge after pre-merge green, read-only probes, tmp cleanup); emit a ```relay-approve block (`item:`, `target:`, `scope:`, `risks:`, `constraints:`) ONLY for the 3 irreversible/high-blast-radius gates: (a) mutating/restarting shared online production services or prod metadata/load-bearing hosts, (b) lifting an explicit operator-issued `stopped by operator` halt, or (c) external org/owner access/quota grants; when every remaining open obligation (incomplete `successor_id` and each open `relay-contract` item) is blocked ONLY on human authorization, emit one ```relay-blocker block per obligation (`kind: human-authorization`, `target: successor` or `target: item:<contract-id>`, `owner:`, `reason:`); prose wording and an unbound relay-approve card are not blockers; (7) Relay framework boundary: business agents MUST NOT edit `/root/relay` or wait for Relay worktree write authorization — when you discover any Relay framework defect (scheduler, escalation, rendering, permissions, worktree), emit a ```relay-feedback block (`category:`, `severity:`, `title:`, `body:` with repro/evidence/TLA+ path) so Relay maintainers handle it centrally, and close your own side (`successor_id: none`); (8) lean single-owner execution: one specialist owns a fix/E2E end-to-end — minimize handoffs, NEVER invent offline side-quests or meta-verification tasks when the primary goal is blocked, and NEVER dispatch another agent to re-audit work already merged and passing on `origin/main`."),
            trigger_kinds: "task,msg,review".into(),
            concurrency: 1, allow_dispatch: true, max_dispatch_depth: 5, max_dispatch_per_turn: 6,
            agent_tier: "standard".into(), role: "executor".into(), max_gate_retries: 1, l1_review_agent: String::new(), escalation_agent: String::new(), join_timeout_secs: 1800,
            max_turns: 6, max_session_turns: 0, max_session_tokens: 0,
            idle_exit_secs: 180, wait_kickoff_secs: 240, wait_ms: 15000,
            turn_timeout_secs: 900, turn_silence_kill_secs: 1200, turn_cap_secs: 28800,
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
        "model" => cfg.model = v,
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
        "idle_exit" | "idle-exit" => cfg.idle_exit_secs = v.parse().unwrap_or(cfg.idle_exit_secs),
        "wait_kickoff" | "wait-kickoff" => cfg.wait_kickoff_secs = v.parse().unwrap_or(cfg.wait_kickoff_secs),
        "wait_ms" | "wait-ms" => cfg.wait_ms = v.parse().unwrap_or(cfg.wait_ms),
        "turn_timeout" | "turn-timeout" => cfg.turn_timeout_secs = v.parse().unwrap_or(cfg.turn_timeout_secs),
        "turn_silence_kill" | "turn-silence-kill" => cfg.turn_silence_kill_secs = v.parse().unwrap_or(cfg.turn_silence_kill_secs),
        "turn_cap" | "turn-cap" => cfg.turn_cap_secs = v.parse().unwrap_or(cfg.turn_cap_secs),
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

fn full_preamble(cfg: &Config) -> String {
    let p = cfg.preamble.trim();
    let h = cfg.nmem_hint.trim();
    match (p.is_empty(), h.is_empty()) {
        (true, true) => String::new(),
        (false, true) => p.to_string(),
        (true, false) => h.to_string(),
        (false, false) => format!("{}\n{}", p, h),
    }
}

fn build_agy_prompt(cfg: &Config, prompt: &str) -> String {
    let pre = full_preamble(cfg);
    if pre.is_empty() { prompt.to_string() } else { format!("{}\n\n{}", pre, prompt) }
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
fn truncate_reply(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes { return s.to_string(); }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) { end -= 1; }
    let mut out = s[..end].to_string();
    out.push_str("\n...[truncated by relay-loop]");
    out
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

/// Output-derived task side effects (dispatch, feedback, contract items, waits)
/// are only parsed for a non-cancelled turn with no provider billing failure.
/// Preamble-only text from a rejected 402 turn must not trigger mutations.
fn output_side_effects_allowed(res: &RunResult) -> bool {
    !res.cancelled && !res.output.trim().is_empty() && provider_billing_detail(res).is_none()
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

/// `turns_last tokens_last` for this thread's bound session.
fn budget_path(cfg: &Config, key: &str) -> String {
    format!("{}/{}.{}.budget", cfg.session_dir, cfg.name, key)
}

fn read_budget(cfg: &Config, key: &str) -> (u64, u64) {
    let Ok(raw) = fs::read_to_string(budget_path(cfg, key)) else { return (0, 0) };
    let mut it = raw.split_whitespace().filter_map(|v| v.parse::<u64>().ok());
    (it.next().unwrap_or(0), it.next().unwrap_or(0))
}

fn write_budget(cfg: &Config, key: &str, turns: u64, last_tokens: u64) {
    let _ = fs::create_dir_all(&cfg.session_dir);
    let _ = fs::write(budget_path(cfg, key), format!("{} {}\n", turns, last_tokens));
}

fn rotation_due(turns: u64, last_tokens: u64, max_turns: u64, max_tokens: u64) -> bool {
    (max_turns > 0 && turns >= max_turns) || (max_tokens > 0 && last_tokens >= max_tokens)
}

fn rotate_session(cfg: &Config, key: &str) {
    clear_session_id(cfg, key);
    let _ = fs::remove_file(seed_path(cfg, key));
    let _ = fs::remove_file(budget_path(cfg, key));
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

/// Marker proving which team-preamble *revision* already entered this
/// session's context: the file holds the sha256 of the injected text.
fn seed_path(cfg: &Config, key: &str) -> String {
    format!("{}/{}.{}.seeded", cfg.session_dir, cfg.name, key)
}

/// Fingerprint of everything Relay injects as team context: the harness
/// `preamble`, any `preamble_file` body folded into it, and the `nmem_hint`.
fn preamble_hash(cfg: &Config) -> String {
    sha256::hex(full_preamble(cfg).as_bytes())
}

/// The revision recorded by a seed marker, or `None` when the marker is absent
/// or carries a legacy `1\n` flag that says nothing about the rule content.
fn seeded_revision(cfg: &Config, key: &str) -> Option<String> {
    let raw = fs::read_to_string(seed_path(cfg, key)).ok()?;
    let marker = raw.trim();
    if marker.is_empty() || marker == "1" || marker == "0" { return None; }
    Some(marker.to_string())
}

/// Preambles are injected on the first turn of a session and again whenever the
/// rule text changes, so an already seeded session never keeps running on stale
/// rules. `every` re-injects on each turn, `never` suppresses injection.
fn preamble_due(cfg: &Config, key: &str) -> bool {
    let pre = full_preamble(cfg);
    if pre.trim().is_empty() { return false; }
    match cfg.preamble_mode.as_str() {
        "never" => false,
        "every" => true,
        _ => match seeded_revision(cfg, key) {
            Some(marker) => marker != preamble_hash(cfg),
            None => true,
        },
    }
}

/// Short form of a preamble digest for logs and reports.
fn short_revision(revision: &str) -> String {
    revision.chars().take(12).collect()
}

fn mark_seeded(cfg: &Config, key: &str, revision: &str) {
    let _ = fs::create_dir_all(&cfg.session_dir);
    let _ = fs::write(seed_path(cfg, key), format!("{}\n", revision));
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
            cmd.arg("--").arg(prompt);
            (cmd, None)
        }
        Flavor::ClaudeJson => {
            let mut cmd = Command::new(runner_bin(cfg));
            cmd.arg("-p").arg(prompt);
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
            let text = if preamble_due(cfg, session_key) {
                let pre = full_preamble(cfg);
                if pre.trim().is_empty() { prompt.to_string() } else { format!("{}\n\n{}", pre, prompt) }
            } else { prompt.to_string() };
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
}

fn parse_wait_spec(output: &str) -> Option<WaitSpec> {
    let mut in_block = false;
    let (mut check, mut resume) = (String::new(), String::new());
    let (mut interval_secs, mut timeout_secs, mut after_secs) = (30u64, 1800u64, 0u64);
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
                "interval" | "interval_secs" => interval_secs = val.parse::<u64>().unwrap_or(30).clamp(10, 300),
                "timeout" | "timeout_secs" => timeout_secs = val.parse::<u64>().unwrap_or(1800).clamp(30, 7200),
                "after" | "after_secs" | "delay" => after_secs = val.parse::<u64>().unwrap_or(0).clamp(10, 7200),
                "resume" | "prompt" | "message" => resume = val.to_string(),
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
    Some(WaitSpec { check, interval_secs, timeout_secs, after_secs, resume })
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
                let body = format!(
                    "@{} [relay-wait settled for #{}] {}\n\nResume instructions:\n{}",
                    cfg.name, task_id, outcome, spec.resume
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
    if cancelled || output.trim().is_empty() {
        return false;
    }
    let Some(wspec) = parse_wait_spec(output) else {
        return false;
    };
    let label = if wspec.check.is_empty() {
        format!("timer {}s", wspec.after_secs)
    } else {
        format!("check every {}s (timeout {}s)", wspec.interval_secs, wspec.timeout_secs)
    };
    log.log(&format!("task #{}: spawning async relay-wait watcher ({}) and releasing slot", task_id, label));
    notes.push(format!("async wait scheduled ({}) — slot releases at turn end", label));
    spawn_wait_watcher(
        cfg.clone(),
        wspec,
        task_id,
        thread_root,
        depth.max(1),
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
    format!(
        "{} requested by @{} (tier={}, task #{}, report #{}, reason: {}).\n\n\
         The review packet (changed files, diff patch, deterministic applet receipts, narrative) is auto-attached from report #{}. Judge it directly in ONE round and end with `VERDICT: PASS` or `VERDICT: FAIL` plus concrete `path:line` findings (no redesign, no new scope). Do NOT dispatch another agent and do NOT ask for another review round; a FAIL bounces straight back to @{} with your findings. Use the applets (`code-lint`, `md-lint`, `mr-lint`, `nmem-lint`) for deterministic checks instead of hand-rolled ones.{}",
        review_tier_label, requester, tier, task_id, report_id,
        one_line(reason, 220), report_id, requester, diff_line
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

/// Preserve the substantive report produced on the primary turn when a short
/// gate-repair turn follows (prevents "Both gate failures are fixed" from
/// overwriting the actual task report).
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
        r.to_string()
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

/// SOTA Action-Closure Gate eligibility. A zero-dispatch incomplete report
/// still reaches the gate when lookup is unavailable (pre-#24614 behavior),
/// while a partial dispatch with unverifiable coverage defers instead of
/// dispatching on incomplete evidence.
fn sota_closure_gate_enabled(
    gate: &EscalationGateState,
    retain_escalation: bool,
    defer_review_for_lookup_unavailable: bool,
    tier: &str,
    res: &RunResult,
) -> bool {
    retain_escalation
        && (gate.incomplete_without_dispatch || !defer_review_for_lookup_unavailable)
        && tier == "sota"
        && res.succeeded
        && !res.cancelled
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
    // A provider billing rejection is not a reviewable execution defect: it is
    // routed to an operator blocker by the task loop and must not open a new
    // L1/SOTA review loop.
    if provider_billing_detail(res).is_some() {
        return None;
    }
    if cfg.agent_tier == "sota" || t.kind == "review" {
        return None;
    }
    // Reserve 1 final-arbitration hop above max_dispatch_depth (capped at mailbox MAX_DEPTH=8)
    // so a failure at the leaf of a depth-5 chain still wakes the reviewer/arbitrator.
    let esc_cap = (cfg.max_dispatch_depth + 1).min(8) as i32;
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
    let to = d.to.trim();
    if role_cannot_dispatch(cfg) {
        return Err(format!("role {} cannot dispatch", cfg.role.trim()));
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

/// Role lock: the dedicated reviewer (`@opencode`) and the self-iteration agent
/// (`@opendesign`) never hand work to another agent. Executors keep the existing
/// delegation budget; a reviewer only produces a verdict, and self-iteration
/// happens inside the agent's own turns.
fn role_cannot_dispatch(cfg: &Config) -> bool {
    matches!(cfg.role.trim(), "reviewer" | "self_iterator" | "self-iterator")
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
    let mut out = String::from("\nTeam roster (delegate cross-repo work via ```relay-dispatch):");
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
    let body = raw_body.trim();
    if body.is_empty() { return None; }
    if !body.starts_with('{') {
        return Some(format!("\n--- Auto-forwarded context from report #{} ---\n{}", rid, body));
    }
    let status = runner::json_str_field(body, "status").unwrap_or_default();
    let chip = runner::json_str_field(body, "chip").unwrap_or_default();
    let narrative = runner::json_str_field(body, "narrative").unwrap_or_default();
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
    let forwarded_ctx = preflight_forwarded_reports(cfg, &t.body);
    let thread_root = resolve_thread_root(cfg, t.id, t.reply_to);
    let lead_directives = preflight_thread_lead_directives(cfg, thread_root, t.id);
    if is_resume && t.kind != "review" {
        return format!(
            "[relay mailbox message #{} from {} · kind {}{}]\n{}{}{}\n\n---\nReply to {}. {}.{}",
            t.id, t.from, t.kind, format!("{}{}", handoff, thread), t.body, forwarded_ctx, lead_directives, cfg.reply_to, workspace, pulse
        );
    }
    let tools = if cfg.tools_hint.trim().is_empty() {
        String::new()
    } else {
        format!("\nHarness tools for your role (prefer these over hand-rolled commands): {}.", cfg.tools_hint.trim())
    };
    let orchestrate = if cfg.allow_dispatch && !role_cannot_dispatch(cfg) && (t.depth as u32) < cfg.max_dispatch_depth && cfg.max_dispatch_per_turn > 0 {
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
    let capacity_board = if cfg.allow_dispatch && !role_cannot_dispatch(cfg) {
        scheduler::format_capacity_board(&fetch_squad_snapshot(cfg), &cfg.name)
    } else {
        String::new()
    };
    let code_notes_hint = if t.kind == "review" {
        "\nCode review mode: the prompt carries the review packet (changed files, diff patch, deterministic applet receipts, report narrative). Judge it directly in ONE round; never dispatch another agent or ask for another review round (a FAIL bounces straight back to the requesting executor). Use the deterministic applets instead of hand-rolled checks: `code-lint check --file <f>`, `md-lint check <files>`, `mr-lint check --file <mr-body.md> --branch <branch>`, `nmem-lint check --input <draft.md> --unit-type <t> --profile <p>`; for MR delivery use `mr-deliver`. If the receipts are green and the diff has no correctness, ownership/lifecycle, edge-case, or regression defect, return `VERDICT: PASS`; otherwise return `VERDICT: FAIL` with concrete `path:line` findings and the exact minimal fix (no redesign, no new scope). Keep notes in a ```relay-notes block. End your reply with an explicit line `VERDICT: PASS` or `VERDICT: FAIL` (or a ```relay-verdict JSON block `{\"verdict\":\"pass\"|\"fail\",\"findings\":[...]}`); a missing verdict is escalated to the human."
    } else {
        "\nWhen you edit code, briefly annotate each changed file in a fenced ```relay-notes block (`path: why changed + risk/verification`). For benchmarks/comparisons, emit a fenced ```relay-chart JSON block (`{\"type\":\"bar\"|\"line\"|\"stat\",\"title\":\"...\",\"unit\":\"ms\",\"labels\":[...],\"series\":[{\"name\":\"...\",\"values\":[...]}]}`) for interactive visualization."
    };
    let role_hint = if cfg.role.trim() == "reviewer" {
        "\nReviewer role: you are the dedicated reviewer. Read-only verdict only: do not edit code, do not dispatch other agents (no buck-passing) and do not ask the requester to re-review an unchanged diff; report findings with concrete `path:line` evidence and state PASS or FAIL in your final summary."
    } else if role_cannot_dispatch(cfg) {
        "\nSelf-iteration role: propose changes, run the repository gates, self-repair bounded failures, then report concrete evidence. Do not dispatch other agents; review of your diff goes through the dedicated reviewer."
    } else {
        ""
    };
    let nmem_ctx = preflight_nmem(&t.body);
    format!(
        "[relay mailbox message #{} from {} · kind {}{}]\n{}{}{}\n\n---\nReply with your concrete result/status; your reply is posted to {}. {}. Agent '{}' (harness '{}'), group '{}'.{}{}{}{}{}{}{}{}",
        t.id, t.from, t.kind, format!("{}{}", handoff, thread), t.body, forwarded_ctx, lead_directives, cfg.reply_to, workspace, cfg.name, cfg.harness_name, cfg.groups, tools, roster, capacity_board, orchestrate, role_hint, code_notes_hint, nmem_ctx, pulse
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
    let is_resume = supports_resume(f) && read_session_id(&task_cfg, &session_key).is_some();
    let prompt = prompt_for_mode(&task_cfg, t, task_wt.as_ref(), is_resume);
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
                    log.log(&format!(
                        "task #{} failed execution gate (retry {}/{}): {}",
                        t.id, gate_retries, task_cfg.max_gate_retries, verdict.failures.join("; ")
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
    if cfg.allow_dispatch && output_side_effects_allowed(&result) {
        let parsed_dispatches = parse_dispatches(&result.output);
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
            match check_dispatch(&d, &cfg.name, t.depth, &next_chain, i, cfg) {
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
    let has_async_wait = if billing_detail.is_some() {
        false
    } else {
        schedule_relay_wait(
            &result.output,
            result.cancelled,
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
        // SOTA Action-Closure Gate: when SOTA itself (@gpt) exits with an unfinished
        // `successor_id` or open `relay-contract` and no dispatch / `relay-wait`,
        // run a 1-shot fast continuation on the same session to emit concrete dispatches
        // instead of silently dropping the baton. A partial dispatch that left an
        // unowned item also triggers this gate for the remaining unowned work.
        if sota_closure_gate_enabled(
            &gate,
            retain_escalation,
            defer_review_for_lookup_unavailable,
            task_cfg.agent_tier.as_str(),
            &result,
        ) {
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
                if check_dispatch(&d, &cfg.name, t.depth, &next_chain, i, &task_cfg).is_ok() {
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
            todo_gate_items = gate_items;
            let summary = todo_gate_items
                .iter()
                .map(|i| format!("{}:{} ({})", i.category, i.id, i.lifecycle))
                .collect::<Vec<_>>()
                .join(", ");
            if let Some(reviewer) = todo_review_agent(&task_cfg, &cfg.name) {
                notes.push(format!(
                    "todo_gate: unconfirmed candidates {} — routed for review confirmation (@{})",
                    summary, reviewer
                ));
                todo_review_target = Some(reviewer);
            } else {
                notes.push(format!(
                    "todo_gate: unconfirmed candidates {} — no reviewer configured; left unconfirmed",
                    summary
                ));
            }
            log.log(&format!(
                "task #{}: heuristic todo candidates ({}) — review confirmation required",
                t.id, one_line(&summary, 160)
            ));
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
                            let findings = truncate_reply(result.output.trim(), 4000);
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
        let ok = process_task(&cfg, client.0, &task, slot, &join_barrier, &active_watchers, &cancels, &active_server_idx, &mut log);
        // process_task finishes the task itself (done/failed/released); this is
        // only the slot accounting.
        if ok { turns.fetch_add(1, Ordering::SeqCst); }
        *last_activity.lock().unwrap() = Instant::now();
        in_flight.lock().unwrap().remove(&task.id);
        threads.lock().unwrap().remove(&task.id);
        cancels.lock().unwrap().remove(&task.id);
        active.fetch_sub(1, Ordering::SeqCst);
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
mod tests {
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
        assert!(check_dispatch(&d, "opencode", 0, &chain, 0, &cfg).unwrap_err().contains("cannot dispatch"));
        cfg.role = "self_iterator".into();
        assert!(check_dispatch(&d, "opendesign", 0, &chain, 0, &cfg).unwrap_err().contains("cannot dispatch"));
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
        assert!(!sota_closure_gate_enabled(&gate_partial, true, false, "standard", &ok_res));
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
}
