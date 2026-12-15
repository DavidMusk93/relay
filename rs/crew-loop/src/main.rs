// crew-loop: the business-side agent loop.
// Registers an agent, long-polls the crew mailbox, runs an agent CLI (agy / pi)
// per message, posts the reply back to the group, acks the message.
use std::env;
use std::ffi::{CStr, CString};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::raw::{c_char, c_int};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[repr(C)]
struct MpClient {
    _private: [u8; 0],
}

#[repr(C)]
struct MpMsg {
    id: i64,
    from: *mut c_char,
    kind: *mut c_char,
    body: *mut c_char,
    ts: i64,
    reply_to: i64,
    recipients: *mut c_char,
}

extern "C" {
    fn mp_new(base_url: *const c_char, token: *const c_char) -> *mut MpClient;
    fn mp_free(c: *mut MpClient);
    fn mp_register(
        c: *mut MpClient,
        name: *const c_char,
        caps: *const c_char,
        groups: *const c_char,
        topics: *const c_char,
    ) -> c_int;
    fn mp_send(
        c: *mut MpClient,
        from: *const c_char,
        to: *const c_char,
        body: *const c_char,
        kind: *const c_char,
        reply_to: i64,
    ) -> i64;
    fn mp_poll(
        c: *mut MpClient,
        agent: *const c_char,
        wait_ms: c_int,
        max: c_int,
        out_msgs: *mut *mut MpMsg,
        out_n: *mut c_int,
    ) -> c_int;
    fn mp_ack(c: *mut MpClient, agent: *const c_char, ids: *const i64, n: c_int) -> c_int;
    fn mp_msgs_free(msgs: *mut MpMsg, n: c_int);
    fn mp_last_error(c: *mut MpClient) -> *const c_char;
}

struct Config {
    name: String,
    server: String,
    token: String,
    runner: String, // "agy" | "pi"
    model: String,
    caps: String,
    groups: String,
    topics: String,
    reply_to: String,
    trigger_kinds: String,
    workdir: String,
    session_dir: String,
    system_file: Option<String>,
    preamble: String,
    max_turns: i64,
    idle_exit_secs: u64,
    wait_kickoff_secs: u64,
    wait_ms: i64,
    turn_timeout_secs: u64,
    log_file: Option<String>,
}

struct Logger {
    file: Option<std::fs::File>,
}

impl Logger {
    fn new(path: &Option<String>) -> Self {
        let file = path.as_ref().and_then(|p| {
            if let Some(parent) = Path::new(p).parent() {
                let _ = fs::create_dir_all(parent);
            }
            OpenOptions::new().create(true).append(true).open(p).ok()
        });
        Logger { file }
    }
    fn log(&mut self, msg: &str) {
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let line = format!("[{}] {}", ts, msg);
        eprintln!("{}", line);
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "{}", line);
        }
    }
}

fn usage() -> ! {
    eprintln!(
        "usage: crew-loop --name NAME --server URL [--token T] --runner agy|pi\n\
         \x20   [--model MODEL] [--caps CSV] [--groups CSV] [--topics CSV] [--reply-to TARGET]\n\
         \x20   --workdir DIR [--session-dir DIR] [--system-file FILE] [--preamble TEXT]\n\
         \x20   [--max-turns N] [--idle-exit SEC] [--wait-kickoff SEC] [--wait-ms MS]\n\
         \x20   [--turn-timeout SEC] [--log-file FILE]"
    );
    std::process::exit(2);
}

fn parse_args() -> Config {
    let mut cfg = Config {
        name: String::new(),
        server: String::new(),
        token: env::var("CREW_TOKEN").unwrap_or_default(),
        runner: "pi".into(),
        model: String::new(),
        caps: String::new(),
        groups: String::new(),
        topics: String::new(),
        reply_to: String::new(),
        trigger_kinds: String::from("task,msg,review"),
        workdir: String::from("."),
        session_dir: String::new(),
        system_file: None,
        preamble: String::new(),
        max_turns: 6,
        idle_exit_secs: 180,
        wait_kickoff_secs: 240,
        wait_ms: 15000,
        turn_timeout_secs: 600,
        log_file: None,
    };
    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let k = args[i].as_str();
        let mut next = || {
            i += 1;
            if i >= args.len() {
                usage();
            }
            args[i].clone()
        };
        match k {
            "--name" => cfg.name = next(),
            "--server" => cfg.server = next(),
            "--token" => cfg.token = next(),
            "--runner" => cfg.runner = next(),
            "--model" => cfg.model = next(),
            "--caps" => cfg.caps = next(),
            "--groups" => cfg.groups = next(),
            "--topics" => cfg.topics = next(),
            "--reply-to" => cfg.reply_to = next(),
            "--trigger-kinds" => cfg.trigger_kinds = next(),
            "--workdir" => cfg.workdir = next(),
            "--session-dir" => cfg.session_dir = next(),
            "--system-file" => cfg.system_file = Some(next()),
            "--preamble" => cfg.preamble = next(),
            "--max-turns" => cfg.max_turns = next().parse().unwrap_or(6),
            "--idle-exit" => cfg.idle_exit_secs = next().parse().unwrap_or(180),
            "--wait-kickoff" => cfg.wait_kickoff_secs = next().parse().unwrap_or(240),
            "--wait-ms" => cfg.wait_ms = next().parse().unwrap_or(15000),
            "--turn-timeout" => cfg.turn_timeout_secs = next().parse().unwrap_or(600),
            "--log-file" => cfg.log_file = Some(next()),
            "-h" | "--help" => usage(),
            _ => {
                eprintln!("unknown arg: {}", k);
                usage();
            }
        }
        i += 1;
    }
    if cfg.name.is_empty() || cfg.server.is_empty() {
        usage();
    }
    if cfg.reply_to.is_empty() {
        cfg.reply_to = format!("#{}", if cfg.groups.is_empty() { "general".to_string() } else { cfg.groups.split(',').next().unwrap_or("general").trim().to_string() });
    }
    if cfg.workdir == "." {
        cfg.workdir = format!("/root/crew/.tmp/agents/{}", cfg.name);
    }
    if cfg.session_dir.is_empty() {
        cfg.session_dir = format!("/root/crew/.tmp/sessions/{}", cfg.name);
    }
    if let Some(p) = &cfg.system_file {
        if let Ok(s) = fs::read_to_string(p) {
            cfg.preamble = format!("{}\n{}", cfg.preamble, s);
        }
    }
    cfg
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', " ")).unwrap()
}

fn last_err(c: *mut MpClient) -> String {
    unsafe {
        let p = mp_last_error(c);
        if p.is_null() {
            return String::new();
        }
        CStr::from_ptr(p).to_string_lossy().to_string()
    }
}

fn retry_send(c: *mut MpClient, from: &str, to: &str, body: &str, kind: &str, reply_to: i64, log: &mut Logger) -> Option<i64> {
    let cfrom = cstr(from);
    let cto = cstr(to);
    let cbody = cstr(body);
    let ckind = cstr(kind);
    for attempt in 1..=10 {
        let id = unsafe { mp_send(c, cfrom.as_ptr(), cto.as_ptr(), cbody.as_ptr(), ckind.as_ptr(), reply_to) };
        if id > 0 {
            return Some(id);
        }
        log.log(&format!("send failed (attempt {}): {}", attempt, last_err(c)));
        thread::sleep(Duration::from_millis(500));
    }
    None
}

fn retry_ack(c: *mut MpClient, name: &str, id: i64, log: &mut Logger) -> bool {
    let cname = cstr(name);
    for attempt in 1..=10 {
        let rc = unsafe { mp_ack(c, cname.as_ptr(), &id as *const i64, 1) };
        if rc == 0 {
            return true;
        }
        log.log(&format!("ack {} failed (attempt {}): {}", id, attempt, last_err(c)));
        thread::sleep(Duration::from_millis(400));
    }
    false
}

struct RunResult {
    output: String,
    stderr_tail: String,
    succeeded: bool,
}

fn run_cli(cfg: &Config, prompt: &str, log: &mut Logger) -> RunResult {
    let mut cmd = if cfg.runner == "agy" {
        let mut c = Command::new("agy");
        c.arg("--dangerously-skip-permissions");
        if !cfg.model.is_empty() {
            c.arg("--model").arg(&cfg.model);
        }
        c.arg("-c").arg("-p").arg(prompt);
        c
    } else {
        let mut c = Command::new("pi");
        c.arg("-p");
        if !cfg.model.is_empty() {
            c.arg("--model").arg(&cfg.model);
        }
        c.arg("--session-id").arg(format!("crew-{}", cfg.name));
        c.arg("--session-dir").arg(&cfg.session_dir);
        c.arg("--approve");
        if !cfg.preamble.is_empty() {
            c.arg("--append-system-prompt").arg(&cfg.preamble);
        }
        c.arg("--").arg(prompt);
        c
    };
    cmd.current_dir(&cfg.workdir)
        .env("CREW_NAME", &cfg.name)
        .env("CREW_SERVER", &cfg.server)
        .env("CREW_TOKEN", &cfg.token)
        .env("CREW_GROUP", &cfg.groups)
        .env("CREW_WORKDIR", &cfg.workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return RunResult { output: String::new(), stderr_tail: format!("spawn failed: {}", e), succeeded: false };
        }
    };
    let mut out_pipe = child.stdout.take().unwrap();
    let mut err_pipe = child.stderr.take().unwrap();
    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.read_to_end(&mut buf);
        buf
    });
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut r = BufReader::new(err_pipe);
        let mut line = String::new();
        while r.read_line(&mut line).unwrap_or(0) > 0 {
            if buf.len() < 16 * 1024 {
                buf.extend_from_slice(line.as_bytes());
            }
            line.clear();
        }
        buf
    });
    let start = Instant::now();
    let timeout = Duration::from_secs(cfg.turn_timeout_secs);
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if start.elapsed() > timeout {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(250));
            }
            Err(e) => {
                log.log(&format!("wait error: {}", e));
                let _ = child.kill();
                break None;
            }
        }
    };
    let out = out_thread.join().unwrap_or_default();
    let err = err_thread.join().unwrap_or_default();
    let output = String::from_utf8_lossy(&out).trim().to_string();
    let stderr_tail: String = String::from_utf8_lossy(&err).lines().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    let succeeded = !timed_out && status.map(|s| s.success()).unwrap_or(false);
    if !succeeded {
        log.log(&format!("cli failed: timed_out={} status={:?} stderr_tail={}", timed_out, status, stderr_tail));
    }
    RunResult { output, stderr_tail, succeeded }
}

fn main() {
    let cfg = parse_args();
    let mut log = Logger::new(&cfg.log_file);
    let _ = fs::create_dir_all(&cfg.workdir);
    let _ = fs::create_dir_all(&cfg.session_dir);
    log.log(&format!("start: name={} runner={} model={} server={} workdir={}", cfg.name, cfg.runner, cfg.model, cfg.server, cfg.workdir));

    let cserver = cstr(&cfg.server);
    let ctoken = cstr(&cfg.token);
    let c = unsafe { mp_new(cserver.as_ptr(), ctoken.as_ptr()) };
    if c.is_null() {
        eprintln!("mp_new failed");
        std::process::exit(1);
    }
    let cname = cstr(&cfg.name);
    let ccaps = cstr(&cfg.caps);
    let cgroups = cstr(&cfg.groups);
    let ctopics = cstr(&cfg.topics);
    let mut registered = false;
    for attempt in 1..=30 {
        let rc = unsafe { mp_register(c, cname.as_ptr(), ccaps.as_ptr(), cgroups.as_ptr(), ctopics.as_ptr()) };
        if rc == 0 {
            registered = true;
            break;
        }
        log.log(&format!("register attempt {} failed: {}", attempt, last_err(c)));
        thread::sleep(Duration::from_millis(1000));
    }
    if !registered {
        log.log("could not register; giving up");
        unsafe { mp_free(c) };
        std::process::exit(1);
    }
    log.log("registered; waiting for tasks");

    let mut turns: i64 = 0;
    let mut last_activity = Instant::now();
    let mut first_started: Option<Instant> = None;
    loop {
        if turns >= cfg.max_turns {
            log.log(&format!("reached max turns ({})", cfg.max_turns));
            break;
        }
        if let Some(fs) = first_started {
            if turns > 0 && last_activity.elapsed() > Duration::from_secs(cfg.idle_exit_secs) {
                log.log(&format!("idle for {}s; exiting", cfg.idle_exit_secs));
                break;
            }
            if turns == 0 && fs.elapsed() > Duration::from_secs(cfg.wait_kickoff_secs) {
                log.log(&format!("no kickoff message after {}s; exiting", cfg.wait_kickoff_secs));
                break;
            }
        } else {
            first_started = Some(Instant::now());
        }
        let mut msgs: *mut MpMsg = std::ptr::null_mut();
        let mut n: c_int = 0;
        let rc = unsafe { mp_poll(c, cname.as_ptr(), cfg.wait_ms as c_int, 1, &mut msgs, &mut n) };
        if rc != 0 {
            log.log(&format!("poll failed: {}", last_err(c)));
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        if n <= 0 || msgs.is_null() {
            continue;
        }
        // Copy message fields out, then free the C array.
        let (id, from, kind, body, reply_to) = unsafe {
            let m = &*msgs;
            let from = CStr::from_ptr(m.from).to_string_lossy().to_string();
            let kind = CStr::from_ptr(m.kind).to_string_lossy().to_string();
            let body = CStr::from_ptr(m.body).to_string_lossy().to_string();
            let id = m.id;
            let reply_to = m.reply_to;
            mp_msgs_free(msgs, n);
            (id, from, kind, body, reply_to)
        };
        log.log(&format!("message #{} from={} kind={} reply_to={} bytes={}", id, from, kind, reply_to, body.len()));

        if !cfg.trigger_kinds.split(',').any(|k| k.trim() == kind.trim()) {
            log.log(&format!("skip message #{} (kind {} not in trigger kinds {})", id, kind, cfg.trigger_kinds));
            if !retry_ack(c, &cfg.name, id, &mut log) {
                thread::sleep(Duration::from_secs(1));
            }
            continue;
        }
        let prompt = format!(
            "[crew mailbox message #{} from {} · kind {}]\n{}\n\n---\nReply with your concrete result/status; your reply will be posted to {}. Shared workdir: {}. You are agent '{}' in group '{}'.",
            id, from, kind, body, cfg.reply_to, cfg.workdir, cfg.name, cfg.groups
        );
        let turn_start = Instant::now();
        let result = run_cli(&cfg, &prompt, &mut log);
        log.log(&format!("turn {} finished in {}s succeeded={} out_bytes={}", turns + 1, turn_start.elapsed().as_secs(), result.succeeded, result.output.len()));

        let mut reply = if result.output.trim().is_empty() {
            format!("(agent {} produced no output; succeeded={})", cfg.name, result.succeeded)
        } else {
            result.output.trim().to_string()
        };
        if reply.len() > 12000 {
            reply.truncate(12000);
            reply.push_str("\n...[truncated by crew-loop]");
        }
        let posted = retry_send(c, &cfg.name, &cfg.reply_to, &reply, "report", id, &mut log);
        match posted {
            Some(rid) => {
                log.log(&format!("posted report #{} replying to #{}", rid, id));
                retry_ack(c, &cfg.name, id, &mut log);
                turns += 1;
                last_activity = Instant::now();
            }
            None => {
                log.log("could not post report; leaving message unacked for retry");
                thread::sleep(Duration::from_secs(2));
            }
        }
    }
    log.log(&format!("done: turns={}", turns));
    unsafe { mp_free(c) };
}
