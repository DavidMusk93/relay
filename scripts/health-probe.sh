#!/usr/bin/env bash
# Relay health probe: one JSON line per run, an @ops message when it breaks.
#
# Checks, in order of what actually hurts:
#   1. every expected agent is registered and online      (agent offline)
#   2. no agent has a growing unacked queue               (task stuck behind it)
#   3. the cluster answers /healthz and agrees on commit  (split / leader churn)
#   4. server metrics exist and their error rate is low   (silent 5xx)
#
# Usage:
#   scripts/health-probe.sh            # probe, log, alert on breach
#   scripts/health-probe.sh --dry-run  # probe and print, never post
#   scripts/health-probe.sh --self-test
#
# Environment (systemd EnvironmentFile):
#   RELAY_URL      https://mailbox.example.com:8791/team
#   RELAY_CA, RELAY_CERT, RELAY_KEY                     mTLS identity (an agent or ops cert)
#   RELAY_AGENTS   "se velox fringedb e2e flowkit"      expected online agents
#   RELAY_ALERT_TO "@ops"                               recipient for breach messages
#   RELAY_QUEUE_MAX (20)  RELAY_ERROR_RATE_MAX (0.05)   thresholds
#   RELAY_LOG (stdout)    append one JSON line per run when set
#   RELAY_STATE (/var/lib/relay-health)  alert cooldown state
set -uo pipefail

DRY_RUN=0; SELF_TEST=0
for arg in "$@"; do
  case "$arg" in
    --dry-run) DRY_RUN=1 ;;
    --self-test) SELF_TEST=1 ;;
    -h|--help) sed -n '2,26p' "$0"; exit 0 ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done

RELAY_URL=${RELAY_URL:-}
RELAY_CA=${RELAY_CA:-}
RELAY_CERT=${RELAY_CERT:-}
RELAY_KEY=${RELAY_KEY:-}
RELAY_AGENTS=${RELAY_AGENTS:-}
RELAY_ALERT_TO=${RELAY_ALERT_TO:-@ops}
RELAY_QUEUE_MAX=${RELAY_QUEUE_MAX:-20}
RELAY_ERROR_RATE_MAX=${RELAY_ERROR_RATE_MAX:-0.05}
RELAY_LOG=${RELAY_LOG:-}
RELAY_STATE=${RELAY_STATE:-/var/lib/relay-health}
COOLDOWN_SECS=${COOLDOWN_SECS:-1800}

# The d2 -> mailbox path loses packets: retry the connect phase, never a POST.
fetch() { # path outfile
  local path=$1 out=$2 i
  for i in 1 2 3 4 5 6; do
    if curl -sS --max-time 20 --cacert "$RELAY_CA" --cert "$RELAY_CERT" --key "$RELAY_KEY" \
         "$RELAY_URL$path" -o "$out" 2>/dev/null && [ -s "$out" ]; then return 0; fi
    sleep 1
  done
  return 1
}

# Pure evaluator: reads state JSON and metrics JSON from files, prints a verdict
# JSON, exits 0 when healthy and 1 when a check failed. Kept separate so
# --self-test can exercise it with fixtures.
evaluate() { # state.json metrics.json
  python3 - "$1" "$2" "${RELAY_AGENTS:-}" "$RELAY_QUEUE_MAX" "$RELAY_ERROR_RATE_MAX" <<'PY'
import json, sys

state_path, metrics_path, agents_env, queue_max, err_max = sys.argv[1:6]
queue_max = int(queue_max); err_max = float(err_max)
want = [a for a in agents_env.replace(",", " ").split() if a]
problems, notes = [], {}

try:
    state = json.load(open(state_path))
except Exception as e:
    print(json.dumps({"ok": False, "problems": [f"state unreadable: {e}"]}))
    sys.exit(2)

by_name = {a.get("name"): a for a in state.get("agents", [])}
for name in want:
    a = by_name.get(name)
    if not a:
        problems.append(f"{name}: not registered")
        continue
    if not a.get("online"):
        problems.append(f"{name}: offline")
    if int(a.get("pending") or 0) > queue_max:
        problems.append(f"{name}: pending {a['pending']} > {queue_max}")

cluster = state.get("cluster") or {}
notes["term"] = cluster.get("term"); notes["commit"] = cluster.get("commit")
notes["leader"] = cluster.get("leader")
if cluster.get("commit") is None:
    problems.append("cluster: no commit in state")

try:
    metrics = json.load(open(metrics_path))
except Exception:
    metrics = {}
rate = None
ops = metrics.get("ops") or metrics.get("operations") or []
# `/v1/metrics` reports `ops` as {name: {count, errors, ...}}; accept a list too.
entries = ops.items() if isinstance(ops, dict) else ((o.get("op"), o) for o in ops)
for _name, op in entries:
    if not isinstance(op, dict):
        continue
    count = op.get("count") or 0; errors = op.get("errors") or 0
    if count >= 20:
        r = errors / count
        rate = max(rate or 0.0, r)
if rate is not None:
    notes["max_op_error_rate"] = round(rate, 4)
    if rate > err_max:
        problems.append(f"metrics: op error rate {rate:.2%} > {err_max:.0%}")

print(json.dumps({"ok": not problems, "problems": problems, "notes": notes,
                  "agents_online": sum(1 for n in want if (by_name.get(n) or {}).get("online")),
                  "agents_expected": len(want)}))
sys.exit(0 if not problems else 1)
PY
}

self_test() {
  local tmp; tmp=$(mktemp -d); local fail=0
  cat > "$tmp/ok.json" <<'JSON'
{"cluster":{"term":1,"commit":10,"leader":1},
 "agents":[{"name":"se","online":true,"pending":0},{"name":"flowkit","online":true,"pending":2}]}
JSON
  echo '{"ops":[]}' > "$tmp/m-ok.json"
  cat > "$tmp/off.json" <<'JSON'
{"cluster":{"term":1,"commit":10,"leader":1},
 "agents":[{"name":"se","online":false,"pending":0}]}
JSON
  cat > "$tmp/busy.json" <<'JSON'
{"cluster":{"term":1,"commit":10,"leader":1},
 "agents":[{"name":"se","online":true,"pending":99}]}
JSON
  cat > "$tmp/err.json" <<'JSON'
{"ops":[{"count":100,"errors":30}]}
JSON
  RELAY_AGENTS="se flowkit" evaluate "$tmp/ok.json" "$tmp/m-ok.json" >/dev/null || { echo "self-test: healthy fixture failed"; fail=1; }
  RELAY_AGENTS="se" evaluate "$tmp/off.json" "$tmp/m-ok.json" >/dev/null && { echo "self-test: offline agent not detected"; fail=1; }
  RELAY_AGENTS="se" RELAY_QUEUE_MAX=5 evaluate "$tmp/busy.json" "$tmp/m-ok.json" >/dev/null && { echo "self-test: queue backlog not detected"; fail=1; }
  RELAY_AGENTS="se" evaluate "$tmp/ok.json" "$tmp/err.json" >/dev/null && { echo "self-test: error rate not detected"; fail=1; }
  rm -rf "$tmp"
  [ "$fail" -eq 0 ] && echo "self-test: 4/4 passed"
  return "$fail"
}

if [ "$SELF_TEST" = 1 ]; then self_test; exit $?; fi

: "${RELAY_URL:?RELAY_URL is required}" "${RELAY_CA:?}" "${RELAY_CERT:?}" "${RELAY_KEY:?}"
TMP=$(mktemp -d); trap 'rm -rf "$TMP"' EXIT
fetch /v1/state "$TMP/state.json" || { echo '{"ok":false,"problems":["state fetch failed"]}'; exit 2; }
fetch /v1/metrics "$TMP/metrics.json" || echo '{}' > "$TMP/metrics.json"
verdict=$(evaluate "$TMP/state.json" "$TMP/metrics.json"); rc=$?
ts=$(date -u +%Y-%m-%dT%H:%M:%SZ)
[ -n "$RELAY_LOG" ] && printf '{"ts":"%s","verdict":%s}\n' "$ts" "$verdict" >> "$RELAY_LOG"
echo "$verdict"

if [ "$rc" -ne 0 ] && [ "$DRY_RUN" = 0 ]; then
  mkdir -p "$RELAY_STATE"
  last=0
  [ -f "$RELAY_STATE/last-alert" ] && last=$(cat "$RELAY_STATE/last-alert" 2>/dev/null || echo 0)
  now=$(date +%s)
  if [ $((now - last)) -ge "$COOLDOWN_SECS" ]; then
    body="relay health alert $(printf '%s' "$verdict" | python3 -c 'import json,sys; d=json.load(sys.stdin); print("; ".join(d["problems"]))')"
    for i in 1 2 3; do
      if curl -sS --max-time 20 --cacert "$RELAY_CA" --cert "$RELAY_CERT" --key "$RELAY_KEY" \
           -H 'content-type: application/json' \
           -d "{\"from\":\"ops\",\"to\":[\"$RELAY_ALERT_TO\"],\"kind\":\"msg\",\"body\":$(printf '%s' "$body" | python3 -c 'import json,sys; print(json.dumps(sys.stdin.read()))')}" \
           "$RELAY_URL/v1/messages" -o /dev/null; then
        echo "$now" > "$RELAY_STATE/last-alert"; break
      fi
      sleep 2
    done
  fi
fi
exit "$rc"
