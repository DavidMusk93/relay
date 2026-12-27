//! Runner flavours: one normalized event stream for every agent CLI.
//!
//! relay-loop never assumes a specific CLI. A *flavour* knows how to read one
//! output format (`pi --mode json`, `claude -p --output-format stream-json`,
//! or plain line output from anything else) and turns it into the same typed
//! trace that the web UI renders and the mailbox stores as progress messages.
//!
//! Trace line grammar (one event per line, newest last):
//!
//! ```text
//! +3s   -> tool · detail            tool execution started
//! +9s   <- tool ok 1.2s · preview   tool execution finished
//! +9s   ±  - removed line           diff line for an edit
//! +9s   ±  + added line
//! +12s  >> assistant text           streamed response text
//! +14s  :: usage in 18.4k out 412 · $0.0031
//! +15s  !! warning / stall note
//! ```

use std::time::Instant;

/// How to read a runner's stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// `pi --mode json` (JSONL session events, see pi docs/json.md).
    PiJson,
    /// `claude -p --output-format stream-json --verbose --include-partial-messages`.
    ClaudeJson,
    /// `codex exec --json` (thread/turn/item JSONL, also emitted by its forks).
    CodexJson,
    /// `agy -p --output-format json` (Gemini desktop CLI / Antigravity CLI: one
    /// object per print-mode turn, carrying conversation_id, status and usage).
    AgyJson,
    /// Any process that prints plain lines; each line becomes output text.
    Lines,
}

impl Flavor {
    pub fn parse_name(s: &str) -> Option<Flavor> {
        match s.trim() {
            "pi" | "pi-json" | "pi_json" => Some(Flavor::PiJson),
            "claude" | "claude-json" | "claude_json" | "claude-code" => Some(Flavor::ClaudeJson),
            "codex" | "codex-json" | "codex_json" | "codex-cli" => Some(Flavor::CodexJson),
            "traex" | "traex-json" | "traecli" => Some(Flavor::CodexJson),
            "agy" | "agy-json" | "agy_json" | "gemini" | "gemini-cli" => Some(Flavor::AgyJson),
            "lines" | "text" | "plain" => Some(Flavor::Lines),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Flavor::PiJson => "pi-json",
            Flavor::ClaudeJson => "claude-json",
            Flavor::CodexJson => "codex-json",
            Flavor::AgyJson => "agy-json",
            Flavor::Lines => "lines",
        }
    }

    /// Feed one stdout line into the stream state.
    pub fn parse_line(self, line: &str, st: &mut StreamState) {
        match self {
            Flavor::PiJson => pi_line(line, st),
            Flavor::ClaudeJson => claude_line(line, st),
            Flavor::CodexJson => codex_line(line, st),
            Flavor::AgyJson => agy_line(line, st),
            Flavor::Lines => line_output(line, st),
        }
    }
}

/* ------------------------------------------------------------------ */
/* JSON scanning (std only, tolerant: unknown or missing keys = skip)  */
/* ------------------------------------------------------------------ */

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

/// Decode one UTF-8 scalar from the start of `bytes` without validating the
/// whole remaining suffix. Validating the suffix per character made long
/// message bodies O(n^2); only the next scalar's 1-4 bytes are examined.
fn next_utf8_char(bytes: &[u8]) -> Option<(char, usize)> {
    let first = *bytes.first()?;
    if first < 0x80 {
        return Some((first as char, 1));
    }
    let width = match first {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return None,
    };
    if bytes.len() < width {
        return None;
    }
    let text = std::str::from_utf8(&bytes[..width]).ok()?;
    Some((text.chars().next()?, width))
}

/// Read one JSON string at `*i` (must point at the opening quote).
pub(crate) fn read_json_string(s: &[u8], i: &mut usize) -> Option<String> {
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
                let (ch, width) = next_utf8_char(&s[*i..]).unwrap_or(('\u{fffd}', 1));
                out.push(ch);
                *i += width;
            }
        }
    }
    None
}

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

/// Index of the `"key"` token followed by `:` (skips string values that merely contain it).
pub(crate) fn find_key(s: &str, key: &str) -> Option<usize> { find_key_from(s, key, 0) }

pub(crate) fn find_key_from(s: &str, key: &str, from: usize) -> Option<usize> {
    let pat = format!("\"{}\"", key);
    let mut at = from;
    while let Some(p) = s[at..].find(&pat) {
        let idx = at + p;
        let bytes = s.as_bytes();
        let mut i = idx + pat.len();
        skip_ws(bytes, &mut i);
        if bytes.get(i) == Some(&b':') { return Some(idx); }
        at = idx + pat.len();
    }
    None
}

pub(crate) fn json_str_field(line: &str, key: &str) -> Option<String> {
    let at = find_key(line, key)?;
    let bytes = line.as_bytes();
    let mut i = at + key.len() + 2;
    skip_ws(bytes, &mut i);
    if bytes.get(i) == Some(&b':') { i += 1; }
    skip_ws(bytes, &mut i);
    read_json_string(bytes, &mut i)
}

/// Index of the key whose string value equals `want`, tolerating whitespace
/// around the colon (`"type": "tool_use"` and `"type":"tool_use"` both match).
fn find_string_value(s: &str, key: &str, want: &str, from: usize) -> Option<usize> {
    let mut at = from;
    while let Some(idx) = find_key_from(s, key, at) {
        let bytes = s.as_bytes();
        let mut i = idx + key.len() + 2;
        skip_ws(bytes, &mut i);
        if bytes.get(i) == Some(&b':') { i += 1; }
        skip_ws(bytes, &mut i);
        if let Some(v) = read_json_string(bytes, &mut i) {
            if v == want { return Some(idx); }
        }
        at = idx + key.len() + 2;
    }
    None
}

fn json_str_field_from(line: &str, key: &str, from: usize) -> Option<String> {
    let at = find_key_from(line, key, from)?;
    let bytes = line.as_bytes();
    let mut i = at + key.len() + 2;
    skip_ws(bytes, &mut i);
    if bytes.get(i) == Some(&b':') { i += 1; }
    skip_ws(bytes, &mut i);
    read_json_string(bytes, &mut i)
}

pub(crate) fn json_number_field(line: &str, key: &str) -> Option<i64> {
    let at = find_key(line, key)?;
    let bytes = line.as_bytes();
    let mut i = at + key.len() + 2;
    skip_ws(bytes, &mut i);
    if bytes.get(i) == Some(&b':') { i += 1; }
    skip_ws(bytes, &mut i);
    let start = i;
    while i < bytes.len() && (bytes[i] == b'-' || bytes[i] == b'.' || bytes[i].is_ascii_digit()) { i += 1; }
    line.get(start..i)?.parse().ok()
}

/// Boolean-valued JSON field, tolerating whitespace around the colon.
pub(crate) fn json_bool_field(line: &str, key: &str) -> Option<bool> {
    let at = find_key(line, key)?;
    let bytes = line.as_bytes();
    let mut i = at + key.len() + 2;
    skip_ws(bytes, &mut i);
    if bytes.get(i) == Some(&b':') { i += 1; }
    skip_ws(bytes, &mut i);
    let rest = line.get(i..)?;
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn json_float_field(line: &str, key: &str) -> Option<f64> {
    let at = find_key(line, key)?;
    let bytes = line.as_bytes();
    let mut i = at + key.len() + 2;
    skip_ws(bytes, &mut i);
    if bytes.get(i) == Some(&b':') { i += 1; }
    skip_ws(bytes, &mut i);
    let start = i;
    while i < bytes.len() && (bytes[i] == b'-' || bytes[i] == b'.' || bytes[i] == b'e' || bytes[i] == b'E' || bytes[i].is_ascii_digit()) { i += 1; }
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

/// First `"text"` value inside the object stored under `key` (tool results).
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

/* ------------------------------------------------------------------ */
/* Trace formatting                                                    */
/* ------------------------------------------------------------------ */

/// Collapse a value into one bounded, control-character free trace line.
pub fn one_line(s: &str, max: usize) -> String {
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

/// Short, human-meaningful argument for a tool call.
fn tool_detail(args: &[(String, String)]) -> String {
    for key in ["command", "path", "file_path", "pattern", "query", "url", "description"] {
        if let Some((_, v)) = args.iter().find(|(k, _)| k == key) {
            if !v.trim().is_empty() { return one_line(v, 200); }
        }
    }
    args.iter()
        .find(|(_, v)| !v.trim().is_empty())
        .map(|(_, v)| one_line(v, 120))
        .unwrap_or_default()
}

/// Up to `max` non-empty output lines of a tool result, each as `| …`.
fn push_output_block(st: &mut StreamState, text: &str, max: usize) {
    for l in text.lines().map(|l| l.trim_end()).filter(|l| !l.trim().is_empty()).take(max) {
        push_raw_trace(st, "|", &one_line(l, 180));
    }
}

pub fn human_tokens(n: u64) -> String {
    if n >= 1_000_000 { format!("{:.1}M", n as f64 / 1_000_000.0) }
    else if n >= 1000 { format!("{:.1}k", n as f64 / 1000.0) }
    else { n.to_string() }
}

/* ------------------------------------------------------------------ */
/* Stream state                                                        */
/* ------------------------------------------------------------------ */

#[derive(Debug)]
pub struct StreamState {
    pub started: Instant,
    pub silence: Instant,
    pub turns: u32,
    pub text: String,
    pending_text: String,
    pub status: String,
    pub trace: Vec<String>,
    pub tool_started: Option<Instant>,
    pub last_tool: String,
    pub tool_calls: u32,
    pub session_id: Option<String>,
    pub usage_in: u64,
    pub usage_cached_in: u64,
    pub usage_out: u64,
    pub cost_usd: f64,
    /// Real failure detail only (`turn.failed`, a self-fence, a non-zero exit).
    /// It becomes `RunResult.error_detail`, which disables the
    /// human-authorization and clean-incomplete escalation gates, so nothing
    /// non-fatal may land here.
    pub last_error: String,
    /// Most recent non-fatal warning (harness hooks notice, provider hiccup the
    /// CLI recovered from, `item type=error`). Displayed in the trace and kept
    /// for the operator log; never a failure signal (#46658).
    pub warning: String,
    usage_reported: bool,
}

impl Default for StreamState { fn default() -> Self { Self::new() } }

impl StreamState {
    pub fn new() -> Self {
        let now = Instant::now();
        StreamState {
            started: now, silence: now, turns: 0, text: String::new(), pending_text: String::new(), status: String::new(),
            trace: Vec::new(), tool_started: None, last_tool: String::new(), tool_calls: 0,
            session_id: None, usage_in: 0, usage_cached_in: 0, usage_out: 0, cost_usd: 0.0,
            last_error: String::new(), warning: String::new(), usage_reported: false,
        }
    }
    pub fn touch(&mut self) { self.silence = Instant::now(); }
    pub fn turn_label(&self) -> String { format!("turn {}", self.turns.max(1)) }
}

const TEXT_LINE_MAX: usize = 1200;
const TRACE_LINE_MAX: usize = 400;
const TRACE_BUF_MAX: usize = 1000;

/// Split a trace line in the producer format `"+<secs>s <tag> <body>"` into
/// its tag and body. This is the single owner of that grammar so trace
/// consumers never re-derive it.
pub fn trace_tag_and_body(line: &str) -> Option<(&str, &str)> {
    let (_, rest) = line.split_once(' ')?;
    let (tag, body) = rest.split_once(' ')?;
    Some((tag, body))
}

fn is_priority_trace_line(line: &str) -> bool {
    matches!(trace_tag_and_body(line), Some((">>" | "!!", _)))
}

/// Keep only assistant-authored trace bodies (`+<secs>s >> <text>`). Tool
/// stdout (`|`), tool-result (`<-`), tool-start (`->`), diff (`±`), usage
/// (`::`), warning (`!!`), and untagged lifecycle lines are excluded: they may
/// echo historical mailbox messages and must never declare the current turn's
/// successor (#23683 / #23679).
pub fn assistant_trace_text(trace_tail: &str) -> String {
    trace_tail
        .lines()
        .filter_map(|line| match trace_tag_and_body(line) {
            Some((">>", body)) => Some(body),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn trim_trace_buf(trace: &mut Vec<String>) {
    while trace.len() > TRACE_BUF_MAX {
        if let Some(idx) = trace.iter().position(|l| !is_priority_trace_line(l)) {
            trace.remove(idx);
        } else {
            trace.remove(0);
        }
    }
}

pub fn push_trace(st: &mut StreamState, text: &str) {
    let line = format!("+{}s {}", st.started.elapsed().as_secs(), text);
    st.trace.push(one_line(&line, TRACE_LINE_MAX));
    trim_trace_buf(&mut st.trace);
}

fn push_raw_trace(st: &mut StreamState, tag: &str, body: &str) {
    let line = if tag.is_empty() {
        format!("+{}s {}", st.started.elapsed().as_secs(), body)
    } else {
        format!("+{}s {} {}", st.started.elapsed().as_secs(), tag, body)
    };
    let cap = if tag == ">>" { TEXT_LINE_MAX + 24 } else { TRACE_LINE_MAX };
    st.trace.push(one_line(&line, cap));
    trim_trace_buf(&mut st.trace);
}

/// Detect a bare `sleep N` (>= 30s) in a shell command for observability.
/// Never kills or blocks execution — simply surfaces a trace hint.
fn detect_blind_sleep(cmd: &str) -> Option<u64> {
    let mut it = cmd.split(|c: char| c.is_whitespace() || c == ';' || c == '&' || c == '|');
    while let Some(tok) = it.next() {
        if tok == "sleep" {
            if let Some(arg) = it.find(|s| !s.is_empty()) {
                let num = arg.trim_end_matches(|c: char| c == 's' || c == 'S');
                if let Ok(secs) = num.parse::<u64>() {
                    if secs >= 30 { return Some(secs); }
                }
            }
        }
    }
    None
}

fn push_text_lines(st: &mut StreamState, text: &str) {
    for raw in text.lines() {
        let l = raw.trim();
        if l.is_empty() { continue; }
        let formatted = one_line(l, TEXT_LINE_MAX);
        let dup = st.trace.last().map(|t| t.ends_with(&format!(">> {}", formatted))).unwrap_or(false);
        if !dup { push_raw_trace(st, ">>", &formatted); }
    }
}

fn push_text_delta(st: &mut StreamState, delta: &str) {
    st.text.push_str(delta);
    st.pending_text.push_str(delta);
    while let Some(nl) = st.pending_text.find('\n') {
        let line: String = st.pending_text.drain(..=nl).collect();
        push_text_lines(st, &line);
    }
}

fn flush_pending_text(st: &mut StreamState) {
    if st.pending_text.trim().is_empty() {
        st.pending_text.clear();
        return;
    }
    let rem = std::mem::take(&mut st.pending_text);
    push_text_lines(st, &rem);
}

/* ------------------------------------------------------------------ */
/* pi --mode json                                                      */
/* ------------------------------------------------------------------ */

/// Summarize a provider error payload into one bounded line that keeps the
/// HTTP status, provider error code, workspace id, and request id when present.
/// A pi provider rejection arrives as e.g.
/// `402: {"code":"insufficient_balance","details":{"workspace_id":"ws-1"},...}`;
/// the report and error_detail need `HTTP 402 insufficient_balance
/// (workspace ws-1; request id req-1)` rather than a truncated raw blob or an
/// empty report, so an operator can correlate the rejection with the provider.
pub fn summarize_provider_error(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return String::new(); }
    let low = trimmed.to_ascii_lowercase();

    let mut status: Option<u16> = None;
    let leading: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    if leading.len() == 3 && trimmed[leading.len()..].trim_start().starts_with(':') {
        if let Ok(n) = leading.parse::<u16>() { status = Some(n); }
    }
    if status.is_none() {
        if let Some(idx) = low.find("http ") {
            let digits: String = low[idx + 5..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.len() == 3 { status = digits.parse().ok(); }
        }
    }

    let mut code: Option<String> = None;
    if let Some(at) = find_key(trimmed, "code") {
        let bytes = trimmed.as_bytes();
        let mut i = at + 6; // len("\"code\"")
        skip_ws(bytes, &mut i);
        if bytes.get(i) == Some(&b':') { i += 1; }
        skip_ws(bytes, &mut i);
        if bytes.get(i) == Some(&b'"') {
            if let Some(v) = read_json_string(bytes, &mut i) {
                if !v.trim().is_empty() { code = Some(v); }
            }
        }
    }
    if code.is_none() {
        if let Some(idx) = low.find("[code=") {
            let rest = &trimmed[idx + 6..];
            let end = rest.find(|c: char| c == ']' || c.is_whitespace()).unwrap_or(rest.len());
            let v = rest[..end].trim();
            if !v.is_empty() { code = Some(v.to_string()); }
        }
    }

    let mut workspace: Option<String> = None;
    for key in ["workspace_id", "workspaceId"] {
        let Some(at) = find_key(trimmed, key) else { continue };
        let bytes = trimmed.as_bytes();
        let mut i = at + key.len() + 2;
        skip_ws(bytes, &mut i);
        if bytes.get(i) == Some(&b':') { i += 1; }
        skip_ws(bytes, &mut i);
        if bytes.get(i) == Some(&b'"') {
            if let Some(v) = read_json_string(bytes, &mut i) {
                if !v.trim().is_empty() { workspace = Some(v); break; }
            }
        }
    }
    if workspace.is_none() {
        for key in ["workspaceId=", "workspace_id="] {
            let Some(idx) = trimmed.find(key) else { continue };
            let rest = &trimmed[idx + key.len()..];
            let end = rest.find(|c: char| {
                matches!(c, '&' | '"' | ')' | ']' | ' ' | '\t' | '\n' | '\r')
            }).unwrap_or(rest.len());
            let v = rest[..end].trim();
            if !v.is_empty() { workspace = Some(v.to_string()); break; }
        }
    }

    let mut request_id: Option<String> = None;
    for key in ["request_id", "requestId"] {
        let Some(at) = find_key(trimmed, key) else { continue };
        let bytes = trimmed.as_bytes();
        let mut i = at + key.len() + 2;
        skip_ws(bytes, &mut i);
        if bytes.get(i) == Some(&b':') { i += 1; }
        skip_ws(bytes, &mut i);
        if bytes.get(i) == Some(&b'"') {
            if let Some(v) = read_json_string(bytes, &mut i) {
                if !v.trim().is_empty() { request_id = Some(v); break; }
            }
        }
    }
    if request_id.is_none() {
        // Provider messages carry the id in prose or headers:
        // `request id <id>`, `request_id: <id>`, `requestId=<id>`, `x-request-id: <id>`.
        let bytes = trimmed.as_bytes();
        'markers: for marker in ["request id", "request_id", "requestid", "request-id", "x-request-id"] {
            let mut search = 0usize;
            while let Some(rel) = low[search..].find(marker) {
                let idx = search + rel;
                let mut j = idx + marker.len();
                skip_ws(bytes, &mut j);
                if j < bytes.len() && (bytes[j] == b':' || bytes[j] == b'=') {
                    j += 1;
                    skip_ws(bytes, &mut j);
                }
                let rest = &trimmed[j..];
                let end = rest.find(|c: char| {
                    matches!(c, ')' | ']' | ',' | ';' | '"' | '&' | ' ' | '\t' | '\n' | '\r')
                }).unwrap_or(rest.len());
                let v = rest[..end].trim().trim_end_matches(['.', ':', ';', ',']);
                if !v.is_empty() { request_id = Some(v.to_string()); break 'markers; }
                search = idx + marker.len();
            }
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if let Some(s) = status { parts.push(format!("HTTP {}", s)); }
    if let Some(c) = code { parts.push(c); }
    if parts.is_empty() {
        return one_line(trimmed, 240);
    }
    let mut out = parts.join(" ");
    let mut meta: Vec<String> = Vec::new();
    if let Some(ws) = workspace { meta.push(format!("workspace {}", one_line(&ws, 80))); }
    if let Some(req) = request_id { meta.push(format!("request id {}", one_line(&req, 80))); }
    if !meta.is_empty() {
        out.push_str(&format!(" ({})", meta.join("; ")));
    }
    out
}

/// Extract a terminal provider error from a pi-json `message_end` (assistant
/// message) or `result` event. `stopReason=error` / `stopReason=aborted` (or
/// `isError=true`) with an `errorMessage` is a failure; successful messages and
/// retry warnings return `None` so they can never poison `last_error`.
fn pi_terminal_error(line: &str) -> Option<String> {
    let stop = json_str_field(line, "stopReason").unwrap_or_default();
    let terminal_stop = stop.eq_ignore_ascii_case("error") || stop.eq_ignore_ascii_case("aborted");
    let is_error = terminal_stop || json_bool_field(line, "isError") == Some(true);
    if !is_error { return None; }
    let msg = json_str_field(line, "errorMessage")
        .or_else(|| json_str_field(line, "finalError"))
        .or_else(|| json_str_field(line, "error"))
        .unwrap_or_default();
    let msg = msg.trim();
    if msg.is_empty() {
        let reason = if stop.is_empty() { "error".to_string() } else { stop.to_ascii_lowercase() };
        Some(format!("provider returned stopReason={reason}"))
    } else {
        Some(summarize_provider_error(msg))
    }
}

fn pi_line(line: &str, st: &mut StreamState) {
    let Some(t) = json_str_field(line, "type") else { return };
    st.touch();
    match t.as_str() {
        "session" => note_session(st, json_str_field(line, "id"), json_str_field(line, "version")),
        "turn_start" => {
            st.turns += 1;
            st.status = format!("{} · thinking", st.turn_label());
            push_raw_trace(st, "::", &format!("turn {} started", st.turns));
        }
        "message_end" => {
            flush_pending_text(st);
            let role = json_str_field(line, "role").unwrap_or_default();
            if role.is_empty() || role == "assistant" {
                if let Some(err) = pi_terminal_error(line) {
                    st.last_error = err.clone();
                    push_raw_trace(st, "!!", &format!("provider error: {}", one_line(&err, 180)));
                    st.status = format!("{} · failed", st.turn_label());
                } else {
                    // A successful assistant message after an automatic retry
                    // retires the earlier error; non-fatal warnings never touch
                    // `last_error`.
                    let stop = json_str_field(line, "stopReason").unwrap_or_default();
                    if matches!(stop.as_str(), "stop" | "length" | "toolUse") {
                        st.last_error.clear();
                    }
                }
            }
        }
        "auto_retry_start" => {
            let msg = json_str_field(line, "errorMessage").unwrap_or_default();
            let clean = one_line(&msg, 180);
            if !clean.is_empty() { st.warning = clean.clone(); }
            push_raw_trace(st, "!!", &format!("auto retry: {}", clean));
            st.status = format!("{} · retrying", st.turn_label());
        }
        "auto_retry_end" => {
            if json_bool_field(line, "success") == Some(false) {
                let msg = json_str_field(line, "finalError")
                    .or_else(|| json_str_field(line, "errorMessage"))
                    .unwrap_or_default();
                let err = if msg.trim().is_empty() {
                    "provider retry failed".to_string()
                } else {
                    summarize_provider_error(&msg)
                };
                st.last_error = err.clone();
                push_raw_trace(st, "!!", &format!("provider error: {}", one_line(&err, 180)));
                st.status = format!("{} · failed", st.turn_label());
            } else {
                st.status = format!("{} · retry recovered", st.turn_label());
            }
        }
        "tool_execution_start" => {
            flush_pending_text(st);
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
            push_raw_trace(st, "->", &format!("{} · {}", tool, detail).trim_end_matches(" · ").to_string());
            if matches!(tool.as_str(), "edit" | "write" | "multi_edit") {
                emit_edit_diff(line, st);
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
            let dur_ms = json_number_field(line, "durationMs")
                .or_else(|| st.tool_started.map(|t| t.elapsed().as_millis() as i64));
            let result_text = json_text_after(line, "result").unwrap_or_default();
            let preview = result_text.lines().find(|l| !l.trim().is_empty())
                .map(|l| one_line(l, 120)).unwrap_or_default();
            let mut out = format!("<- {} {} ", tool, if failed { "failed" } else { "ok" });
            if let Some(ms) = dur_ms {
                if ms >= 1000 { out.push_str(&format!("{:.1}s", ms as f64 / 1000.0)); }
                else { out.push_str(&format!("{}ms", ms)); }
            }
            if !preview.is_empty() { out.push_str(&format!(" · {}", preview)); }
            push_raw_trace(st, "", out.trim_end());
            push_output_block(st, &result_text, 12);
            st.status = format!("{} · finished {}", st.turn_label(), tool);
            st.tool_started = None;
        }
        "message_update" => {
            let (inp, cached, out) = read_usage(line, "usage");
            if inp > 0 || out > 0 {
                st.usage_in = inp;
                st.usage_cached_in = cached;
                st.usage_out = out;
            }
            let cost = read_cost(line, "cost");
            if cost > 0.0 { st.cost_usd = cost; }
            if line.contains("\"text_start\"") {
                push_raw_trace(st, "::", "writing response");
            }
            if line.contains("\"text_delta\"") {
                if let Some(delta) = json_str_field(line, "delta") {
                    push_text_delta(st, &delta);
                    st.status = format!("{} · writing ({} chars)", st.turn_label(), st.text.chars().count());
                }
            } else if line.contains("\"thinking_delta\"") {
                st.status = format!("{} · reasoning…", st.turn_label());
            }
        }
        "result" => {
            flush_pending_text(st);
            if let Some(err) = pi_terminal_error(line) {
                st.last_error = err.clone();
                push_raw_trace(st, "!!", &format!("provider error: {}", one_line(&err, 180)));
                st.status = format!("{} · failed", st.turn_label());
            }
            report_usage(st);
        }
        "agent_settled" => { flush_pending_text(st); report_usage(st); }
        _ => {}
    }
}

fn emit_edit_diff(line: &str, st: &mut StreamState) {
    // pi's edit args carry oldText/newText (top level or inside edits[]).
    let old = json_str_field(line, "oldText");
    let new = json_str_field(line, "newText");
    let (Some(old), Some(new)) = (old, new) else { return };
    if old == new { return; }
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut shown = 0;
    for l in &old_lines {
        if shown >= 10 { break; }
        if !new_lines.iter().any(|n| n == l) {
            push_raw_trace(st, "±", &format!("- {}", one_line(l, 240)));
            shown += 1;
        }
    }
    shown = 0;
    for l in &new_lines {
        if shown >= 10 { break; }
        if !old_lines.iter().any(|o| o == l) {
            push_raw_trace(st, "±", &format!("+ {}", one_line(l, 240)));
            shown += 1;
        }
    }
}

/* ------------------------------------------------------------------ */
/* claude -p --output-format stream-json                               */
/* ------------------------------------------------------------------ */

fn claude_line(line: &str, st: &mut StreamState) {
    let Some(t) = json_str_field(line, "type") else { return };
    st.touch();
    match t.as_str() {
        "system" => {
            if let Some(sid) = json_str_field(line, "session_id") { note_session(st, Some(sid), None); }
            if let Some(model) = json_str_field(line, "model") {
                if st.trace.len() < 4 { push_raw_trace(st, "::", &format!("model {}", one_line(&model, 80))); }
            }
            if let Some(sub) = json_str_field(line, "subtype") {
                if sub == "api_retry" {
                    let attempt = json_number_field(line, "attempt").unwrap_or(1);
                    let max = json_number_field(line, "max_retries").unwrap_or(0);
                    push_raw_trace(st, "!!", &format!("api retry {}/{}", attempt, max));
                    st.status = format!("retrying (attempt {})", attempt);
                }
            }
        }
        "assistant" => {
            flush_pending_text(st);
            // Tool calls live in message.content[].type == "tool_use".
            let mut from = 0;
            while let Some(idx) = find_string_value(line, "type", "tool_use", from) {
                from = idx + 8;
                let Some(name) = json_str_field_from(line, "name", idx) else { continue };
                let args = json_object_strings(&line[idx..], "input");
                let detail = tool_detail(&args);
                st.tool_calls += 1;
                st.last_tool = name.clone();
                st.status = if detail.is_empty() {
                    format!("{} · running {}", st.turn_label(), name)
                } else {
                    format!("{} · {} {}", st.turn_label(), name, one_line(&detail, 90))
                };
                push_raw_trace(st, "->", &format!("{} · {}", name, detail).trim_end_matches(" · ").to_string());
                if matches!(name.as_str(), "Edit" | "Write" | "MultiEdit") {
                    if let (Some(old), Some(new)) = (json_str_field(&line[idx..], "old_string"), json_str_field(&line[idx..], "new_string")) {
                        emit_diff_pair(&old, &new, st);
                    }
                }
            }
        }
        "user" => {
            // tool_result blocks: report status + first line of output.
            let failed = line.contains("\"is_error\":true");
            let mut from = 0;
            while let Some(idx) = find_string_value(line, "type", "tool_result", from) {
                from = idx + 8;
                let result_text = json_text_after(&line[idx..], "content")
                    .or_else(|| json_text_after(&line[idx..], "tool_result"))
                    .unwrap_or_default();
                let preview = result_text.lines().find(|l| !l.trim().is_empty())
                    .map(|l| one_line(l, 120)).unwrap_or_default();
                let tool = if st.last_tool.is_empty() { "tool".to_string() } else { st.last_tool.clone() };
                let mut out = format!("<- {} {} ", tool, if failed { "failed" } else { "ok" });
                if !preview.is_empty() { out.push_str(&format!("· {}", preview)); }
                push_raw_trace(st, "", out.trim_end());
                push_output_block(st, &result_text, 4);
            }
        }
        "stream_event" => {
            if line.contains("\"text_delta\"") {
                if let Some(delta) = json_str_field(line, "text") {
                    push_text_delta(st, &delta);
                    st.status = format!("{} · writing ({} chars)", st.turn_label(), st.text.chars().count());
                }
            }
        }
        "result" => {
            flush_pending_text(st);
            let (inp, cached, out) = read_usage(line, "usage");
            if inp > 0 || out > 0 {
                st.usage_in = inp;
                st.usage_cached_in = cached;
                st.usage_out = out;
            }
            if let Some(c) = json_float_field(line, "total_cost_usd") { st.cost_usd = c; }
            if st.text.trim().is_empty() {
                if let Some(r) = json_str_field(line, "result") { st.text = r; }
            }
            if let Some(sid) = json_str_field(line, "session_id") { note_session(st, Some(sid), None); }
            report_usage(st);
        }
        _ => {}
    }
}

fn emit_diff_pair(old: &str, new: &str, st: &mut StreamState) {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut shown = 0;
    for l in &old_lines {
        if shown >= 3 { break; }
        if !new_lines.iter().any(|n| n == l) { push_raw_trace(st, "±", &format!("- {}", one_line(l, 160))); shown += 1; }
    }
    shown = 0;
    for l in &new_lines {
        if shown >= 3 { break; }
        if !old_lines.iter().any(|o| o == l) { push_raw_trace(st, "±", &format!("+ {}", one_line(l, 160))); shown += 1; }
    }
}

/* ------------------------------------------------------------------ */
/* codex exec --json (thread / turn / item events)                     */
/* ------------------------------------------------------------------ */

/// `type` of the nested `item` object (the outer event type is returned by
/// `json_str_field(line, "type")`, so the item type needs its own lookup).
fn codex_item_type(line: &str) -> Option<String> {
    let at = find_key(line, "item")?;
    let bytes = line.as_bytes();
    let mut i = at + 6;
    skip_ws(bytes, &mut i);
    if bytes.get(i) != Some(&b':') { return None; }
    i += 1;
    skip_ws(bytes, &mut i);
    if bytes.get(i) != Some(&b'{') { return None; }
    json_str_field_from(line, "type", i)
}

/// `changes: [{path, kind}]` of a file_change item, one trace row per file.
fn codex_file_changes(line: &str, st: &mut StreamState) {
    let mut from = 0;
    while let Some(at) = find_key_from(line, "path", from) {
        from = at + 6;
        let bytes = line.as_bytes();
        let mut i = from;
        skip_ws(bytes, &mut i);
        if bytes.get(i) != Some(&b':') { continue; }
        i += 1;
        skip_ws(bytes, &mut i);
        let Some(path) = read_json_string(bytes, &mut i) else { continue };
        let kind = json_str_field_from(line, "kind", from).unwrap_or_else(|| "update".into());
        let verb = match kind.as_str() { "add" => "write", "delete" => "delete", _ => "edit" };
        st.tool_calls += 1;
        st.last_tool = verb.to_string();
        push_raw_trace(st, "->", &format!("{} · {}", verb, one_line(&path, 200)));
    }
}

fn codex_line(line: &str, st: &mut StreamState) {
    let Some(t) = json_str_field(line, "type") else { return };
    st.touch();
    match t.as_str() {
        "thread.started" => note_session(st, json_str_field(line, "thread_id"), None),
        "turn.started" => {
            st.turns += 1;
            st.status = format!("{} · thinking", st.turn_label());
            push_raw_trace(st, "::", &format!("turn {} started", st.turns));
        }
        "item.started" | "item.updated" | "item.completed" => {
            let Some(kind) = codex_item_type(line) else { return };
            let done = t == "item.completed";
            match kind.as_str() {
                "command_execution" => {
                    let command = json_str_field(line, "command").unwrap_or_default();
                    if done {
                        let exit = json_number_field(line, "exit_code");
                        let failed = exit.map(|c| c != 0).unwrap_or(false)
                            || line.contains("\"status\":\"failed\"");
                        let dur = st.tool_started.map(|s| s.elapsed().as_millis() as i64);
                        let out_text = json_str_field(line, "aggregated_output").unwrap_or_default();
                        let preview = out_text.lines().find(|l| !l.trim().is_empty())
                            .map(|l| one_line(l, 120)).unwrap_or_default();
                        let mut out = format!("<- bash {} ", if failed { "failed" } else { "ok" });
                        if let Some(ms) = dur {
                            if ms >= 1000 { out.push_str(&format!("{:.1}s", ms as f64 / 1000.0)); }
                            else { out.push_str(&format!("{}ms", ms)); }
                        }
                        if !preview.is_empty() { out.push_str(&format!(" · {}", preview)); }
                        push_raw_trace(st, "", out.trim_end());
                        push_output_block(st, &out_text, 12);
                        st.status = format!("{} · finished bash", st.turn_label());
                        st.tool_started = None;
                    } else {
                        st.tool_calls += 1;
                        st.last_tool = "bash".into();
                        st.tool_started = Some(Instant::now());
                        st.status = format!("{} · bash {}", st.turn_label(), one_line(&command, 120));
                        push_raw_trace(st, "->", &format!("bash · {}", one_line(&command, 360)));
                        if let Some(secs) = detect_blind_sleep(&command) {
                            push_raw_trace(st, "!!", &format!("wait: blind sleep {}s — prefer condition wait or capped backoff", secs));
                        }
                    }
                }
                "mcp_tool_call" => {
                    let tool = codex_mcp_name(line);
                    if done {
                        let failed = line.contains("\"error\":{")
                            || line.contains("\"status\":\"failed\"");
                        let result = json_text_after(line, "result").unwrap_or_default();
                        let preview = result.lines().find(|l| !l.trim().is_empty())
                            .map(|l| one_line(l, 120)).unwrap_or_default();
                        let dur = st.tool_started.map(|s| s.elapsed().as_millis() as i64);
                        let mut out = format!("<- {} {} ", tool, if failed { "failed" } else { "ok" });
                        if let Some(ms) = dur {
                            if ms >= 1000 { out.push_str(&format!("{:.1}s", ms as f64 / 1000.0)); }
                            else { out.push_str(&format!("{}ms", ms)); }
                        }
                        if !preview.is_empty() { out.push_str(&format!(" · {}", preview)); }
                        push_raw_trace(st, "", out.trim_end());
                        push_output_block(st, &result, 8);
                        st.status = format!("{} · finished {}", st.turn_label(), tool);
                        st.tool_started = None;
                    } else {
                        let args = json_object_strings(line, "arguments");
                        let detail = tool_detail(&args);
                        st.tool_calls += 1;
                        st.last_tool = tool.clone();
                        st.tool_started = Some(Instant::now());
                        st.status = if detail.is_empty() {
                            format!("{} · running {}", st.turn_label(), tool)
                        } else {
                            format!("{} · {} {}", st.turn_label(), tool, one_line(&detail, 80))
                        };
                        push_raw_trace(st, "->", &format!("{} · {}", tool, detail).trim_end_matches(" · ").to_string());
                    }
                }
                "file_change" => {
                    if !done { codex_file_changes(line, st); }
                    st.status = format!("{} · edited files", st.turn_label());
                }
                "agent_message" => {
                    if done {
                        if let Some(text) = json_str_field(line, "text") {
                            let trimmed = text.trim();
                            if !trimmed.is_empty() {
                                // Keep the final substantive conclusion in `st.text` without
                                // concatenating intermediate narration; if a short trailing
                                // wakeup message arrives after a substantial report (like #10723),
                                // preserve the report and append the trailing note cleanly.
                                let prev_len = st.text.trim().chars().count();
                                let cur_len = trimmed.chars().count();
                                let prev_has_dispatch = st.text.contains("```relay-dispatch");
                                let cur_has_dispatch = trimmed.contains("```relay-dispatch");
                                if prev_len >= 400 && (cur_len < 300 || cur_len * 2 < prev_len || (prev_has_dispatch && !cur_has_dispatch)) {
                                    st.text.push_str("\n\n---\n");
                                    st.text.push_str(trimmed);
                                } else {
                                    st.text = trimmed.to_string();
                                }
                                push_text_lines(st, &text);
                                st.status = format!("{} · writing ({} chars)", st.turn_label(), st.text.chars().count());
                            }
                        }
                    }
                }
                "reasoning" => {
                    st.status = format!("{} · reasoning…", st.turn_label());
                }
                "error" => {
                    // A codex/traex `item type=error` is a non-fatal warning: the CLI
                    // reports harness notices (for example an unparsable hooks config)
                    // and recovered provider errors here and keeps the turn running.
                    // It is shown in the trace and kept in `warning`, but it must never
                    // become `error_detail` (#46658).
                    let msg = json_str_field(line, "message").unwrap_or_default();
                    let clean = one_line(&msg, 180);
                    if !clean.is_empty() { st.warning = clean.clone(); }
                    push_raw_trace(st, "!!", &clean);
                    st.status = format!("{} · warning", st.turn_label());
                }
                _ => {}
            }
        }
        "turn.completed" => {
            if let Some(at) = find_key(line, "usage") {
                let sub = &line[at..];
                let inp = json_number_field(sub, "input_tokens").unwrap_or(0).max(0) as u64;
                let cached = json_number_field(sub, "cached_input_tokens").unwrap_or(0).max(0) as u64;
                let out = json_number_field(sub, "output_tokens").unwrap_or(0).max(0) as u64;
                if inp > 0 || out > 0 { st.usage_in = inp; st.usage_cached_in = cached; st.usage_out = out; }
            }
            // A completed turn discharges an earlier failure: the runner retried and
            // succeeded, so the run is not a failure. Warnings stay in `warning`.
            st.last_error.clear();
            report_usage(st);
        }
        "turn.failed" => {
            let msg = find_key(line, "error")
                .and_then(|at| json_str_field(&line[at..], "message"))
                .or_else(|| json_str_field(line, "message"))
                .unwrap_or_default();
            let clean = one_line(&msg, 180);
            if !clean.is_empty() {
                st.last_error = clean.clone();
                push_raw_trace(st, "!!", &format!("turn failed: {}", clean));
            } else {
                push_raw_trace(st, "!!", "turn failed");
            }
            st.status = format!("{} · failed", st.turn_label());
        }
        "error" => {
            // Session-level `error` events are warnings too (the CLI keeps going and
            // signals a real failure with `turn.failed` or a non-zero exit).
            let msg = json_str_field(line, "message").unwrap_or_default();
            let clean = one_line(&msg, 180);
            if !clean.is_empty() { st.warning = clean.clone(); }
            push_raw_trace(st, "!!", &clean);
        }
        _ => {}
    }
}

/// `server.tool` when both are present, otherwise whichever exists.
fn codex_mcp_name(line: &str) -> String {
    match (json_str_field(line, "server"), json_str_field(line, "tool")) {
        (Some(s), Some(t)) => format!("{}.{}", one_line(&s, 24), one_line(&t, 40)),
        (None, Some(t)) => one_line(&t, 60),
        (Some(s), None) => one_line(&s, 60),
        _ => "mcp".into(),
    }
}

/* ------------------------------------------------------------------ */
/* agy -p --output-format json (Gemini desktop CLI / Antigravity CLI)  */
/* ------------------------------------------------------------------ */

/// One print-mode turn prints exactly one JSON object::
///
/// ```text
/// {"conversation_id":"<uuid>","status":"SUCCESS","response":"…",
///  "duration_seconds":8.17,"num_turns":1,
///  "usage":{"input_tokens":10684,"output_tokens":23,
///           "thinking_tokens":21,"cache_read_tokens":0,"total_tokens":10707}}
/// ```
///
/// There is no per-tool event stream (print mode buffers the whole turn), so the
/// trace carries the final text, the session id and one usage line. Anything that
/// is not the result envelope (warnings, partial progress lines) is kept as text
/// so a CLI change never silently swallows output.
fn agy_line(line: &str, st: &mut StreamState) {
    let l = line.trim();
    if l.is_empty() { return; }
    if !l.starts_with('{') { line_output(line, st); return; }
    st.touch();
    if let Some(sid) = json_str_field(l, "conversation_id") { note_session(st, Some(sid), None); }
    let status = json_str_field(l, "status").unwrap_or_default();
    if !status.is_empty() && !status.eq_ignore_ascii_case("success") {
        st.last_error = format!("agy status {}", one_line(&status, 40));
        push_raw_trace(st, "!!", &format!("turn ended with status {}", one_line(&status, 40)));
        st.status = one_line(&status, 60);
    }
    // agy reports input_tokens/output_tokens/cache_read_tokens per turn; the input
    // side already contains the replayed conversation, which is exactly what the
    // session-token budget needs to compare.
    let inp = json_number_field(l, "input_tokens").unwrap_or(0).max(0) as u64;
    let out = json_number_field(l, "output_tokens").unwrap_or(0).max(0) as u64;
    let cached = json_number_field(l, "cache_read_tokens").unwrap_or(0).max(0) as u64;
    if inp > 0 || out > 0 {
        st.usage_in = inp;
        st.usage_out = out;
        st.usage_cached_in = cached;
    }
    if let Some(turns) = json_number_field(l, "num_turns") {
        if turns > 0 { st.turns = turns as u32; }
    }
    if let Some(resp) = json_str_field(l, "response") {
        if !resp.trim().is_empty() {
            push_text_lines(st, &resp);
            st.text = resp;
        }
    }
    if let Some(secs) = json_float_field(l, "duration_seconds") {
        if secs > 0.0 { st.status = format!("turn finished in {:.1}s", secs); }
    }
    report_usage(st);
}

/* ------------------------------------------------------------------ */
/* plain lines                                                         */
/* ------------------------------------------------------------------ */

fn line_output(line: &str, st: &mut StreamState) {
    st.touch();
    let l = line.trim_end();
    if l.is_empty() { return; }
    st.status = one_line(l, 120);
    let formatted = one_line(l, TEXT_LINE_MAX);
    let last = st.trace.last().map(|t| t.ends_with(&format!(">> {}", formatted))).unwrap_or(false);
    if !last { push_raw_trace(st, ">>", &formatted); }
    st.text.push_str(l);
    st.text.push('\n');
}

/* ------------------------------------------------------------------ */
/* shared helpers                                                      */
/* ------------------------------------------------------------------ */

fn note_session(st: &mut StreamState, id: Option<String>, version: Option<String>) {
    let Some(id) = id else { return };
    if st.session_id.as_deref() == Some(id.as_str()) { return; }
    st.session_id = Some(id.clone());
    let mut note = format!("session {}", one_line(&id, 40));
    if let Some(v) = version { note.push_str(&format!(" · v{}", one_line(&v, 12))); }
    push_raw_trace(st, "::", &note);
}

pub fn cache_hit_pct(usage_in: u64, usage_cached_in: u64) -> u64 {
    if usage_in == 0 || usage_cached_in == 0 { return 0; }
    (usage_cached_in.min(usage_in) * 100) / usage_in
}

fn read_usage(line: &str, key: &str) -> (u64, u64, u64) {
    let Some(at) = find_key(line, key) else { return (0, 0, 0) };
    let sub = &line[at..];
    let base_in = json_number_field(sub, "input")
        .or_else(|| json_number_field(sub, "input_tokens"))
        .unwrap_or(0).max(0) as u64;
    let cached = json_number_field(sub, "cache_read_input_tokens")
        .or_else(|| json_number_field(sub, "cache_read_tokens"))
        .or_else(|| json_number_field(sub, "cached_input_tokens"))
        .unwrap_or(0).max(0) as u64;
    let inp = base_in + cached;
    let out = json_number_field(sub, "output")
        .or_else(|| json_number_field(sub, "output_tokens"))
        .unwrap_or(0).max(0) as u64;
    let total = json_number_field(sub, "totalTokens").unwrap_or(0).max(0) as u64;
    if total > 0 && inp == 0 && out == 0 { (total, 0, 0) } else { (inp, cached, out) }
}

fn read_cost(line: &str, key: &str) -> f64 {
    let Some(at) = find_key(line, key) else { return 0.0 };
    let sub = &line[at..];
    json_float_field(sub, "total").unwrap_or(0.0)
}

fn report_usage(st: &mut StreamState) {
    if st.usage_reported || (st.usage_in == 0 && st.usage_out == 0 && st.cost_usd == 0.0) { return; }
    st.usage_reported = true;
    let mut note = if st.usage_cached_in > 0 && st.usage_in > 0 {
        let pct = (st.usage_cached_in.min(st.usage_in) * 100) / st.usage_in;
        format!("usage in {} ({}% cached) out {}", human_tokens(st.usage_in), pct, human_tokens(st.usage_out))
    } else {
        format!("usage in {} out {}", human_tokens(st.usage_in), human_tokens(st.usage_out))
    };
    if st.cost_usd > 0.0 { note.push_str(&format!(" · ${:.4}", st.cost_usd)); }
    push_raw_trace(st, "::", &note);
}

/* ------------------------------------------------------------------ */
/* Progress bodies                                                     */
/* ------------------------------------------------------------------ */

pub const PROGRESS_BUDGET: usize = 12000;

/// Header line + newest trace lines. The header is what the UI shows while the
/// body scrolls; the body is what proves *what* the agent is doing.
pub fn format_progress(msg_id: i64, st: &StreamState) -> String {
    let elapsed = st.started.elapsed().as_secs();
    let status = st.status.trim();
    let mut head = format!("#{} · {}s", msg_id, elapsed);
    if !status.is_empty() { head.push_str(" · "); head.push_str(status); }
    let head = one_line(&head, 300);

    let mut newest: Vec<String> = Vec::new();
    let pending = st.pending_text.trim();
    if !pending.is_empty() {
        newest.push(format!("+{}s >> {}", elapsed, one_line(pending, 190)));
    }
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

/// Compact 1-line progress header (`#msg_id · Xs · status`), used both as the
/// first line of progress bodies and as a low-cost keep-alive heartbeat.
pub fn format_progress_header(msg_id: i64, st: &StreamState) -> String {
    let elapsed = st.started.elapsed().as_secs();
    let head = if st.status.is_empty() {
        format!("#{} · {}s · working", msg_id, elapsed)
    } else {
        format!("#{} · {}s · {}", msg_id, elapsed, st.status)
    };
    one_line(&head, 300)
}

/// Format an incremental progress payload containing only trace lines emitted
/// after `last_sent_tail` (plus at most 1 overlap line for FE merge continuity).
/// Falls back to a header-only heartbeat when nothing new was emitted.
pub fn format_progress_delta(msg_id: i64, st: &StreamState, last_sent_tail: Option<&str>) -> (String, Option<String>) {
    let head = format_progress_header(msg_id, st);
    let newest_tail = st.trace.last().cloned();
    let start_idx = match last_sent_tail {
        None => 0,
        Some(prev) => match st.trace.iter().rposition(|l| l == prev) {
            Some(pos) if pos + 1 >= st.trace.len() => return (head, newest_tail),
            Some(pos) => pos, // include 1 overlap line so FE merge() aligns cleanly
            None => st.trace.len().saturating_sub(20),
        },
    };
    let mut kept: Vec<String> = Vec::new();
    let mut total = head.len();
    for l in st.trace[start_idx..].iter().rev() {
        if total + l.len() + 1 > PROGRESS_BUDGET { break; }
        total += l.len() + 1;
        kept.push(l.clone());
    }
    kept.reverse();
    let mut out = head;
    for l in kept { out.push('\n'); out.push_str(&l); }
    (out, newest_tail)
}

/// Return up to `n` trace lines in chronological order, prioritizing assistant
/// text (`>>`) and warning (`!!`) lines so heavy tool traffic does not evict
/// human-readable reasoning and progress notes.
pub fn trace_tail(st: &StreamState, n: usize) -> String {
    if n == 0 || st.trace.is_empty() { return String::new(); }
    if st.trace.len() <= n { return st.trace.join("\n"); }
    let mut keep = vec![false; st.trace.len()];
    let mut used = 0usize;
    for i in (0..st.trace.len()).rev() {
        if used >= n { break; }
        if is_priority_trace_line(&st.trace[i]) {
            keep[i] = true;
            used += 1;
        }
    }
    for i in (0..st.trace.len()).rev() {
        if used >= n { break; }
        if !keep[i] {
            keep[i] = true;
            used += 1;
        }
    }
    st.trace.iter().enumerate()
        .filter(|(i, _)| keep[*i])
        .map(|(_, l)| l.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(|l| l.trim_end().to_string()).collect()
    }

    fn tags(st: &StreamState) -> Vec<String> {
        st.trace.iter().map(|l| {
            let (_, rest) = l.split_once(' ').unwrap_or(("", ""));
            rest.chars().take(2).collect::<String>().trim().to_string()
        }).collect()
    }

    #[test]
    fn read_json_string_long_body_scales_linearly() {
        let body = "a".repeat(200_000);
        let input = format!("\"{}\"", body);
        let started = std::time::Instant::now();
        let mut i = 0usize;
        let parsed = read_json_string(input.as_bytes(), &mut i).expect("long JSON string must parse");
        assert_eq!(parsed, body);
        assert_eq!(i, input.len());
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "long JSON string parse took {:?}", started.elapsed());
    }

    #[test]
    fn read_json_string_decodes_utf8_and_escapes() {
        let input = "\"caf\\u00e9 中文 \\\"x\\\" \\\\n\"";
        let mut i = 0usize;
        let parsed = read_json_string(input.as_bytes(), &mut i).expect("unicode string must parse");
        assert_eq!(parsed, "café 中文 \"x\" \\n");
        assert_eq!(i, input.len());
    }

    #[test]
    fn pi_stream_yields_typed_trace_lines() {
        let mut st = StreamState::new();
        Flavor::PiJson.parse_line(r#"{"type":"session","id":"relay-pi-go","version":3}"#, &mut st);
        assert_eq!(st.session_id.as_deref(), Some("relay-pi-go"));
        Flavor::PiJson.parse_line(r#"{"type":"turn_start"}"#, &mut st);
        Flavor::PiJson.parse_line(
            r#"{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"ls -la /tmp"}}"#, &mut st);
        Flavor::PiJson.parse_line(
            r#"{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","result":{"content":[{"type":"text","text":"drwxr-xr-x"}]},"isError":false,"durationMs":820}"#, &mut st);
        Flavor::PiJson.parse_line(
            r#"{"type":"message_update","usage":{"input":18000,"output":412},"assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Hello\nworld"}}"#, &mut st);
        assert_eq!(st.text, "Hello\nworld");
        assert_eq!(st.tool_calls, 1);
        let body = format_progress(20, &st);
        assert!(body.starts_with("#20 · "), "{}", body);
        assert!(body.contains("-> bash · ls -la /tmp"), "{}", body);
        assert!(body.contains("<- bash ok 820ms"), "{}", body);
        assert!(body.contains(">> Hello"), "{}", body);
        assert!(body.contains(":: session relay-pi-go"), "{}", body);
        st.turns = 1;
        report_usage(&mut st);
        assert!(format_progress(20, &st).contains(":: usage in 18.0k out 412"));
    }

    #[test]
    fn pi_provider_402_message_end_sets_last_error_with_http_status_and_workspace() {
        let mut st = StreamState::new();
        Flavor::PiJson.parse_line(r#"{"type":"session","id":"relay-pi-402","version":3}"#, &mut st);
        Flavor::PiJson.parse_line(r#"{"type":"turn_start"}"#, &mut st);
        Flavor::PiJson.parse_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"402: {\"code\":\"insufficient_balance\",\"details\":{\"billingReason\":\"first_recharge_required\",\"workspace_id\":\"ws-sanitized-402\"},\"message\":\"workspace needs recharge (HTTP 402)\",\"type\":\"insufficient_balance\"}"}}"#,
            &mut st);
        assert_eq!(
            st.last_error,
            "HTTP 402 insufficient_balance (workspace ws-sanitized-402)"
        );
        assert!(st.last_error.contains("HTTP 402"), "{}", st.last_error);
        assert!(st.last_error.contains("insufficient_balance"), "{}", st.last_error);
        assert!(st.last_error.contains("ws-sanitized-402"), "{}", st.last_error);
        assert!(st.trace.iter().any(|l| l.contains("!! provider error: HTTP 402")), "{:?}", st.trace);
        assert!(st.text.trim().is_empty(), "a rejected turn produced no text");

        // The second provider payload form has code=null and only carries the
        // workspace id in the recharge URL; classification must still keep both.
        let mut st2 = StreamState::new();
        Flavor::PiJson.parse_line(
            r#"{"type":"result","stopReason":"error","errorMessage":"402: {\"code\":null,\"message\":\"[code=insufficient_balance] recharge https://console.example.test/dashboard?workspaceId=ws-url-402&billing=recharge (out of its allowance)\",\"type\":\"api_error\"}"}"#,
            &mut st2);
        assert_eq!(
            st2.last_error,
            "HTTP 402 insufficient_balance (workspace ws-url-402)"
        );
    }

    #[test]
    fn pi_provider_402_preserves_request_id_and_handles_aborted() {
        // Exact shape of a real pi-json provider 402 message_end: workspace id
        // in JSON details, request id only in the prose message.
        let mut st = StreamState::new();
        Flavor::PiJson.parse_line(r#"{"type":"session","id":"relay-pi-402","version":3}"#, &mut st);
        Flavor::PiJson.parse_line(r#"{"type":"turn_start"}"#, &mut st);
        Flavor::PiJson.parse_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"402: {\"code\":\"insufficient_balance\",\"details\":{\"billingReason\":\"first_recharge_required\",\"workspace_id\":\"m4qjzx3nppjgup3zz7vmsair\"},\"message\":\"open-design: [code=insufficient_balance] This workspace needs its first API wallet recharge. Recharge the workspace, then retry with the same API key after the credits arrive. https://console.example.test/dashboard?workspaceId=m4qjzx3nppjgup3zz7vmsair&billing=recharge (HTTP 402, request id d14e81a6-2155-4fd6-a3de-23b4a1ef4991)\",\"type\":\"insufficient_balance\"}"}}"#,
            &mut st);
        assert_eq!(
            st.last_error,
            "HTTP 402 insufficient_balance (workspace m4qjzx3nppjgup3zz7vmsair; request id d14e81a6-2155-4fd6-a3de-23b4a1ef4991)"
        );
        assert!(st.last_error.contains("request id d14e81a6-2155-4fd6-a3de-23b4a1ef4991"), "{}", st.last_error);
        assert!(st.trace.iter().any(|l| l.contains("!! provider error: HTTP 402")), "{:?}", st.trace);

        // A JSON requestId field is also preserved when prose lacks it.
        let mut st2 = StreamState::new();
        Flavor::PiJson.parse_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"402: {\"code\":\"insufficient_balance\",\"details\":{\"workspace_id\":\"ws-json-402\",\"request_id\":\"req-json-402\"}}"}}"#,
            &mut st2);
        assert_eq!(
            st2.last_error,
            "HTTP 402 insufficient_balance (workspace ws-json-402; request id req-json-402)"
        );

        // stopReason=aborted is terminal too, and a clean stop stays clean.
        let mut st3 = StreamState::new();
        Flavor::PiJson.parse_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"aborted","errorMessage":"402: {\"code\":\"insufficient_balance\",\"details\":{\"workspace_id\":\"ws-abort-402\"}}"}}"#,
            &mut st3);
        assert!(st3.last_error.contains("HTTP 402 insufficient_balance"), "{}", st3.last_error);
        let mut st4 = StreamState::new();
        Flavor::PiJson.parse_line(
            r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"normal answer"}}"#,
            &mut st4);
        Flavor::PiJson.parse_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"normal answer"}],"stopReason":"stop"}}"#,
            &mut st4);
        assert!(st4.last_error.is_empty(), "normal turn poisoned: {}", st4.last_error);
        assert!(st4.text.contains("normal answer"), "{}", st4.text);
    }

    #[test]
    fn pi_provider_error_request_id_variants_and_spaced_booleans() {
        // Prose separator variants and trailing punctuation are normalized.
        for (prose, want) in [
            ("recharge needed (HTTP 402, request id: req-colon-402).", "req-colon-402"),
            ("recharge needed (HTTP 402, request_id: req-underscore-402)", "req-underscore-402"),
            ("recharge needed (HTTP 402, requestId=req-url-402)", "req-url-402"),
            ("recharge needed (HTTP 402, x-request-id: req-header-402)", "req-header-402"),
        ] {
            let raw = format!(
                r#"{{"type":"message_end","message":{{"role":"assistant","content":[],"stopReason":"error","errorMessage":"402: {{\"code\":\"insufficient_balance\",\"details\":{{\"workspace_id\":\"ws-req-402\"}},\"message\":\"{prose}\"}}"}}}}"#
            );
            let mut st = StreamState::new();
            Flavor::PiJson.parse_line(&raw, &mut st);
            assert!(
                st.last_error.contains(want),
                "prose {prose:?} -> {}",
                st.last_error
            );
            assert!(
                !st.last_error.contains(&format!("{want}.")),
                "trailing punctuation kept: {}",
                st.last_error
            );
        }

        // Spaced JSON booleans are still terminal.
        let mut spaced = StreamState::new();
        Flavor::PiJson.parse_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"isError": true,"errorMessage":"402: {\"code\":\"insufficient_balance\",\"details\":{\"workspace_id\":\"ws-spaced-402\"}}"}}"#,
            &mut spaced);
        assert!(spaced.last_error.contains("HTTP 402 insufficient_balance"), "{}", spaced.last_error);

        // Spaced auto_retry_end failure is terminal; spaced success is recovered.
        let mut retry_failed = StreamState::new();
        Flavor::PiJson.parse_line(
            r#"{"type":"auto_retry_end","success": false,"finalError":"402: {\"code\":\"insufficient_balance\",\"details\":{\"workspace_id\":\"ws-retry-fail\"}}"}"#,
            &mut retry_failed);
        assert!(retry_failed.last_error.contains("HTTP 402"), "{}", retry_failed.last_error);
        let mut retry_ok = StreamState::new();
        Flavor::PiJson.parse_line(
            r#"{"type":"auto_retry_end","success": true}"#,
            &mut retry_ok);
        assert!(retry_ok.last_error.is_empty(), "{}", retry_ok.last_error);
    }

    #[test]
    fn pi_nonfatal_retry_warning_and_success_never_poison_last_error() {
        let mut st = StreamState::new();
        // A retry notice with an errorMessage is non-fatal: pi keeps running.
        Flavor::PiJson.parse_line(
            r#"{"type":"auto_retry_start","attempt":1,"maxAttempts":3,"delayMs":2000,"errorMessage":"529 overloaded"}"#,
            &mut st);
        assert!(st.last_error.is_empty(), "warning became last_error: {}", st.last_error);
        assert!(st.warning.contains("529 overloaded"), "{}", st.warning);
        // The retried assistant message succeeds and settles cleanly.
        Flavor::PiJson.parse_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"stop","usage":{"input":10,"output":2}}}"#,
            &mut st);
        assert!(st.last_error.is_empty(), "successful message became last_error: {}", st.last_error);

        // An earlier failed message is retired by a later successful response.
        Flavor::PiJson.parse_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"402: {\"code\":\"insufficient_balance\",\"details\":{\"workspace_id\":\"ws-retry-402\"}}"}}"#,
            &mut st);
        assert!(st.last_error.contains("HTTP 402"), "{}", st.last_error);
        Flavor::PiJson.parse_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"stop"}}"#,
            &mut st);
        assert!(st.last_error.is_empty(), "recovered turn kept an old failure: {}", st.last_error);
        assert!(st.warning.contains("529 overloaded"), "warning stays visible: {}", st.warning);
    }

    #[test]
    fn agy_json_envelope_yields_text_session_and_usage() {
        let mut st = StreamState::new();
        Flavor::AgyJson.parse_line(
            r#"{"conversation_id":"64707c57-fd48-4609-8109-651aca9dd67e","status":"SUCCESS","response":"1) arm64\n2) 1.6.2\n","duration_seconds":8.168851,"num_turns":3,"usage":{"input_tokens":23773,"output_tokens":77,"thinking_tokens":64,"cache_read_tokens":20265,"total_tokens":23850}}"#,
            &mut st);
        assert_eq!(st.session_id.as_deref(), Some("64707c57-fd48-4609-8109-651aca9dd67e"));
        assert_eq!(st.text, "1) arm64\n2) 1.6.2\n");
        assert_eq!(st.usage_in, 23773);
        assert_eq!(st.usage_out, 77);
        assert_eq!(st.usage_cached_in, 20265);
        assert_eq!(st.turns, 3);
        assert_eq!(st.status, "turn finished in 8.2s");
        let body = format_progress(9, &st);
        assert!(body.contains(">> 1) arm64"), "{}", body);
        assert!(body.contains("usage in 23.8k (85% cached) out 77"), "{}", body);
        assert!(body.contains("session 64707c57-fd48-4609-8109-651aca9dd67e"), "{}", body);
    }

    #[test]
    fn agy_json_failure_marks_error_and_keeps_plain_lines() {
        let mut st = StreamState::new();
        Flavor::AgyJson.parse_line(
            r#"{"conversation_id":"a-b-c","status":"ERROR","response":"","duration_seconds":1.5,"num_turns":1,"usage":{"input_tokens":100,"output_tokens":0}}"#,
            &mut st);
        assert!(st.last_error.contains("agy status ERROR"), "{}", st.last_error);
        assert!(st.trace.iter().any(|l| l.contains("!! turn ended with status ERROR")), "{:?}", st.trace);
        // A CLI that prints a warning before/without the envelope must not be swallowed.
        Flavor::AgyJson.parse_line("warning: proxy unreachable", &mut st);
        assert!(st.text.contains("warning: proxy unreachable"), "{}", st.text);
    }

    #[test]
    fn agy_is_classified_as_json_flavour_and_lines_stays_available() {
        assert_eq!(Flavor::parse_name("agy"), Some(Flavor::AgyJson));
        assert_eq!(Flavor::parse_name("agy-json"), Some(Flavor::AgyJson));
        assert_eq!(Flavor::parse_name("lines"), Some(Flavor::Lines));
        assert_eq!(Flavor::AgyJson.name(), "agy-json");
    }

    #[test]
    fn claude_stream_yields_tool_text_and_cost() {
        let mut st = StreamState::new();
        Flavor::ClaudeJson.parse_line(
            r#"{"type":"system","subtype":"init","session_id":"8f3a2c","model":"claude-opus-4-5","tools":["Bash"]}"#, &mut st);
        assert_eq!(st.session_id.as_deref(), Some("8f3a2c"));
        Flavor::ClaudeJson.parse_line(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"make test"}}]},"session_id":"8f3a2c"}"#, &mut st);
        assert_eq!(st.tool_calls, 1);
        Flavor::ClaudeJson.parse_line(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":false,"content":[{"type":"text","text":"all model tests passed"}]}]},"session_id":"8f3a2c"}"#, &mut st);
        Flavor::ClaudeJson.parse_line(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Done."}}}"#, &mut st);
        Flavor::ClaudeJson.parse_line(
            r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":12400,"result":"Done.","total_cost_usd":0.0123,"usage":{"input":21000,"output":640},"session_id":"8f3a2c"}"#, &mut st);
        assert_eq!(st.text, "Done.");
        assert!((st.cost_usd - 0.0123).abs() < 1e-9);
        let body = format_progress(7, &st);
        assert!(body.contains("-> Bash · make test"), "{}", body);
        assert!(body.contains("<- Bash ok"), "{}", body);
        assert!(body.contains(">> Done."), "{}", body);
        assert!(body.contains("usage in 21.0k out 640 · $0.0123"), "{}", body);
    }

    #[test]
    fn claude_edit_arguments_become_diff_lines() {
        let mut st = StreamState::new();
        Flavor::ClaudeJson.parse_line(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Edit","input":{"file_path":"web/index.html","old_string":"const a = 1;\nconst b = 2;","new_string":"const a = 1;\nconst b = 3;"}}]}}"#, &mut st);
        let body = format_progress(1, &st);
        assert!(body.contains("-> Edit · web/index.html"), "{}", body);
        assert!(body.contains("± - const b = 2;"), "{}", body);
        assert!(body.contains("± + const b = 3;"), "{}", body);
    }

    #[test]
    fn tool_results_carry_expandable_output_lines() {
        let mut st = StreamState::new();
        let body = (1..=15).map(|i| format!("line {}", i)).collect::<Vec<_>>().join("\\n");
        let line = format!(r#"{{"type":"tool_execution_end","toolName":"bash","result":{{"content":[{{"type":"text","text":"{}"}}]}},"isError":false,"durationMs":90}}"#, body);
        Flavor::PiJson.parse_line(&line, &mut st);
        let out: Vec<&String> = st.trace.iter().filter(|l| l.contains(" | ")).collect();
        assert_eq!(out.len(), 12, "{:?}", st.trace);
        assert!(out[0].ends_with("| line 1"));
        assert!(out[11].ends_with("| line 12"), "bounded to twelve lines");
    }

    #[test]
    fn plain_lines_become_output_text() {
        let mut st = StreamState::new();
        Flavor::Lines.parse_line("building project…", &mut st);
        Flavor::Lines.parse_line("  done in 2.4s  ", &mut st);
        assert_eq!(st.text, "building project…\n  done in 2.4s\n");
        assert!(format_progress(3, &st).contains(">> done in 2.4s"));
        assert!(format_progress(3, &st).contains(">> done in 2.4s"));
    }

    #[test]
    fn trace_stays_bounded_and_keeps_newest_lines() {
        let mut st = StreamState::new();
        for i in 0..1200 { push_trace(&mut st, &format!("-> tool{}: {}", i, "x".repeat(180))); }
        let body = format_progress(1, &st);
        assert!(body.len() <= PROGRESS_BUDGET + 500, "len={}", body.len());
        assert!(body.contains("tool1199"));
        assert!(!body.contains("tool0:"), "old trace lines are dropped");
        assert_eq!(st.trace.len(), 1000);
    }

    #[test]
    fn codex_stream_yields_tools_messages_and_usage() {
        let mut st = StreamState::new();
        Flavor::CodexJson.parse_line(r#"{"type":"thread.started","thread_id":"01a2b3c4"}"#, &mut st);
        assert_eq!(st.session_id.as_deref(), Some("01a2b3c4"));
        Flavor::CodexJson.parse_line(r#"{"type":"turn.started"}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.started","item":{"id":"i1","type":"command_execution","command":"make test","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.completed","item":{"id":"i1","type":"command_execution","command":"make test","aggregated_output":"64/64 seeds passed\n0 failures\n","exit_code":0,"status":"completed"}}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"Tests pass."}}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"turn.completed","usage":{"input_tokens":91794,"cached_input_tokens":47872,"output_tokens":100}}"#, &mut st);
        assert_eq!(st.tool_calls, 1);
        assert_eq!(st.text.trim(), "Tests pass.");
        let body = format_progress(11, &st);
        assert!(body.contains("-> bash · make test"), "{}", body);
        assert!(body.contains("<- bash ok"), "{}", body);
        assert!(body.contains("| 64/64 seeds passed"), "{}", body);
        assert!(body.contains(">> Tests pass."), "{}", body);
        assert!(body.contains("usage in 91.8k (52% cached) out 100"), "{}", body);
    }

    #[test]
    fn codex_keeps_only_final_agent_message_in_narrative_and_preserves_trace() {
        let mut st = StreamState::default();
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"Checking logs first..."}}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.completed","item":{"id":"m2","type":"agent_message","text":"Final conclusion: fixed and verified."}}"#, &mut st);
        assert_eq!(st.text.trim(), "Final conclusion: fixed and verified.");
        let joined = st.trace.join("\n");
        assert!(joined.contains("Checking logs first..."));
        assert!(joined.contains("Final conclusion: fixed and verified."));
    }

    #[test]
    fn codex_preserves_substantive_report_when_short_wakeup_note_follows() {
        let mut st = StreamState::default();
        let report = "Final report: ".to_string() + &"verified detail. ".repeat(35);
        let msg1 = format!(r#"{{"type":"item.completed","item":{{"id":"m1","type":"agent_message","text":"{}"}}}}"#, report);
        Flavor::CodexJson.parse_line(&msg1, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.completed","item":{"id":"m2","type":"agent_message","text":"Background probe exited; status unchanged."}}"#, &mut st);
        assert!(st.text.contains("Final report:"));
        assert!(st.text.contains("Background probe exited; status unchanged."));
        assert!(st.text.contains("\n\n---\n"));
    }

    #[test]
    fn codex_never_drops_relay_dispatch_block_on_followup_wakeup() {
        let mut st = StreamState::default();
        let report = "Completed MR merge.\n".to_string() + &"details ".repeat(60)
            + "\n```relay-dispatch\nto: @flowkit\nkind: task\nbody: fix code-lint\n```";
        let msg1 = format!(r#"{{"type":"item.completed","item":{{"id":"m1","type":"agent_message","text":{}}}}}"#, serde_json_str(&report));
        Flavor::CodexJson.parse_line(&msg1, &mut st);
        let wakeup = "Both background watcher tasks have now exited and no pending probes remain; delivery result is unchanged with MR merged, java_ut green, diff line coverage 100.00%, and diff-scoped code-lint clean across all twenty changed source files in the repository.";
        let msg2 = format!(r#"{{"type":"item.completed","item":{{"id":"m2","type":"agent_message","text":{}}}}}"#, serde_json_str(wakeup));
        Flavor::CodexJson.parse_line(&msg2, &mut st);
        assert!(st.text.contains("```relay-dispatch"), "dispatch block must survive trailing wakeup note");
        assert!(st.text.contains("Both background watcher tasks"));
    }

    fn serde_json_str(s: &str) -> String {
        let mut out = String::from("\"");
        for ch in s.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    #[test]
    fn codex_mcp_and_file_change_items_are_typed_rows() {
        let mut st = StreamState::new();
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.started","item":{"id":"i3","type":"mcp_tool_call","server":"nowledge-mem","tool":"read_working_memory","arguments":{},"result":null,"error":null,"status":"in_progress"}}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r##"{"type":"item.completed","item":{"id":"i3","type":"mcp_tool_call","server":"nowledge-mem","tool":"read_working_memory","arguments":{},"result":{"content":[{"type":"text","text":"# Working Memory"}]},"error":null,"status":"completed"}}"##, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.started","item":{"id":"i4","type":"file_change","changes":[{"path":"docs/a.md","kind":"add"},{"path":"src/b.rs","kind":"update"}],"status":"in_progress"}}"#, &mut st);
        let body = format_progress(3, &st);
        assert!(body.contains("-> nowledge-mem.read_working_memory"), "{}", body);
        assert!(body.contains("<- nowledge-mem.read_working_memory ok"), "{}", body);
        assert!(body.contains("-> write · docs/a.md"), "{}", body);
        assert!(body.contains("-> edit · src/b.rs"), "{}", body);
    }

    #[test]
    fn flavor_names_round_trip() {
        for (s, f) in [("pi", Flavor::PiJson), ("pi-json", Flavor::PiJson), ("claude", Flavor::ClaudeJson),
                       ("claude-json", Flavor::ClaudeJson), ("codex", Flavor::CodexJson),
                       ("codex-json", Flavor::CodexJson), ("traex-json", Flavor::CodexJson),
                       ("lines", Flavor::Lines), ("text", Flavor::Lines)] {
            assert_eq!(Flavor::parse_name(s), Some(f), "{}", s);
        }
        assert_eq!(Flavor::parse_name("nope"), None);
        assert_eq!(Flavor::PiJson.name(), "pi-json");
    }

    #[test]
    fn json_scanner_reads_nested_args_and_escaped_text() {
        let line = r#"{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"cd /tmp && echo \"hi\"\nls","timeout":10}}"#;
        assert_eq!(json_str_field(line, "type").as_deref(), Some("tool_execution_start"));
        let args = json_object_strings(line, "args");
        assert_eq!(args.len(), 1);
        assert_eq!(args[0].1, "cd /tmp && echo \"hi\"\nls");
        assert_eq!(tool_detail(&args), "cd /tmp && echo \"hi\" ls");
        let end = r#"{"type":"tool_execution_end","result":{"content":[{"type":"text","text":"total 4\nfile.txt"}]},"durationMs":1234}"#;
        assert_eq!(json_text_after(end, "result").as_deref(), Some("total 4\nfile.txt"));
        assert_eq!(json_number_field(end, "durationMs"), Some(1234));
    }

    #[test]
    fn codex_interleaved_text_and_tools_preserve_chronological_order() {
        let mut st = StreamState::new();
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.started","item":{"id":"i1","type":"command_execution","command":"ls /tmp","status":"in_progress"}}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.completed","item":{"id":"i1","type":"command_execution","command":"ls /tmp","aggregated_output":"a.txt\n","exit_code":0,"status":"completed"}}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"Step 1 done, checking tests."}}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.started","item":{"id":"i2","type":"command_execution","command":"make test","status":"in_progress"}}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.completed","item":{"id":"i2","type":"command_execution","command":"make test","aggregated_output":"ok\n","exit_code":0,"status":"completed"}}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.completed","item":{"id":"m2","type":"agent_message","text":"All green."}}"#, &mut st);
        let body = format_progress(42, &st);
        let p_t1 = body.find("-> bash · ls /tmp").unwrap();
        let p_r1 = body.find("<- bash ok").unwrap();
        let p_m1 = body.find(">> Step 1 done").unwrap();
        let p_t2 = body.find("-> bash · make test").unwrap();
        let p_m2 = body.find(">> All green.").unwrap();
        assert!(p_t1 < p_r1 && p_r1 < p_m1 && p_m1 < p_t2 && p_t2 < p_m2,
                "events must stay strictly chronological:\n{}", body);
    }

    #[test]
    fn text_lines_are_preserved_across_heavy_tool_traffic_and_wider_cap() {
        let mut st = StreamState::new();
        let long_note = format!("plan: {}", "a".repeat(900));
        push_text_lines(&mut st, &long_note);
        for i in 0..1200 {
            push_raw_trace(&mut st, "->", &format!("bash · step {}", i));
        }
        assert!(st.trace.iter().any(|l| l.contains(">> plan:") && l.len() > 800),
                "assistant text should survive buffer trim and keep >800 chars");
        let tail = trace_tail(&st, 50);
        assert_eq!(tail.lines().count(), 50);
        assert!(tail.contains(">> plan:"), "trace_tail must prioritize assistant text lines");
        assert!(tail.contains("step 1199"), "trace_tail should fill remainder with newest tool lines");
    }

    #[test]
    fn format_progress_delta_sends_header_only_when_idle_and_only_new_lines() {
        let mut st = StreamState::new();
        push_raw_trace(&mut st, "->", "bash · ls");
        push_raw_trace(&mut st, "<-", "bash ok 10ms");
        let (first, tail1) = format_progress_delta(42, &st, None);
        assert!(first.contains("-> bash · ls"));
        assert!(first.contains("<- bash ok 10ms"));

        // No new lines -> header-only keep-alive heartbeat (~30-60 bytes).
        let (hb, tail2) = format_progress_delta(42, &st, tail1.as_deref());
        assert_eq!(hb.lines().count(), 1, "idle heartbeat must be header-only: {}", hb);
        assert_eq!(tail2, tail1);

        // One new line -> only overlap + new line, not the whole history.
        push_raw_trace(&mut st, ">>", "done step 1");
        let (delta, tail3) = format_progress_delta(42, &st, tail2.as_deref());
        assert!(!delta.contains("-> bash · ls"), "old lines must not be resent: {}", delta);
        assert!(delta.contains("<- bash ok 10ms"), "1 overlap line keeps FE merge aligned: {}", delta);
        assert!(delta.contains(">> done step 1"));
        assert_ne!(tail3, tail2);
    }

    #[test]
    fn detect_blind_sleep_flags_long_waits_only() {
        assert_eq!(detect_blind_sleep("sleep 2 && echo ok"), None);
        assert_eq!(detect_blind_sleep("sleep 29"), None);
        assert_eq!(detect_blind_sleep("sleep 30"), Some(30));
        assert_eq!(detect_blind_sleep("echo waiting; sleep 120s && check"), Some(120));
        assert_eq!(detect_blind_sleep("echo 'no sleep here'"), None);
    }

    /// #46658: codex/traex reports harness notices (an unparsable hooks config,
    /// a recovered provider error) as `item type=error` or a session `error`
    /// event. Those are warnings: the turn keeps running, so they belong in
    /// `warning`/trace and must leave `last_error` empty. A genuine `turn.failed`
    /// still lands in `last_error`, and a later successful turn retires it.
    #[test]
    fn codex_warning_events_never_populate_last_error() {
        let mut st = StreamState::new();
        Flavor::CodexJson.parse_line(r#"{"type":"turn.started"}"#, &mut st);
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.completed","item":{"id":"e1","type":"error","message":"failed to parse hooks config /work/.trae/cli/hooks.json: unknown field SessionStart, expected one of description, version, hooks"}}"#,
            &mut st,
        );
        assert!(st.last_error.is_empty(), "non-fatal warning became a failure: {}", st.last_error);
        assert!(st.warning.contains("failed to parse hooks config"), "{}", st.warning);
        assert!(st.trace.iter().any(|l| l.contains("!! failed to parse hooks config")), "warning stays visible in the trace");
        Flavor::CodexJson.parse_line(
            r#"{"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"Report."}}"#,
            &mut st,
        );
        Flavor::CodexJson.parse_line(
            r#"{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":2}}"#,
            &mut st,
        );
        assert!(st.last_error.is_empty(), "a completed turn stays clean: {}", st.last_error);
        // Session-level `error` events are warnings as well.
        Flavor::CodexJson.parse_line(r#"{"type":"error","message":"stream disconnected, retrying"}"#, &mut st);
        assert!(st.last_error.is_empty(), "session warning became a failure: {}", st.last_error);
        assert!(st.warning.contains("stream disconnected"), "{}", st.warning);
        // A real turn failure is a failure, and a later successful turn retires it.
        Flavor::CodexJson.parse_line(
            r#"{"type":"turn.failed","error":{"message":"exit status 2: make test failed"}}"#,
            &mut st,
        );
        assert_eq!(st.last_error, "exit status 2: make test failed");
        Flavor::CodexJson.parse_line(
            r#"{"type":"turn.completed","usage":{"input_tokens":11,"output_tokens":3}}"#,
            &mut st,
        );
        assert!(st.last_error.is_empty(), "the retried turn completed, so the run is clean: {}", st.last_error);
    }

    #[test]
    fn codex_turn_failed_captures_error_message() {
        let mut st = StreamState::new();
        Flavor::CodexJson.parse_line(
            r#"{"type":"turn.failed","error":{"message":"429 Too Many Requests: retry after 30s"}}"#,
            &mut st,
        );
        assert_eq!(st.last_error, "429 Too Many Requests: retry after 30s");
        assert!(st.trace.iter().any(|l| l.contains("turn failed: 429 Too Many Requests")));
    }

    #[test]
    fn trace_tag_grammar_and_assistant_filter() {
        assert_eq!(trace_tag_and_body("+12s >> hello world"), Some((">>", "hello world")));
        assert_eq!(trace_tag_and_body("+12s | stdout line"), Some(("|", "stdout line")));
        assert_eq!(trace_tag_and_body("+12s"), None);
        assert_eq!(trace_tag_and_body("+12s >>"), None);
        assert!(is_priority_trace_line("+1s >> assistant text"));
        assert!(is_priority_trace_line("+1s !! warning text"));
        assert!(!is_priority_trace_line("+1s | tool stdout"));
        let trace = "+1s >> first\n+2s | tool echo\n+3s <- ok\n+4s -> tool start\n+5s !! warn\n+6s >> second";
        assert_eq!(assistant_trace_text(trace), "first\nsecond");
    }
}
