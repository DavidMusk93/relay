// relay-loop: business-side agent loop (mTLS mailbox client -> agent harness).
// Registers with a per-agent client certificate (CN = agent name), long-polls
// the mailbox, invokes the bound agent harness CLI (agy / pi), posts the reply
// back to the team group, acks. Stops on shutdown message or closed (410).
use std::env;
use std::ffi::{CStr, CString};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::raw::{c_char, c_int};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
}

extern "C" {
    fn mbp_new(base_url: *const c_char, ca: *const c_char, cert: *const c_char, key: *const c_char, server_cn: *const c_char) -> *mut MbpClient;
    fn mbp_free(c: *mut MbpClient);
    fn mbp_register(c: *mut MbpClient, name: *const c_char, harness: *const c_char, caps: *const c_char, groups: *const c_char, topics: *const c_char) -> c_int;
    fn mbp_send(c: *mut MbpClient, from: *const c_char, to: *const c_char, body: *const c_char, kind: *const c_char, reply_to: i64) -> i64;
    fn mbp_poll(c: *mut MbpClient, agent: *const c_char, wait_ms: c_int, max: c_int, out_msgs: *mut *mut MbpMsg, out_n: *mut c_int) -> c_int;
    fn mbp_ack(c: *mut MbpClient, agent: *const c_char, ids: *const i64, n: c_int) -> c_int;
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
    model: String,
    caps: String,
    groups: String,
    topics: String,
    reply_to: String,
    workdir: String,
    session_dir: String,
    preamble: String,
    nmem_hint: String,
    trigger_kinds: String,
    max_turns: i64,
    idle_exit_secs: u64,
    wait_kickoff_secs: u64,
    wait_ms: i64,
    turn_timeout_secs: u64,
    turn_cap_secs: u64,
    progress_secs: u64,
    log_file: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: String::new(), harness_name: String::new(), harness_file: String::new(),
            server: String::new(), ca: String::new(), cert: String::new(), key: String::new(),
            server_cn: "mailbox".into(), runner: "pi".into(), model: String::new(),
            caps: String::new(), groups: String::new(), topics: String::new(), reply_to: String::new(),
            workdir: String::new(), session_dir: String::new(), preamble: String::new(),
            nmem_hint: String::from("Shared team knowledge lives in nmem: consult it for prior design/decisions and record durable findings with your harness tools."),
            trigger_kinds: "task,msg,review".into(),
            max_turns: 6, idle_exit_secs: 180, wait_kickoff_secs: 240, wait_ms: 15000,
            turn_timeout_secs: 300, turn_cap_secs: 3600, progress_secs: 15, log_file: None,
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
         config keys (file or flags): name, harness, runner(agy|pi), model, caps, groups, topics,\n\
         reply_to, workdir, session_dir, preamble_file, nmem_hint, max_turns, idle_exit,\n\
         wait_kickoff, wait_ms, turn_timeout, turn_cap, progress_secs, log_file,\n\
         server, ca, cert, key, server_cn\n\
         turn_timeout is the *silence* limit (no stdout/tool event) that flags a stalled turn;\n\
         turn_cap is the hard wall-clock cap that kills the runner.\n\
         flags use dashes: --reply-to --workdir --session-dir --system-file --log-file\n\
         --turn-timeout --turn-cap --progress-secs"
    );
    std::process::exit(2);
}

fn apply_kv(cfg: &mut Config, key: &str, val: &str) {
    let v = val.trim().trim_matches('"').to_string();
    match key.trim() {
        "name" => cfg.name = v,
        "harness" => cfg.harness_name = v,
        "runner" => cfg.runner = v,
        "model" => cfg.model = v,
        "caps" => cfg.caps = v,
        "groups" => cfg.groups = v,
        "topics" => cfg.topics = v,
        "reply_to" | "reply-to" => cfg.reply_to = v,
        "workdir" => cfg.workdir = v,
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
        "max_turns" | "max-turns" => cfg.max_turns = v.parse().unwrap_or(cfg.max_turns),
        "idle_exit" | "idle-exit" => cfg.idle_exit_secs = v.parse().unwrap_or(cfg.idle_exit_secs),
        "wait_kickoff" | "wait-kickoff" => cfg.wait_kickoff_secs = v.parse().unwrap_or(cfg.wait_kickoff_secs),
        "wait_ms" | "wait-ms" => cfg.wait_ms = v.parse().unwrap_or(cfg.wait_ms),
        "turn_timeout" | "turn-timeout" => cfg.turn_timeout_secs = v.parse().unwrap_or(cfg.turn_timeout_secs),
        "turn_cap" | "turn-cap" => cfg.turn_cap_secs = v.parse().unwrap_or(cfg.turn_cap_secs),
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
            "--name" => "name", "--runner" => "runner", "--model" => "model", "--caps" => "caps",
            "--groups" => "groups", "--topics" => "topics", "--reply-to" => "reply-to",
            "--workdir" => "workdir", "--session-dir" => "session-dir",
            "--system-file" | "--preamble-file" => "system-file", "--preamble" => "preamble",
            "--nmem-hint" => "nmem-hint", "--trigger-kinds" => "trigger-kinds", "--server" => "server", "--ca" => "ca", "--cert" => "cert",
            "--key" => "key", "--server-cn" => "server-cn", "--max-turns" => "max-turns",
            "--idle-exit" => "idle-exit", "--wait-kickoff" => "wait-kickoff", "--wait-ms" => "wait-ms",
            "--turn-timeout" => "turn-timeout", "--turn-cap" => "turn-cap",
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
    if cfg.session_dir.is_empty() { cfg.session_dir = format!(".tmp/sessions/{}", cfg.name); }
    cfg
}

fn cstr(s: &str) -> CString { CString::new(s.replace('\0', " ")).unwrap() }
fn last_err(c: *mut MbpClient) -> String {
    unsafe { let p = mbp_last_error(c); if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().to_string() } }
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
fn retry_ack(c: *mut MbpClient, name: &str, id: i64, log: &mut Logger) -> bool {
    let cname = cstr(name);
    for attempt in 1..=10 {
        let rc = unsafe { mbp_ack(c, cname.as_ptr(), &id as *const i64, 1) };
        if rc == 0 { return true; }
        log.log(&format!("ack {} failed (attempt {}): {}", id, attempt, last_err(c)));
        thread::sleep(Duration::from_millis(400));
    }
    false
}

/// Whether the supervisor loop should stop on its own. A zero budget means
/// "no limit": a long-lived agent must only exit on shutdown/410, not because
/// it sat idle for a while.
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
enum TurnState { Running, Stalled, CapExceeded }

/// A turn is bounded by *silence*, not by wall-clock time: a long run that keeps
/// emitting tool events or text stays alive. Only a genuinely silent runner is
/// reported as stalled, and only the hard cap stops it.
fn turn_state(start: Instant, last_event: Instant, idle: Duration, cap: Duration) -> TurnState {
    let now = Instant::now();
    if now.saturating_duration_since(start) >= cap { return TurnState::CapExceeded; }
    if now.saturating_duration_since(last_event) >= idle { return TurnState::Stalled; }
    TurnState::Running
}

struct RunResult {
    output: String,
    succeeded: bool,
    timed_out: bool,
    spawn_error: Option<String>,
    stderr_tail: String,
    trace_tail: String,
}

fn runner_binary(cfg: &Config) -> &str {
    if cfg.runner == "agy" { "agy" } else { "pi" }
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

fn format_turn_reply(name: &str, result: &RunResult) -> String {
    let trace = result.trace_tail.trim();
    let with_trace = |head: String| -> String {
        if trace.is_empty() { head }
        else { format!("{}\n\n--- execution trace (last lines) ---\n{}", head, trace) }
    };
    if !result.output.trim().is_empty() {
        let body = truncate_reply(result.output.trim(), 12000);
        if result.timed_out {
            return truncate_reply(&with_trace(format!("[timed out — partial output]\n{}", body)), 16000);
        }
        return body;
    }
    if result.timed_out {
        if !result.stderr_tail.trim().is_empty() {
            return truncate_reply(&with_trace(format!("(agent {} timed out; last log: {})", name, result.stderr_tail.trim())), 6000);
        }
        return truncate_reply(&with_trace(format!("(agent {} timed out before producing output)", name)), 6000);
    }
    if !result.stderr_tail.trim().is_empty() {
        return truncate_reply(&with_trace(format!("(agent {} failed: {})", name, result.stderr_tail.trim())), 6000);
    }
    truncate_reply(&with_trace(format!("(agent {} produced no output; succeeded={})", name, result.succeeded)), 6000)
}

fn skip_ws(s: &[u8], i: &mut usize) {
    while *i < s.len() && matches!(s[*i], b' ' | b'\t' | b'\n' | b'\r') { *i += 1; }
}

fn read_hex4(s: &[u8], i: usize) -> Option<u32> {
    if i + 4 > s.len() { return None; }
    let mut v = 0u32;
    for k in 0..4 {
        let d = match s[i + k] {
            b'0'..=b'9' => s[i + k] - b'0',
            b'a'..=b'f' => s[i + k] - b'a' + 10,
            b'A'..=b'F' => s[i + k] - b'A' + 10,
            _ => return None,
        };
        v = v * 16 + d as u32;
    }
    Some(v)
}

/// Read one JSON string at `*i` (which must point at the opening quote).
fn read_json_string(s: &[u8], i: &mut usize) -> Option<String> {
    if s.get(*i) != Some(&b'"') { return None; }
    *i += 1;
    let mut out = String::new();
    while *i < s.len() {
        match s[*i] {
            b'"' => { *i += 1; return Some(out); }
            b'\\' => {
                *i += 1;
                match *s.get(*i)? {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' => out.push('\u{8}'),
                    b'f' => out.push('\u{c}'),
                    b'u' => {
                        let cp = read_hex4(s, *i + 1)?;
                        *i += 4;
                        out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                    }
                    _ => {}
                }
                *i += 1;
            }
            _ => {
                let rest = &s[*i..];
                let ch = std::str::from_utf8(rest).ok()
                    .and_then(|t| t.chars().next())
                    .unwrap_or('\u{fffd}');
                out.push(ch);
                *i += ch.len_utf8();
            }
        }
    }
    None
}

/// Skip one JSON value (string, literal, array or object) at `*i`.
fn skip_json_value(s: &[u8], i: &mut usize) -> Option<()> {
    skip_ws(s, i);
    match *s.get(*i)? {
        b'"' => { read_json_string(s, i)?; Some(()) }
        b'{' | b'[' => {
            let mut depth = 0i32;
            while *i < s.len() {
                match s[*i] {
                    b'"' => { read_json_string(s, i)?; continue; }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => { depth -= 1; if depth == 0 { *i += 1; return Some(()); } }
                    _ => {}
                }
                *i += 1;
            }
            None
        }
        _ => {
            while *i < s.len() && !matches!(s[*i], b',' | b'}' | b']') { *i += 1; }
            Some(())
        }
    }
}

/// Index of the `"key"` token that is followed by `:` (not a value that happens to contain the text).
fn find_key(s: &str, key: &str) -> Option<usize> {
    let pat = format!("\"{}\"", key);
    let mut from = 0;
    while let Some(p) = s[from..].find(&pat) {
        let at = from + p;
        let bytes = s.as_bytes();
        let mut i = at + pat.len();
        skip_ws(bytes, &mut i);
        if bytes.get(i) == Some(&b':') { return Some(at); }
        from = at + pat.len();
    }
    None
}

fn json_str_field(line: &str, key: &str) -> Option<String> {
    let at = find_key(line, key)?;
    let bytes = line.as_bytes();
    let mut i = at + key.len() + 2;
    skip_ws(bytes, &mut i);
    if bytes.get(i) == Some(&b':') { i += 1; }
    skip_ws(bytes, &mut i);
    read_json_string(bytes, &mut i)
}

fn json_number_field(line: &str, key: &str) -> Option<i64> {
    let at = find_key(line, key)?;
    let bytes = line.as_bytes();
    let mut i = at + key.len() + 2;
    skip_ws(bytes, &mut i);
    if bytes.get(i) == Some(&b':') { i += 1; }
    skip_ws(bytes, &mut i);
    let start = i;
    while i < bytes.len() && (bytes[i] == b'-' || bytes[i].is_ascii_digit()) { i += 1; }
    line.get(start..i)?.parse().ok()
}

/// String-valued keys of a nested object, e.g. the `args` object of a tool call.
fn json_object_strings(line: &str, obj: &str) -> Vec<(String, String)> {
    let Some(at) = find_key(line, obj) else { return Vec::new() };
    let bytes = line.as_bytes();
    let mut i = at + obj.len() + 2;
    skip_ws(bytes, &mut i);
    if bytes.get(i) != Some(&b':') { return Vec::new(); }
    i += 1;
    skip_ws(bytes, &mut i);
    if bytes.get(i) != Some(&b'{') { return Vec::new(); }
    i += 1;
    let mut out = Vec::new();
    loop {
        skip_ws(bytes, &mut i);
        match bytes.get(i) {
            Some(b'}') | None => break,
            Some(b',') => { i += 1; continue; }
            Some(b'"') => {}
            _ => break,
        }
        let Some(k) = read_json_string(bytes, &mut i) else { break };
        skip_ws(bytes, &mut i);
        if bytes.get(i) != Some(&b':') { break; }
        i += 1;
        skip_ws(bytes, &mut i);
        if bytes.get(i) == Some(&b'"') {
            match read_json_string(bytes, &mut i) {
                Some(v) => out.push((k, v)),
                None => break,
            }
        } else if skip_json_value(bytes, &mut i).is_none() {
            break;
        }
    }
    out
}

/// First `"text"` value inside the object stored under `key` (tool results / partial results).
fn json_text_after(line: &str, key: &str) -> Option<String> {
    let at = find_key(line, key)?;
    let sub = line.get(at..)?;
    let t = find_key(sub, "text")?;
    let bytes = sub.as_bytes();
    let mut i = t + 6;
    skip_ws(bytes, &mut i);
    if bytes.get(i) != Some(&b':') { return None; }
    i += 1;
    skip_ws(bytes, &mut i);
    read_json_string(bytes, &mut i)
}

fn is_noise_stderr(line: &str) -> bool {
    let l = line.trim();
    l.is_empty()
        || l.starts_with("[tok-speed]")
        || l.starts_with("[nmem-memory]")
        || l.starts_with("[clipvault-session]")
        || l.starts_with("Warning: No project session found")
}

/// Collapse a value into one short trace line (no control characters, bounded length).
fn one_line(s: &str, max: usize) -> String {
    let flat: String = s.chars()
        .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
        .collect();
    let mut squeezed = String::with_capacity(flat.len());
    let mut prev_space = false;
    for c in flat.chars() {
        let is_space = c == ' ';
        if is_space && prev_space { continue; }
        prev_space = is_space;
        squeezed.push(c);
    }
    let trimmed = squeezed.trim();
    if trimmed.chars().count() <= max { return trimmed.to_string(); }
    trimmed.chars().take(max).collect::<String>() + "…"
}

fn tool_detail(args: &[(String, String)]) -> String {
    for key in ["command", "path", "pattern", "query", "url", "file_path", "description"] {
        if let Some((_, v)) = args.iter().find(|(k, _)| k == key) {
            if !v.trim().is_empty() { return one_line(v, 200); }
        }
    }
    args.iter()
        .find(|(_, v)| !v.trim().is_empty())
        .map(|(_, v)| one_line(v, 120))
        .unwrap_or_default()
}

fn push_trace(st: &mut PiStreamState, text: &str) {
    let line = format!("+{}s {}", st.started.elapsed().as_secs(), text);
    st.trace.push(one_line(&line, 220));
    if st.trace.len() > 160 { st.trace.drain(..st.trace.len() - 160); }
}

struct PiStreamState {
    turns: u32,
    text: String,
    status: String,
    trace: Vec<String>,
    started: Instant,
    silence: Instant,
    tool_started: Option<Instant>,
    last_tool: String,
    tool_calls: u32,
    text_started: bool,
}

impl PiStreamState {
    fn new() -> Self {
        let now = Instant::now();
        PiStreamState {
            turns: 0, text: String::new(), status: String::new(), trace: Vec::new(),
            started: now, silence: now, tool_started: None, last_tool: String::new(),
            tool_calls: 0, text_started: false,
        }
    }
    fn touch(&mut self) { self.silence = Instant::now(); }
    fn turn_label(&self) -> String { format!("turn {}", self.turns.max(1)) }
}

fn handle_pi_json_line(line: &str, st: &mut PiStreamState) {
    let Some(t) = json_str_field(line, "type") else { return };
    st.touch();
    match t.as_str() {
        "turn_start" => {
            st.turns += 1;
            st.text_started = false;
            st.status = format!("{} · thinking", st.turn_label());
            push_trace(st, &format!("turn {} started", st.turns));
        }
        "tool_execution_start" => {
            let tool = json_str_field(line, "toolName")
                .or_else(|| json_str_field(line, "name"))
                .unwrap_or_else(|| "tool".into());
            let args = json_object_strings(line, "args");
            let detail = tool_detail(&args);
            st.tool_calls += 1;
            st.last_tool = tool.clone();
            st.tool_started = Some(Instant::now());
            st.status = if detail.is_empty() {
                format!("{} · running {}", st.turn_label(), tool)
            } else {
                format!("{} · {} {}", st.turn_label(), tool, one_line(&detail, 90))
            };
            if detail.is_empty() {
                push_trace(st, &format!("-> {}", tool));
            } else {
                push_trace(st, &format!("-> {}: {}", tool, detail));
            }
        }
        "tool_execution_update" => {
            if let Some(txt) = json_text_after(line, "partialResult") {
                if let Some(last) = txt.lines().rev().find(|l| !l.trim().is_empty()) {
                    st.status = format!("{} · {} {}", st.turn_label(), st.last_tool, one_line(last, 90));
                }
            }
        }
        "tool_execution_end" => {
            let tool = json_str_field(line, "toolName").unwrap_or_else(|| st.last_tool.clone());
            let failed = line.contains("\"isError\":true");
            let dur_ms = json_number_field(line, "durationMs").or_else(|| {
                st.tool_started.map(|t| t.elapsed().as_millis() as i64)
            });
            let preview = json_text_after(line, "result")
                .and_then(|t| t.lines().find(|l| !l.trim().is_empty()).map(|l| one_line(l, 120)))
                .unwrap_or_default();
            let mut line_out = format!("<- {} {} ", tool, if failed { "failed" } else { "ok" });
            if let Some(ms) = dur_ms {
                if ms >= 1000 { line_out.push_str(&format!("{:.1}s", ms as f64 / 1000.0)); }
                else { line_out.push_str(&format!("{}ms", ms)); }
            }
            if !preview.is_empty() { line_out.push_str(&format!(" · {}", preview)); }
            push_trace(st, line_out.trim_end());
            st.status = format!("{} · finished {}", st.turn_label(), tool);
            st.tool_started = None;
        }
        "message_update" => {
            if line.contains("\"text_start\"") {
                st.text_started = true;
                push_trace(st, "writing response");
            }
            if line.contains("\"text_delta\"") {
                if let Some(delta) = json_str_field(line, "delta") {
                    st.text.push_str(&delta);
                    st.text_started = true;
                    st.status = format!("{} · writing ({} chars)", st.turn_label(), st.text.chars().count());
                }
            } else if line.contains("\"thinking_delta\"") {
                st.status = format!("{} · reasoning…", st.turn_label());
            }
        }
        _ => {}
    }
}

const PROGRESS_BUDGET: usize = 2400;

/// Multi-line progress body: one header line plus the newest trace lines and the
/// assistant text tail, so the web UI can render what the agent is actually doing.
fn format_progress(msg_id: i64, st: &PiStreamState) -> String {
    let elapsed = st.started.elapsed().as_secs();
    let status = st.status.trim();
    let mut head = format!("#{} · {}s", msg_id, elapsed);
    if !status.is_empty() { head.push_str(" · "); head.push_str(status); }
    let head = one_line(&head, 300);

    let mut newest: Vec<String> = Vec::new();
    for l in st.text.lines().rev().take(4) { newest.push(format!("» {}", one_line(l, 190))); }
    for l in st.trace.iter().rev() { newest.push(l.clone()); }

    let mut kept: Vec<String> = Vec::new();
    let mut total = head.len();
    for l in newest {
        if total + l.len() + 1 > PROGRESS_BUDGET { break; }
        total += l.len() + 1;
        kept.push(l);
    }
    kept.reverse();

    let mut out = head;
    for l in kept { out.push('\n'); out.push_str(&l); }
    out
}

fn post_progress(c: *mut MbpClient, from: &str, to: &str, body: &str, reply_to: i64) {
    let cfrom = cstr(from); let cto = cstr(to); let cbody = cstr(body); let ckind = cstr("progress");
    unsafe { let _ = mbp_send(c, cfrom.as_ptr(), cto.as_ptr(), cbody.as_ptr(), ckind.as_ptr(), reply_to); }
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

fn should_trigger_for_mentions(self_name: &str, body: &str) -> bool {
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

fn run_cli(cfg: &Config, c: *mut MbpClient, msg_id: i64, prompt: &str, log: &mut Logger) -> RunResult {
    let is_pi = cfg.runner != "agy";
    let mut cmd = if !is_pi {
        let mut cmd = Command::new("agy");
        cmd.arg("--dangerously-skip-permissions");
        if !cfg.model.is_empty() { cmd.arg("--model").arg(&cfg.model); }
        let agy_prompt = build_agy_prompt(cfg, prompt);
        cmd.arg("-c").arg("-p").arg(agy_prompt);
        cmd
    } else {
        let mut cmd = Command::new("pi");
        cmd.arg("--mode").arg("json").arg("-p");
        if !cfg.model.is_empty() { cmd.arg("--model").arg(&cfg.model); }
        cmd.arg("--session-id").arg(format!("relay-{}", cfg.name));
        cmd.arg("--session-dir").arg(&cfg.session_dir);
        cmd.arg("--approve");
        let pre = full_preamble(cfg);
        if !pre.is_empty() { cmd.arg("--append-system-prompt").arg(&pre); }
        cmd.arg("--").arg(prompt);
        cmd
    };
    cmd.current_dir(&cfg.workdir)
        .env("RELAY_NAME", &cfg.name)
        .env("RELAY_SERVER", &cfg.server)
        .env("RELAY_CA", &cfg.ca)
        .env("RELAY_CERT", &cfg.cert)
        .env("RELAY_KEY", &cfg.key)
        .env("RELAY_GROUP", &cfg.groups)
        .env("RELAY_WORKDIR", &cfg.workdir)
        .env("RELAY_HARNESS", &cfg.harness_name)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            log.log(&format!("cli spawn failed ({}): {}", cfg.runner, e));
            return RunResult {
                output: String::new(),
                succeeded: false,
                timed_out: false,
                spawn_error: Some(e.to_string()),
                stderr_tail: String::new(),
                trace_tail: String::new(),
            };
        }
    };
    let pi_state = Arc::new(Mutex::new(PiStreamState::new()));
    let pi_state_w = Arc::clone(&pi_state);
    let live_err = Arc::new(Mutex::new(String::new()));
    let live_err_w = Arc::clone(&live_err);

    let out_pipe = child.stdout.take().unwrap();
    let err_pipe = child.stderr.take().unwrap();
    let out_thread = thread::spawn(move || {
        let mut b = Vec::new();
        const MAX_OUT: usize = 256 * 1024;
        if is_pi {
            let mut r = BufReader::new(out_pipe);
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                if let Ok(mut st) = pi_state_w.lock() {
                    handle_pi_json_line(&line, &mut st);
                }
                line.clear();
            }
        } else {
            let mut pipe = out_pipe;
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if b.len() < MAX_OUT {
                            let take = n.min(MAX_OUT - b.len());
                            b.extend_from_slice(&chunk[..take]);
                        }
                        if let Ok(mut st) = pi_state_w.lock() {
                            st.touch();
                            let s = String::from_utf8_lossy(&chunk[..n]);
                            if let Some(l) = s.lines().rev().find(|l| !l.trim().is_empty()) {
                                let line = one_line(l, 120);
                                if line != st.last_tool || st.trace.is_empty() {
                                    push_trace(&mut st, &format!("| {}", line));
                                    st.last_tool = line.clone();
                                }
                                st.status = line;
                            }
                        }
                    }
                }
            }
        }
        b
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
    let hard_cap = Duration::from_secs(cfg.turn_cap_secs.max(cfg.turn_timeout_secs + 60));
    if let Ok(mut st) = pi_state.lock() {
        push_trace(&mut st, &format!("runner {} started (silence limit {}s, hard cap {}s)",
            cfg.runner, silence_limit.as_secs(), hard_cap.as_secs()));
    }
    let progress_iv = Duration::from_secs(cfg.progress_secs.max(5));
    let mut last_progress = Instant::now();
    let mut last_sent_body = String::new();
    let mut last_sent_at = Instant::now();
    let mut stall_noted: Option<Instant> = None;
    let mut first_posted = false;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                let last_event = pi_state.lock().map(|g| g.silence).unwrap_or(start);
                match turn_state(start, last_event, silence_limit, hard_cap) {
                    TurnState::CapExceeded => {
                        timed_out = true;
                        if let Ok(mut st) = pi_state.lock() {
                            push_trace(&mut st, &format!("hard cap {}s reached — stopping runner", hard_cap.as_secs()));
                        }
                        let _ = child.kill(); let _ = child.wait(); break None;
                    }
                    TurnState::Stalled => {
                        let due = stall_noted.map(|t| t.elapsed() > Duration::from_secs(60)).unwrap_or(true);
                        if due {
                            stall_noted = Some(Instant::now());
                            let silent_for = last_event.elapsed();
                            if let Ok(mut st) = pi_state.lock() {
                                push_trace(&mut st, &format!("no output for {}s — still running (cap {}s)", silent_for.as_secs(), hard_cap.as_secs()));
                                st.status = format!("{} · waiting on runner", st.turn_label());
                            }
                        }
                    }
                    TurnState::Running => { stall_noted = None; }
                }
                let first_activity = !first_posted
                    && pi_state.lock().map(|g| g.trace.len() >= 2).unwrap_or(false);
                if first_activity || (cfg.progress_secs > 0 && last_progress.elapsed() >= progress_iv) {
                    last_progress = Instant::now();
                    let body = pi_state.lock().map(|st| format_progress(msg_id, &st)).unwrap_or_default();
                    let err_line = live_err.lock().map(|g| g.clone()).unwrap_or_default();
                    let body = if body.lines().count() <= 1 && !err_line.is_empty() {
                        format!("{}\n! {}", body, one_line(&err_line, 200))
                    } else { body };
                    // Keep the heartbeat well inside the mailbox ONLINE_WINDOW_MS (45s)
                    // so an agent does not flicker offline during a long silent turn.
                    if first_activity || body != last_sent_body || last_sent_at.elapsed() > Duration::from_secs(25) {
                        first_posted = true;
                        last_sent_body = body.clone();
                        last_sent_at = Instant::now();
                        post_progress(c, &cfg.name, &cfg.reply_to, &body, msg_id);
                    }
                }
                thread::sleep(Duration::from_millis(250));
            }
            Err(_) => { let _ = child.kill(); break None; }
        }
    };
    let out = out_thread.join().unwrap_or_default();
    let err = err_thread.join().unwrap_or_default();
    let output = if is_pi {
        pi_state.lock().map(|g| g.text.trim().to_string()).unwrap_or_default()
    } else {
        String::from_utf8_lossy(&out).trim().to_string()
    };
    let succeeded = !timed_out && status.map(|s| s.success()).unwrap_or(false);
    let stderr_tail: String = String::from_utf8_lossy(&err)
        .lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    if let Ok(st) = pi_state.lock() {
        let body = format_progress(msg_id, &st);
        if body.lines().count() > 1 { post_progress(c, &cfg.name, &cfg.reply_to, &body, msg_id); }
    }
    let trace_tail = pi_state.lock().map(|g| {
        let lines: Vec<String> = g.trace.iter().rev().take(14).cloned().collect();
        lines.into_iter().rev().collect::<Vec<_>>().join("\n")
    }).unwrap_or_default();
    if !succeeded {
        log.log(&format!("cli failed: timed_out={} stderr_tail={}", timed_out, stderr_tail));
    }
    RunResult { output, succeeded, timed_out, spawn_error: None, stderr_tail, trace_tail }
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
    log.log(&format!("start: name={} harness={} runner={} model={} server={} reply_to={}",
                     cfg.name, cfg.harness_name, cfg.runner, cfg.model, cfg.server, cfg.reply_to));
    let (cs, cca, ccert, ckey, ccn) = (cstr(&cfg.server), cstr(&cfg.ca), cstr(&cfg.cert), cstr(&cfg.key), cstr(&cfg.server_cn));
    let c = unsafe { mbp_new(cs.as_ptr(), cca.as_ptr(), ccert.as_ptr(), ckey.as_ptr(), ccn.as_ptr()) };
    if c.is_null() { eprintln!("mbp_new failed"); std::process::exit(1); }
    let (cname, charness, ccaps, cgroups, ctopics) = (cstr(&cfg.name), cstr(&cfg.harness_name), cstr(&cfg.caps), cstr(&cfg.groups), cstr(&cfg.topics));
    let mut registered = false;
    for attempt in 1..=30 {
        let rc = unsafe { mbp_register(c, cname.as_ptr(), charness.as_ptr(), ccaps.as_ptr(), cgroups.as_ptr(), ctopics.as_ptr()) };
        if rc == 0 { registered = true; break; }
        log.log(&format!("register attempt {} failed: {}", attempt, last_err(c)));
        thread::sleep(Duration::from_millis(1000));
    }
    if !registered { log.log("could not register; giving up"); unsafe { mbp_free(c) }; std::process::exit(1); }
    log.log("registered; waiting for tasks");

    let mut turns: i64 = 0;
    let mut last_activity = Instant::now();
    let mut first_started: Option<Instant> = None;
    loop {
        if self_exit_due(turns, cfg.max_turns, last_activity, first_started, cfg.idle_exit_secs, cfg.wait_kickoff_secs) {
            if cfg.max_turns > 0 && turns >= cfg.max_turns {
                log.log(&format!("reached max turns ({})", cfg.max_turns));
            } else if turns > 0 {
                log.log("idle; exiting");
            } else {
                log.log("no kickoff; exiting");
            }
            break;
        }
        if first_started.is_none() { first_started = Some(Instant::now()); }
        let mut msgs: *mut MbpMsg = std::ptr::null_mut();
        let mut n: c_int = 0;
        let rc = unsafe { mbp_poll(c, cname.as_ptr(), cfg.wait_ms as c_int, 1, &mut msgs, &mut n) };
        if rc == -2 { log.log("mailbox reports agent closed (410); exiting"); break; }
        if rc != 0 { log.log(&format!("poll failed: {}", last_err(c))); thread::sleep(Duration::from_secs(1)); continue; }
        if n <= 0 || msgs.is_null() { continue; }
        let (id, from, kind, body, reply_to) = unsafe {
            let m = &*msgs;
            let r = (m.id, CStr::from_ptr(m.from).to_string_lossy().to_string(), CStr::from_ptr(m.kind).to_string_lossy().to_string(),
                     CStr::from_ptr(m.body).to_string_lossy().to_string(), m.reply_to);
            mbp_msgs_free(msgs, n);
            r
        };
        log.log(&format!("message #{} from={} kind={} reply_to={} bytes={}", id, from, kind, reply_to, body.len()));
        if kind == "shutdown" {
            log.log(&format!("shutdown message #{} received; exiting", id));
            retry_ack(c, &cfg.name, id, &mut log);
            break;
        }
        if !cfg.trigger_kinds_vec().iter().any(|k| k == &kind) {
            log.log(&format!("skip message #{} (kind {})", id, kind));
            if !retry_ack(c, &cfg.name, id, &mut log) { thread::sleep(Duration::from_secs(1)); }
            continue;
        }
        if !should_trigger_for_mentions(&cfg.name, &body) {
            log.log(&format!("skip message #{} (addressed to other @mentions)", id));
            if !retry_ack(c, &cfg.name, id, &mut log) { thread::sleep(Duration::from_secs(1)); }
            continue;
        }
        let prompt = format!(
            "[relay mailbox message #{} from {} · kind {}]\n{}\n\n---\nReply with your concrete result/status; your reply is posted to {}. Shared workdir: {}. Agent '{}' (harness '{}'), group '{}'.",
            id, from, kind, body, cfg.reply_to, cfg.workdir, cfg.name, cfg.harness_name, cfg.groups
        );
        let t0 = Instant::now();
        if cfg.progress_secs > 0 {
            let start_note = format!("Started working on #{} ({})…", id, cfg.harness_name);
            post_progress(c, &cfg.name, &cfg.reply_to, &start_note, id);
        }
        let result = run_cli(&cfg, c, id, &prompt, &mut log);
        if let Some(err) = result.spawn_error.as_ref() {
            log.log(&format!("leaving message #{} unacked after runner spawn failure: {}", id, err));
            thread::sleep(Duration::from_secs(5));
            continue;
        }
        log.log(&format!("turn {} done in {}s succeeded={} out_bytes={}", turns + 1, t0.elapsed().as_secs(), result.succeeded, result.output.len()));
        let reply = format_turn_reply(&cfg.name, &result);
        match retry_send(c, &cfg.name, &cfg.reply_to, &reply, "report", id, &mut log) {
            Some(rid) => { log.log(&format!("posted report #{} replying to #{}", rid, id)); retry_ack(c, &cfg.name, id, &mut log); turns += 1; last_activity = Instant::now(); }
            None => { log.log("could not post report; leaving message unacked"); thread::sleep(Duration::from_secs(2)); }
        }
    }
    log.log(&format!("done: turns={}", turns));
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
        apply_kv(&mut cfg, "turn_cap", strip_value_comment("3600 # hard cap"));
        apply_kv(&mut cfg, "reply_to", strip_value_comment("#chatroom"));
        assert_eq!(cfg.turn_timeout_secs, 900);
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
    fn format_turn_reply_surfaces_timeout_and_stderr() {
        let base = |output: &str, timed_out: bool, err: &str, trace: &str| RunResult {
            output: output.into(), succeeded: false, timed_out, spawn_error: None,
            stderr_tail: err.into(), trace_tail: trace.into(),
        };
        let r_to = base("", true, "", "+1s turn 1 started\n+3s -> bash: ls");
        let body = format_turn_reply("pi-od", &r_to);
        assert!(body.contains("timed out"));
        assert!(body.contains("-> bash: ls"), "timeout reply keeps the execution trace: {}", body);
        let r_partial = base("half an answer", true, "", "+1s turn 1 started");
        let body = format_turn_reply("pi-od", &r_partial);
        assert!(body.contains("partial output") && body.contains("half an answer"));
        assert!(body.contains("execution trace"));
        let r_err = base("", false, "auth failed", "");
        assert!(format_turn_reply("pi-od", &r_err).contains("auth failed"));
        let r_ok = RunResult { output: "done".into(), succeeded: true, timed_out: false, spawn_error: None, stderr_tail: String::new(), trace_tail: String::new() };
        assert_eq!(format_turn_reply("pi-od", &r_ok), "done");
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
        let cap = Duration::from_secs(3600);
        // long but chatty: last event 5s ago, 20 minutes in -> still running
        assert_eq!(turn_state(now - Duration::from_secs(1200), now - Duration::from_secs(5), idle, cap), TurnState::Running);
        // silent past the idle budget -> stalled, not killed
        assert_eq!(turn_state(now - Duration::from_secs(600), now - Duration::from_secs(301), idle, cap), TurnState::Stalled);
        // past the hard cap -> stop even if it just emitted
        assert_eq!(turn_state(now - Duration::from_secs(3601), now - Duration::from_secs(1), idle, cap), TurnState::CapExceeded);
    }

    #[test]
    fn json_scanner_reads_nested_args_and_escaped_text() {
        let line = r#"{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"cd /tmp && echo \"hi\"\nls","timeout":10}}"#;
        assert_eq!(json_str_field(line, "type").as_deref(), Some("tool_execution_start"));
        assert_eq!(json_str_field(line, "toolName").as_deref(), Some("bash"));
        let args = json_object_strings(line, "args");
        assert_eq!(args.len(), 1);
        assert_eq!(args[0].0, "command");
        assert_eq!(args[0].1, "cd /tmp && echo \"hi\"\nls");
        assert_eq!(tool_detail(&args), "cd /tmp && echo \"hi\" ls");
        let end = r#"{"type":"tool_execution_end","toolName":"bash","result":{"content":[{"type":"text","text":"total 4\nfile.txt"}],"details":{}},"isError":false,"durationMs":1234}"#;
        assert_eq!(json_text_after(end, "result").as_deref(), Some("total 4\nfile.txt"));
        assert_eq!(json_number_field(end, "durationMs"), Some(1234));
    }

    #[test]
    fn trace_tracks_tools_text_and_progress_body() {
        let mut st = PiStreamState::new();
        handle_pi_json_line(r#"{"type":"turn_start"}"#, &mut st);
        handle_pi_json_line(r#"{"type":"tool_execution_start","toolName":"bash","args":{"command":"ls -la /tmp"}}"#, &mut st);
        assert!(st.status.contains("bash"));
        handle_pi_json_line(r#"{"type":"tool_execution_end","toolName":"bash","result":{"content":[{"type":"text","text":"drwxr-xr-x"}]},"isError":false,"durationMs":8}"#, &mut st);
        handle_pi_json_line(r#"{"type":"message_update","assistantMessageEvent":{"type":"text_start","contentIndex":0}}"#, &mut st);
        handle_pi_json_line(r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Hello\nworld"}}"#, &mut st);
        assert_eq!(st.text, "Hello\nworld");
        assert_eq!(st.tool_calls, 1);
        let body = format_progress(20, &st);
        let lines: Vec<&str> = body.lines().collect();
        assert!(lines[0].starts_with("#20 · "), "header: {}", lines[0]);
        assert!(lines[0].contains("turn 1"));
        assert!(body.contains("-> bash: ls -la /tmp"), "{}", body);
        assert!(body.contains("<- bash ok"), "{}", body);
        assert!(body.contains("» Hello"), "{}", body);
        assert!(body.len() <= PROGRESS_BUDGET + 300);
    }

    #[test]
    fn progress_body_stays_bounded_and_keeps_newest_lines() {
        let mut st = PiStreamState::new();
        for i in 0..400 {
            push_trace(&mut st, &format!("-> tool{}: {}", i, "x".repeat(180)));
        }
        let body = format_progress(1, &st);
        assert!(body.len() <= PROGRESS_BUDGET + 300, "len={}", body.len());
        assert!(body.contains("tool399"));
        assert!(!body.contains("tool0:"), "old trace lines are dropped");
    }
    #[test]
    fn mention_routing_triggers_only_mentioned_agents() {
        assert_eq!(extract_mentions("hey @pi-go and @pi-od!"), vec!["pi-go", "pi-od"]);
        assert!(should_trigger_for_mentions("pi-go", "@pi-go fix css"));
        assert!(!should_trigger_for_mentions("agy-dev", "@pi-go fix css"));
        assert!(should_trigger_for_mentions("agy-dev", "@all status check"));
        assert!(should_trigger_for_mentions("agy-dev", "no mentions means broadcast"));
    }

    #[test]
    fn runner_in_path_checks_existing_binary() {
        assert!(runner_in_path("sh"));
        assert!(!runner_in_path("definitely-nonexistent-runner-xyz"));
    }
}
