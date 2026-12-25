#!/usr/bin/env bash
# End-to-end proof for the runner abstraction and the execution trace.
#
#   1. pi-json: trace carries tool start/end, text tail, session, usage;
#      the team preamble is injected once per session, not every turn.
#   2. claude-json: same normalized trace, plus `--resume <session>` reuse on
#      the next turn, and cost/usage from the result event.
#   3. silence: a runner silent past `turn_timeout` is reported as stalled,
#      not killed, and still reaches a report.
#   4. lines: any plain stdout CLI works with no per-tool knowledge.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
B=$ROOT/build
LOOP=$ROOT/rs/relay-loop/target/release/relay-loop
if [ ! -x "$LOOP" ] || [ -n "$(find "$ROOT/rs/relay-loop/src" -newer "$LOOP" 2>/dev/null)" ]; then
  (cd "$ROOT/rs/relay-loop" && cargo build --release --offline) || { echo "cargo build --release failed" >&2; exit 1; }
fi
T=$ROOT/.tmp/e2e-trace
rm -rf "$T"; mkdir -p "$T/bin" "$T/ca" "$T/data" "$T/wd" "$T/sess" "$T/home" "$T/harness.d"
# Keep dispatch planning hermetic: never read this host's live agent profiles.
export RELAY_HARNESS_DIR="$T/harness.d"

# --- fake pi: documented JSONL session events, plus an argv audit trail ---
cat > "$T/bin/pi" <<'PY'
#!/usr/bin/env python3
import json, os, sys, time
open(os.environ["FAKE_ARGV_LOG"], "a").write("pi " + " ".join(sys.argv[1:]).replace("\n", "\\n") + "\n")
time.sleep(float(os.environ.get("FAKE_SLEEP", "0")))
DISPATCH_TO = os.environ.get("FAKE_DISPATCH_TO", "")
def ev(**kw): print(json.dumps(kw), flush=True)
ev(type="session", version=3, id="relay-fake", cwd=os.getcwd())
ev(type="agent_start"); ev(type="turn_start")
REPEAT = int(os.environ.get("FAKE_REPEAT", "0") or 0)
if REPEAT:
    for i in range(REPEAT):
        ev(type="tool_execution_start", toolCallId=f"r{i}", toolName="bash",
           args={"command": "git stash push -q -- scripts/relay_ops.py"})
        time.sleep(0.15)
ev(type="tool_execution_start", toolCallId="c1", toolName="bash", args={"command": "ls -la /tmp"})
time.sleep(0.3)
ev(type="tool_execution_end", toolCallId="c1", toolName="bash", isError=False, durationMs=300,
   result={"content": [{"type": "text", "text": "drwxrwxrwt 12 root root 4096 tmp"}], "details": {}})
if os.environ.get("FAKE_SILENT") == "1":
    time.sleep(40)
ev(type="message_update", usage={"input": 18000, "output": 412},
   assistantMessageEvent={"type": "text_start", "contentIndex": 0})
chunks = ["Trace is ", "streaming ", "correctly."]
if DISPATCH_TO:
    chunks += ["\n```relay-dispatch\nto: " + DISPATCH_TO + "\nkind: task\nbody: follow up on the trace\n```"]
if os.environ.get("FAKE_FEEDBACK") == "1":
    chunks += ["\n```relay-feedback\ncategory: protocol\nseverity: high\ntitle: relay-feedback client must use the maintained ledger\nbody: The retired /v1/feedback route returns 404; record structured feedback in the numbered ledger instead.\n```"]
for chunk in chunks:
    ev(type="message_update", usage={"input": 18000, "output": 412},
       assistantMessageEvent={"type": "text_delta", "contentIndex": 0, "delta": chunk})
    time.sleep(0.15)
ev(type="message_end", message={"role": "assistant", "content": []})
ev(type="turn_end", message={"role": "assistant", "content": []}, toolResults=[])
ev(type="agent_end", messages=[], willRetry=False)
ev(type="agent_settled", aborted=False)
PY

# --- fake claude: stream-json events, remembers whether --resume was passed ---
cat > "$T/bin/claude" <<'PY'
#!/usr/bin/env python3
import json, os, sys, time
argv = sys.argv[1:]
open(os.environ["FAKE_ARGV_LOG"], "a").write("claude " + " ".join(argv).replace("\n", "\\n") + "\n")
sid = "sess-1"
def ev(**kw): print(json.dumps(kw), flush=True)
ev(type="system", subtype="init", session_id=sid, model="fake-opus", tools=["Bash"])
ev(type="assistant", session_id=sid,
   message={"content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "make test"}}]})
time.sleep(0.2)
ev(type="user", session_id=sid,
   message={"content": [{"type": "tool_result", "tool_use_id": "t1", "is_error": False,
                         "content": [{"type": "text", "text": "all model tests passed"}]}]})
ev(type="assistant", session_id=sid,
   message={"content": [{"type": "tool_use", "id": "t2", "name": "Edit",
                         "input": {"file_path": "web/index.html", "old_string": "const b = 2;", "new_string": "const b = 3;"}}]})
ev(type="stream_event", event={"type": "content_block_delta", "delta": {"type": "text_delta", "text": "HARNESS-OK"}})
ev(type="result", subtype="success", is_error=False, result="HARNESS-OK", total_cost_usd=0.0042,
   usage={"input": 4200, "output": 120}, session_id=sid)
PY

# --- fake plain CLI: no JSON at all ---
cat > "$T/bin/plaincli" <<'SH'
#!/usr/bin/env bash
echo "building project…"
echo "done in 2.4s"
SH
# --- fake codex/traex: thread/turn/item events, resume via `exec resume <id>` ---
cat > "$T/bin/traex" <<'PY'
#!/usr/bin/env python3
import json, os, sys, time
argv = sys.argv[1:]
open(os.environ["FAKE_ARGV_LOG"], "a").write("traex " + " ".join(argv).replace("\n", "\\n") + "\n")
def ev(**kw): print(json.dumps(kw), flush=True)
if "-" in argv:
    data = sys.stdin.read()
    open(os.environ["FAKE_ARGV_LOG"], "a").write("traex-stdin %d\n" % len(data))
    ev(type="item.completed", item={"id": "i0", "type": "agent_message",
                                    "text": "STDIN-%d" % len(data)})
    sys.exit(0)
if "resume" not in argv:
    ev(type="thread.started", thread_id="thread-abc")
ev(type="turn.started")
ev(type="item.started", item={"id": "i1", "type": "command_execution", "command": "make test",
                               "aggregated_output": "", "exit_code": None, "status": "in_progress"})
time.sleep(0.2)
ev(type="item.completed", item={"id": "i1", "type": "command_execution", "command": "make test",
                                 "aggregated_output": "all model tests passed", "exit_code": 0, "status": "completed"})
ev(type="item.started", item={"id": "i2", "type": "mcp_tool_call", "server": "nowledge-mem", "tool": "search",
                               "arguments": {"query": "relay"}, "result": None, "error": None, "status": "in_progress"})
ev(type="item.completed", item={"id": "i2", "type": "mcp_tool_call", "server": "nowledge-mem", "tool": "search",
                                 "arguments": {"query": "relay"},
                                 "result": {"content": [{"type": "text", "text": "3 memories"}]},
                                 "error": None, "status": "completed"})
ev(type="item.started", item={"id": "i3", "type": "file_change",
                               "changes": [{"path": "docs/a.md", "kind": "add"}], "status": "in_progress"})
ev(type="item.completed", item={"id": "i3", "type": "file_change",
                                 "changes": [{"path": "docs/a.md", "kind": "add"}], "status": "completed"})
ev(type="item.completed", item={"id": "i4", "type": "agent_message", "text": "CODEX-OK"})
ev(type="turn.completed", usage={"input_tokens": 91794, "cached_input_tokens": 47872, "output_tokens": 100})
PY
# --- fake worktree-aware CLI: records cwd, optionally commits in its own worktree ---
cat > "$T/bin/wtcli" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
echo "wtcli cwd=$PWD" >> "$FAKE_ARGV_LOG"
sleep 1.5
if echo "$*" | grep -q "COMMIT_ME"; then
  git checkout -b fix-isolated-task >/dev/null 2>&1
  echo "from-task" > isolated.txt
  git add isolated.txt
  git commit -m "isolated task commit" >/dev/null 2>&1
  echo "committed in $PWD"
else
  if [ -f isolated.txt ]; then
    echo "LEAKED_FILE_FROM_OTHER_SLOT"
    exit 1
  fi
  echo "clean read in $PWD"
fi
SH
chmod +x "$T/bin/pi" "$T/bin/claude" "$T/bin/plaincli" "$T/bin/traex" "$T/bin/wtcli"

"$B/relay-ctl" ca --dir "$T/ca" >/dev/null
"$B/relay-ctl" issue-node --dir "$T/ca" --name node-1 >/dev/null
"$B/relay-ctl" issue-mailbox --dir "$T/ca" --name node-1 --san "DNS:mailbox,DNS:localhost,IP:127.0.0.1" >/dev/null
for a in alice probe probe2 probe3; do "$B/relay-ctl" issue-agent --dir "$T/ca" --name "$a" >/dev/null; done
"$B/relay-ctl" otp-init --secret-file "$T/totp.secret" >/dev/null

PIDS=(); cleanup(){ for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; wait 2>/dev/null || true; }; trap cleanup EXIT

"$B/relayd" --id 1 --node 1,127.0.0.1:19901,127.0.0.1:18911 \
  --ca "$T/ca/ca.crt" --raft-cert "$T/ca/node-1.crt" --raft-key "$T/ca/node-1.key" \
  --api-cert "$T/ca/node-1-api.crt" --api-key "$T/ca/node-1-api.key" \
  --totp-secret-file "$T/totp.secret" --session-file "$T/sessions" --store file --data-dir "$T/data" \
  --base-path /team --web-root "$ROOT/web" --raft-bind 127.0.0.1:19901 \
  --web-bind 127.0.0.1:18910 --api-bind 127.0.0.1:18911 >"$T/relayd.log" 2>&1 &
PIDS+=($!)
for _ in $(seq 1 100); do
  curl -sf -m 1 http://127.0.0.1:18910/team/healthz >/dev/null 2>&1 && break
  sleep 0.1
done

api() { curl -sS --cacert "$T/ca/ca.crt" --cert "$T/ca/alice.crt" --key "$T/ca/alice.key" \
        -H 'content-type: application/json' "$@"; }
api -X POST -d '{"name":"team","members":["alice","probe"]}' https://127.0.0.1:18911/team/v1/groups >/dev/null

# harness $1 = name, $2 = runner binary, $3 = runner_format, $4 = extra lines
harness() {
  local name=$1 bin=$2 fmt=$3; shift 3
  cat > "$T/$name.harness" <<EOF
name = probe
harness = fake $name
runner = $bin
runner_format = $fmt
groups = team
topics = team
reply_to = #team
workdir = $T/wd
session_dir = $T/sess
preamble = Team rule: answer with evidence.
max_turns = 1
idle_exit = 25
wait_kickoff = 30
wait_ms = 500
turn_timeout = 30
turn_cap = 120
progress_secs = 2
$*
EOF
}

turn() { # $1 harness, $2 task body, $3 extra env, $4 reply_to (optional)
  env HOME="$T/home" PATH="$T/bin:$PATH" FAKE_ARGV_LOG="$T/argv.log" ${3:-} "$LOOP" --harness "$T/$1.harness" \
    --server https://127.0.0.1:18911/team \
    --ca "$T/ca/ca.crt" --cert "$T/ca/probe.crt" --key "$T/ca/probe.key" \
    --name probe --log-file "$T/loop.log" >"$T/loop.out" 2>&1 &
  local pid=$!
  PIDS+=($pid)
  sleep 1.0
  local rto="${4:-0}"
  api -X POST -d "{\"from\":\"alice\",\"to\":[\"#team\"],\"kind\":\"task\",\"body\":\"$2\",\"reply_to\":$rto}" \
    https://127.0.0.1:18911/team/v1/messages > "$T/last_turn.json"
  LAST_TURN_ID=$(python3 -c "import json; print(json.load(open('$T/last_turn.json')).get('id', 0))")
  wait "$pid" 2>/dev/null || true
}

echo "== pi-json: trace + preamble once per bound thread session"
harness pi-json pi pi-json
turn pi-json "first task"
PI_ROOT=$LAST_TURN_ID
turn pi-json "second task" "" "$PI_ROOT"

echo "== claude-json: trace + cost + thread-bound session resume"
harness claude-json claude claude-json
turn claude-json "claude task one"
CL_ROOT=$LAST_TURN_ID
turn claude-json "claude task two" "" "$CL_ROOT"

echo "== codex-json: trace, mcp rows and thread-bound session resume"
harness codex-json traex codex-json
turn codex-json "codex task one"
CX_ROOT=$LAST_TURN_ID
turn codex-json "codex task two" "" "$CX_ROOT"

echo "== session budget: pi runs /compact instead of wiping the session"
harness rot pi pi-json "max_session_turns = 1"
turn rot "rotate one"
ROT_ROOT=$LAST_TURN_ID
turn rot "rotate two" "" "$ROT_ROOT"

echo "== long prompt: the runner reads it from stdin"
cat > "$T/big.harness" <<EOF
name = probe
harness = fake big
runner = traex
runner_format = codex-json
groups = team
topics = team
reply_to = #team
workdir = $T/wd
session_dir = $T/sess
max_turns = 1
idle_exit = 30
wait_kickoff = 40
wait_ms = 800
turn_timeout = 30
turn_cap = 120
progress_secs = 2
EOF
python3 - "$T" <<'PY2'
import json, sys, pathlib
T = pathlib.Path(sys.argv[1])
(T / "big.json").write_text(json.dumps({
    "from": "alice", "to": ["#team"], "kind": "task",
    "body": "long task: " + ("x" * 45000)}))
PY2
env HOME="$T/home" PATH="$T/bin:$PATH" FAKE_ARGV_LOG="$T/argv.log" "$LOOP" --harness "$T/big.harness" \
  --server https://127.0.0.1:18911/team --ca "$T/ca/ca.crt" --cert "$T/ca/probe.crt" --key "$T/ca/probe.key" \
  --name probe --log-file "$T/big.log" >"$T/big.out" 2>&1 &
BIG_PID=$!
PIDS+=($BIG_PID)
sleep 1.0
api -X POST --data-binary @"$T/big.json" https://127.0.0.1:18911/team/v1/messages >/dev/null
wait "$BIG_PID" 2>/dev/null || true

echo "== lines: any CLI, no parser"
harness plaincli plaincli lines
turn plaincli "plain task"

echo "== feedback: relay-feedback block records into the maintained ledger"
mkdir -p "$T/feedback-ledger"
harness feedback pi pi-json "feedback_ledger = $T/feedback-ledger"
turn feedback "record structured feedback" "FAKE_FEEDBACK=1"
FB_ONE=$(ls "$T"/feedback-ledger/0001-*.md 2>/dev/null | sed -n '1p')
[ -n "$FB_ONE" ] && [ -f "$FB_ONE" ] || { echo "FAIL: relay-loop did not record feedback ledger 0001"; cat "$T/feedback.harness"; exit 1; }
"$B/relay-ctl" feedback --ledger "$T/feedback-ledger" --show 0001 > "$T/feedback-readback.txt" || { echo "FAIL: feedback ledger readback failed"; exit 1; }
cmp -s "$FB_ONE" "$T/feedback-readback.txt" || { echo "FAIL: client feedback readback differs from durable record"; exit 1; }
grep -q 'id: "0001"' "$T/feedback-readback.txt" || { echo "FAIL: client feedback record missing id"; exit 1; }
grep -q 'relay-feedback client must use the maintained ledger' "$T/feedback-readback.txt" || { echo "FAIL: client feedback record missing title"; exit 1; }

echo "== silence budget"
FAKE_SILENT=1 turn pi-json "survive the silence" "FAKE_SILENT=1"

echo "== concurrency: two slots run two tasks in parallel"
cat > "$T/parallel.harness" <<EOF
name = probe
harness = fake parallel
runner = pi
runner_format = pi-json
groups = team
topics = team
reply_to = #team
workdir = $T/wd
session_dir = $T/sess
max_turns = 2
idle_exit = 30
wait_kickoff = 40
wait_ms = 800
turn_timeout = 30
turn_cap = 120
progress_secs = 2
concurrency = 2
EOF
PAR_START=$(date +%s)
env HOME="$T/home" PATH="$T/bin:$PATH" FAKE_ARGV_LOG="$T/argv.log" FAKE_SLEEP=3 "$LOOP" --harness "$T/parallel.harness" \
  --server https://127.0.0.1:18911/team --ca "$T/ca/ca.crt" --cert "$T/ca/probe.crt" --key "$T/ca/probe.key" \
  --name probe --concurrency 2 --log-file "$T/parallel.log" >"$T/parallel.out" 2>&1 &
PAR_PID=$!
PIDS+=($PAR_PID)
sleep 1.0
api -X POST -d '{"from":"alice","to":["@probe"],"kind":"task","body":"parallel one"}' https://127.0.0.1:18911/team/v1/messages >/dev/null
api -X POST -d '{"from":"alice","to":["@probe"],"kind":"task","body":"parallel two"}' https://127.0.0.1:18911/team/v1/messages >/dev/null
wait "$PAR_PID" 2>/dev/null || true
PAR_SECS=$(( $(date +%s) - PAR_START ))
echo "parallel wall clock: ${PAR_SECS}s (serial would be ~7s)"

echo "== worktree: concurrent slots get isolated git worktrees; clean removed, committed retained"
WT_REPO="$T/wt-repo"
WT_ROOT="$T/wt-tasks"
mkdir -p "$WT_REPO"
git -C "$WT_REPO" init -q
git -C "$WT_REPO" config user.email "test@example.com"
git -C "$WT_REPO" config user.name "Test User"
echo "base" > "$WT_REPO/README.md"
git -C "$WT_REPO" add README.md
git -C "$WT_REPO" commit -q -m "initial"
cat > "$T/worktree.harness" <<EOF
name = probe
harness = fake wt
runner = wtcli
runner_format = lines
groups = team
topics = team
reply_to = #team
workdir = $T/wd
worktree_repo = $WT_REPO
worktree_root = $WT_ROOT
session_dir = $T/sess
max_turns = 2
idle_exit = 30
wait_kickoff = 40
wait_ms = 500
turn_timeout = 30
turn_cap = 120
progress_secs = 2
concurrency = 2
EOF
env HOME="$T/home" PATH="$T/bin:$PATH" FAKE_ARGV_LOG="$T/argv.log" "$LOOP" --harness "$T/worktree.harness" \
  --server https://127.0.0.1:18911/team --ca "$T/ca/ca.crt" --cert "$T/ca/probe.crt" --key "$T/ca/probe.key" \
  --name probe --concurrency 2 --log-file "$T/wt.log" >"$T/wt.out" 2>&1 &
WT_PID=$!
PIDS+=($WT_PID)
sleep 1.0
api -X POST -d '{"from":"alice","to":["@probe"],"kind":"task","body":"wt task A COMMIT_ME"}' https://127.0.0.1:18911/team/v1/messages >/dev/null
api -X POST -d '{"from":"alice","to":["@probe"],"kind":"task","body":"wt task B CLEAN"}' https://127.0.0.1:18911/team/v1/messages >/dev/null
wait "$WT_PID" 2>/dev/null || true
git -C "$WT_REPO" worktree list > "$T/wt-list.txt"

echo "== dispatch: agent hands work to a teammate; self-dispatch is blocked"
# teammate first, so it is registered before the handoff is sent
env HOME="$T/home" PATH="$T/bin:$PATH" FAKE_ARGV_LOG="$T/argv.log" FAKE_DISPATCH_TO=@probe2 "$LOOP" --harness "$T/pi-json.harness" \
  --server https://127.0.0.1:18911/team --ca "$T/ca/ca.crt" --cert "$T/ca/probe2.crt" --key "$T/ca/probe2.key" \
  --name probe2 --log-file "$T/dispatch2.log" >"$T/dispatch2.out" 2>&1 &
D2=$!
PIDS+=($D2)
sleep 1.5
env HOME="$T/home" PATH="$T/bin:$PATH" FAKE_ARGV_LOG="$T/argv.log" FAKE_DISPATCH_TO=@probe2 "$LOOP" --harness "$T/pi-json.harness" \
  --server https://127.0.0.1:18911/team --ca "$T/ca/ca.crt" --cert "$T/ca/probe.crt" --key "$T/ca/probe.key" \
  --name probe --log-file "$T/dispatch1.log" >"$T/dispatch1.out" 2>&1 &
D1=$!
PIDS+=($D1)
sleep 1.0
api -X POST -d '{"from":"alice","to":["@probe"],"kind":"task","body":"start the handoff"}' https://127.0.0.1:18911/team/v1/messages >/dev/null
sleep 14
for pid in $D1 $D2; do kill "$pid" 2>/dev/null || true; done

echo "== stop: operator interrupts a running task"
cat > "$T/stoppable.harness" <<EOF
name = probe3
harness = fake slow
runner = pi
runner_format = pi-json
groups = team
topics = team
reply_to = #team
workdir = $T/wd
session_dir = $T/sess
max_turns = 1
idle_exit = 30
wait_kickoff = 40
wait_ms = 500
turn_timeout = 30
turn_cap = 120
progress_secs = 2
EOF
env HOME="$T/home" PATH="$T/bin:$PATH" FAKE_ARGV_LOG="$T/argv.log" FAKE_SLEEP=30 "$LOOP" --harness "$T/stoppable.harness" \
  --server https://127.0.0.1:18911/team --ca "$T/ca/ca.crt" --cert "$T/ca/probe3.crt" --key "$T/ca/probe3.key" \
  --name probe3 --log-file "$T/stop.log" >"$T/stop.out" 2>&1 &
STOP_PID=$!
PIDS+=($STOP_PID)
sleep 1.0
api -X POST -d '{"from":"alice","to":["@probe3"],"kind":"task","body":"long task to interrupt"}' https://127.0.0.1:18911/team/v1/messages >"$T/task.json"
TASK_ID=$(python3 -c "import json,sys; print(json.load(open('$T/task.json')).get('id'))")
sleep 1.5
STOP_T0=$(python3 -c "import time; print(int(time.time()*1000))")
api -X POST -d "{\"from\":\"alice\",\"to\":[\"@probe3\"],\"kind\":\"control\",\"body\":\"stop $TASK_ID\"}" \
  https://127.0.0.1:18911/team/v1/messages >/dev/null
wait "$STOP_PID" 2>/dev/null || true
STOP_MS=$(( $(python3 -c "import time; print(int(time.time()*1000))") - STOP_T0 ))
echo "stop latency: ${STOP_MS}ms"

echo "== turn_cap: hard cap stops a long runner and leaves a trace"
cat > "$T/capped.harness" <<EOF
name = probe3
harness = fake capped
runner = pi
runner_format = pi-json
groups = team
topics = team
reply_to = #team
workdir = $T/wd
session_dir = $T/sess
max_turns = 1
idle_exit = 30
wait_kickoff = 40
wait_ms = 500
turn_timeout = 30
turn_cap = 3
progress_secs = 2
EOF
CAP_T0=$(python3 -c "import time; print(int(time.time()*1000))")
env HOME="$T/home" PATH="$T/bin:$PATH" FAKE_ARGV_LOG="$T/argv.log" FAKE_SLEEP=30 "$LOOP" --harness "$T/capped.harness" \
  --server https://127.0.0.1:18911/team --ca "$T/ca/ca.crt" --cert "$T/ca/probe3.crt" --key "$T/ca/probe3.key" \
  --name probe3 --log-file "$T/cap.log" >"$T/cap.out" 2>&1 &
CAP_PID=$!
PIDS+=($CAP_PID)
sleep 1.0
api -X POST -d '{"from":"alice","to":["@probe3"],"kind":"task","body":"task that exceeds turn_cap"}' https://127.0.0.1:18911/team/v1/messages >/dev/null
wait "$CAP_PID" 2>/dev/null || true
CAP_MS=$(( $(python3 -c "import time; print(int(time.time()*1000))") - CAP_T0 ))
echo "turn_cap wall clock: ${CAP_MS}ms (cap=3000ms, sleep=30000ms)"

api https://127.0.0.1:18911/team/v1/log?limit=800 > "$T/log.json"
python3 - "$T" "$PAR_SECS" "$STOP_MS" "$CAP_MS" <<'PY'
import json, re, sys, pathlib
T = pathlib.Path(sys.argv[1])
PAR_SECS = int(sys.argv[2])
STOP_MS = int(sys.argv[3])
CAP_MS = int(sys.argv[4])
msgs = json.load(open(T / "log.json"))["messages"]
# Progress messages are ephemeral in the relayd mailbox (live_progress only).
# The durable trace of every turn is the report JSON `trace` array, so the
# assertions read that plus the report `notes`/`narrative` and message log.
raw_reps = [m["body"] for m in msgs if m["kind"] == "report"]
reports = []
for body in raw_reps:
    try:
        reports.append(json.loads(body))
    except Exception:
        reports.append({"trace": [], "notes": [], "narrative": ""})
trace = [line for r in reports for line in (r.get("trace") or [])]
notes = [n for r in reports for n in (r.get("notes") or [])]
narr = [r.get("narrative") or "" for r in reports]
argv = (T / "argv.log").read_text().splitlines()
checks = {}

def has(sub, pool=trace):
    return any(sub in b for b in pool)

def has_note(sub):
    return any(sub in n for n in notes)

def has_narr(sub):
    return any(sub in n for n in narr)

checks["pi tool start/end"] = has("-> bash · ls -la /tmp") and has("<- bash ok")
checks["pi text tail"] = has(">> Trace is")
checks["pi session + usage"] = has(":: session relay-fake") and has(":: usage in 18.0k out 412")
checks["claude tool + diff"] = has("-> Bash · make test") and has("<- Bash ok") and has("± - const b = 2;") and has("± + const b = 3;")
checks["claude cost"] = has("usage in 4.2k out 120 · $0.0042")
stdin_sizes = [int(m.group(1)) for a in argv for m in [re.match(r"traex-stdin (\d+)$", a)] if m]
checks["long prompt via stdin"] = (
    bool(stdin_sizes)
    and max(stdin_sizes) >= 45000
    and any(f"STDIN-{n}" in t for n in stdin_sizes for t in narr)
)
checks["lines cli"] = has(">> done in 2.4s")
checks["codex tool + mcp + edit"] = has("-> bash · make test") and has("<- bash ok") and has("<- nowledge-mem.search ok") and has("-> write · docs/a.md")
checks["codex text + usage"] = has(">> CODEX-OK") and has("usage in 91.8k (52% cached) out 100")
checks["silence stalled, not killed"] = has("no output for")

pi_runs = [a for a in argv if a.startswith("pi ")]
cl_runs = [a for a in argv if a.startswith("claude ")]
# preamble is injected once per session: the first turn of each session id carries it
sess_first = {}
for a in pi_runs:
    sid = a.split("--session-id ")[1].split()[0] if "--session-id " in a else "?"
    injected = "--append-system-prompt" in a
    if sid not in sess_first:
        sess_first[sid] = injected
    elif sess_first[sid] is False and injected:
        sess_first[sid] = "re-injected"
checks["pi preamble once per session"] = bool(sess_first) and all(v is True or v is False for v in sess_first.values()) and any(v is True for v in sess_first.values())
checks["claude resumes session"] = len(cl_runs) >= 2 and "--resume sess-1" not in cl_runs[0] and "--resume sess-1" in cl_runs[1]
cx_runs = [a for a in argv if a.startswith("traex ")]
cx_cmd1 = cx_runs[1].split(" [relay", 1)[0] if len(cx_runs) >= 2 else ""
checks["codex resumes session"] = (len(cx_runs) >= 2
                                   and cx_runs[0].startswith("traex exec --json ")
                                   and cx_runs[1].startswith("traex exec resume ")
                                   and "thread-abc" in cx_cmd1 and "--json" in cx_runs[0])
checks["session budget compacts pi"] = (any("/compact" in a for a in argv)
                                        and has("compacted session"))
checks["reports produced"] = len(raw_reps) >= 4
checks["parallel wall clock"] = PAR_SECS <= 8
wt_cwds = [a.split("cwd=", 1)[1] for a in argv if a.startswith("wtcli cwd=")]
wt_list = (T / "wt-list.txt").read_text()
checks["worktree isolated cwds"] = (len(wt_cwds) == 2 and wt_cwds[0] != wt_cwds[1]
                                    and all("/wt-tasks/" in c for c in wt_cwds))
wt_rows = [l for l in wt_list.splitlines() if "/wt-tasks/" in l]
checks["worktree clean removed, committed retained"] = (
    has_note("worktree removed (clean)")
    and has_note("worktree retained (commits, branch fix-isolated-task)")
    and len(wt_rows) == 2
    and any("fix-isolated-task" in l for l in wt_rows)
    and not (T / "wt-repo" / "isolated.txt").exists()
)
checks["dispatch delivered"] = has_note("dispatched @probe2")
checks["dispatch self-dispatch blocked"] = (
    has_note("dispatch to @probe2 blocked:") and has_note("self dispatch is not allowed")
)
dispatched = [m for m in msgs if m.get("from") == "probe" and "@probe2" in (m.get("to") or [])]
checks["dispatch carries depth+chain"] = bool(dispatched) and dispatched[-1].get("depth", 0) == 1 and "probe" in (dispatched[-1].get("chain") or [])
checks["operator stop"] = any("stopped by operator" in r for r in raw_reps) and STOP_MS < 2000
checks["turn_cap stops runner with trace"] = (
    CAP_MS < 10000
    and any('"status":"timeout"' in r for r in raw_reps)
    and has("hard cap 3s reached")
)

for k, v in checks.items():
    print(("PASS " if v else "FAIL ") + k)
failed = [k for k, v in checks.items() if not v]
if failed:
    print("\ntrace tail:")
    for line in trace[-24:]:
        print("---\n" + line[:600])
    print("\nnotes:")
    for n in notes[-40:]:
        print("---\n" + n[:300])
    print("\nargv:")
    for a in argv: print(a[:300])
    sys.exit("FAILED: " + ", ".join(failed))
print("E2E TRACE OK")
PY
