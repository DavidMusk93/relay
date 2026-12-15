#!/usr/bin/env bash
# End-to-end proof for the relay-loop execution trace:
#   1. a chatty runner must stream tool/text events into progress bodies
#   2. a runner that goes silent for longer than turn_timeout must NOT be killed
#      (silence is reported as a stall, the run continues to completion)
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
B=$ROOT/build
LOOP=$ROOT/rs/relay-loop/target/release/relay-loop
if [ ! -x "$LOOP" ] || [ -n "$(find "$ROOT/rs/relay-loop/src" -newer "$LOOP" 2>/dev/null)" ]; then
  (cd "$ROOT/rs/relay-loop" && cargo build --release --offline) || { echo "cargo build --release failed" >&2; exit 1; }
fi
T=$ROOT/.tmp/e2e-trace
rm -rf "$T"; mkdir -p "$T/bin" "$T/ca" "$T/data" "$T/wd" "$T/sess"

# --- fake pi: emits the documented JSONL stream, then a reply ---
cat > "$T/bin/pi" <<'PY'
#!/usr/bin/env python3
import json, os, sys, time
def ev(**kw):
    print(json.dumps(kw), flush=True)
ev(type="session", version=3, id="fake", cwd=os.getcwd())
ev(type="agent_start"); ev(type="turn_start")
ev(type="tool_execution_start", toolCallId="c1", toolName="bash", args={"command": "ls -la /tmp"})
time.sleep(0.4)
ev(type="tool_execution_end", toolCallId="c1", toolName="bash", isError=False, durationMs=400,
   result={"content": [{"type": "text", "text": "drwxrwxrwt 12 root root 4096 tmp"}], "details": {}})
if os.environ.get("FAKE_SILENT") == "1":
    time.sleep(40)  # longer than the 30s silence budget used below
ev(type="message_update", assistantMessageEvent={"type": "text_start", "contentIndex": 0})
for chunk in ["Trace is ", "streaming ", "correctly."]:
    ev(type="message_update", assistantMessageEvent={"type": "text_delta", "contentIndex": 0, "delta": chunk})
    time.sleep(0.2)
ev(type="message_end", message={"role": "assistant", "content": []})
ev(type="turn_end", message={"role": "assistant", "content": []}, toolResults=[])
ev(type="agent_end", messages=[], willRetry=False)
ev(type="agent_settled", aborted=False)
PY
chmod +x "$T/bin/pi"

"$B/relay-ctl" ca --dir "$T/ca" >/dev/null
"$B/relay-ctl" issue-node --dir "$T/ca" --name node-1 >/dev/null
"$B/relay-ctl" issue-mailbox --dir "$T/ca" --name node-1 --san "DNS:mailbox,DNS:localhost,IP:127.0.0.1" >/dev/null
for a in alice probe; do "$B/relay-ctl" issue-agent --dir "$T/ca" --name "$a" >/dev/null; done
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

run_agent() { # $1 = task body, $2 = extra env
  env PATH="$T/bin:$PATH" ${2:-} "$LOOP" \
    --name probe --server https://127.0.0.1:18911/team \
    --ca "$T/ca/ca.crt" --cert "$T/ca/probe.crt" --key "$T/ca/probe.key" \
    --runner pi --groups team --topics team --reply-to '#team' \
    --workdir "$T/wd" --session-dir "$T/sess" --max-turns 1 --idle-exit 25 \
    --wait-kickoff 30 --wait-ms 500 --turn-timeout 30 --turn-cap 120 --progress-secs 2 \
    --log-file "$T/loop.log" >"$T/loop.out" 2>&1 &
  PIDS+=($!)
  sleep 1.2
  api -X POST -d "{\"from\":\"alice\",\"to\":[\"#team\"],\"kind\":\"task\",\"body\":\"$1\"}" \
    https://127.0.0.1:18911/team/v1/messages >/dev/null
  wait $! 2>/dev/null || true
}

echo "== case 1: chatty runner"
run_agent "prove the trace streams"
echo "== case 2: runner silent for 40s with a 30s silence budget"
FAKE=1 run_agent "survive the silence" "FAKE_SILENT=1"

api https://127.0.0.1:18911/team/v1/log?limit=500 > "$T/log.json"
python3 - "$T/log.json" <<'PY'
import json, sys
msgs = json.load(open(sys.argv[1]))["messages"]
prog = [m for m in msgs if m["kind"] == "progress"]
reps = [m for m in msgs if m["kind"] == "report"]
print(f"progress={len(prog)} reports={len(reps)}")
ok_trace = ok_silent = False
for m in prog:
    body = m["body"]
    if "-> bash: ls -la /tmp" in body and "<- bash ok" in body and "» " in body:
        ok_trace = True
    if "no output for" in body:
        ok_silent = True
print("trace has tool start/end + assistant tail:", ok_trace)
print("silent runner reported as stalled (not killed):", ok_silent)
print("reports:", [r["body"][:80] for r in reps])
assert ok_trace, "progress body is missing the execution trace"
assert ok_silent, "the silenced runner was never reported as stalled"
assert any("Trace is streaming correctly." in r["body"] for r in reps), "chatty run produced no report"
assert any("Trace is streaming correctly." in r["body"] for r in reps if "timed out" not in r["body"]), "silent run was killed instead of finishing"
print("E2E TRACE OK")
PY
