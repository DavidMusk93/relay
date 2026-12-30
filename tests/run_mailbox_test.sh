#!/usr/bin/env bash
# Three-node relayd with mTLS raft + mTLS agent API + OTP web API (file store).
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
B=$ROOT/build
T=$ROOT/.tmp/mailbox-test
rm -rf "$T"; mkdir -p "$T"
OUT=$( { "$B/relay-ctl" ca --dir "$T/ca"; for n in node-1 node-2 node-3; do "$B/relay-ctl" issue-node --dir "$T/ca" --name $n; "$B/relay-ctl" issue-mailbox --dir "$T/ca" --name $n --san "DNS:mailbox,DNS:localhost,IP:127.0.0.1"; done; for a in alice bob carol; do "$B/relay-ctl" issue-agent --dir "$T/ca" --name $a; done; } 2>&1 ) || { echo "$OUT"; exit 1; }
OTP=$("$B/relay-ctl" otp-init --secret-file "$T/totp.secret" | sed -n 's/^secret: //p')
[ -n "$OTP" ] || { echo "otp-init failed"; exit 1; }
NODES="--node 1,127.0.0.1:19801,127.0.0.1:18811 --node 2,127.0.0.1:19802,127.0.0.1:18812 --node 3,127.0.0.1:19803,127.0.0.1:18813"
PIDS=(); cleanup(){ for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; wait 2>/dev/null || true; }; trap cleanup EXIT
for n in 1 2 3; do
  "$B/relayd" --id $n $NODES \
    --ca "$T/ca/ca.crt" --raft-cert "$T/ca/node-$n.crt" --raft-key "$T/ca/node-$n.key" \
    --api-cert "$T/ca/node-$n-api.crt" --api-key "$T/ca/node-$n-api.key" \
    --totp-secret-file "$T/totp.secret" --session-file "$T/sessions.$n" \
    --store file --data-dir "$T/data$n" --snapshot-entries 4 --base-path /team --web-root "$ROOT/web/dist" \
    --raft-bind "127.0.0.1:$((19800 + n))" --web-bind "127.0.0.1:$((18800 + n))" --api-bind "127.0.0.1:$((18810 + n))" \
    >"$T/n$n.log" 2>&1 &
  PIDS+=($!)
done
LEADER=0
for _ in $(seq 1 150); do
  for n in 1 2 3; do
    body=$(curl -s -m 1 "http://127.0.0.1:$((18800 + n))/team/healthz" || true)
    case "$body" in *'"role":"leader"'*) LEADER=$n;; esac
  done
  [ "$LEADER" != 0 ] && break
  sleep 0.1
done
if [ "$LEADER" = 0 ]; then echo "no leader elected"; for n in 1 2 3; do echo "-- n$n"; tail -n 20 "$T/n$n.log"; done; exit 1; fi
echo "leader node=$LEADER"
# healthz/version and security headers
H=$(curl -s -m 3 "http://127.0.0.1:$((18800 + LEADER))/team/healthz")
case "$H" in *'"version":"2.2.0"'*) ;; *) echo "FAIL: healthz missing version: $H"; exit 1;; esac
HDR_BARE=$(curl -s -m 3 -D - -o /dev/null "http://127.0.0.1:$((18800 + LEADER))/team")
echo "$HDR_BARE" | grep -qi '^HTTP/1.1 301 ' || { echo "bare /team must 301 redirect to /team/: $HDR_BARE"; exit 1; }
echo "$HDR_BARE" | grep -qi '^Location: /team/' || { echo "bare /team missing Location /team/: $HDR_BARE"; exit 1; }
HDR=$(curl -s -m 3 -D - -o /dev/null "http://127.0.0.1:$((18800 + LEADER))/team/")
CC_COUNT=$(echo "$HDR" | grep -ci '^Cache-Control:' || true)
[ "$CC_COUNT" = "1" ] || { echo "expected single Cache-Control header, got $CC_COUNT: $HDR"; exit 1; }
case "$HDR" in *"X-Content-Type-Options: nosniff"*) ;; *) echo "FAIL: missing nosniff header"; exit 1;; esac
case "$HDR" in *"Content-Security-Policy:"*) ;; *) echo "FAIL: missing CSP header"; exit 1;; esac
case "$HDR" in *"script-src 'self' https://static.cloudflareinsights.com"*) ;; *) echo "FAIL: CSP script-src must allow self and the cloudflare beacon"; exit 1;; esac
if printf '%s\n' "$HDR" | tr ';' '\n' | grep -i '^[[:space:]]*script-src' | grep -q "'unsafe-inline'"; then echo "FAIL: CSP script-src must not allow inline"; exit 1; fi
# the built web tree is served as separate asset files
for asset in style.css app.js lib/text.js lib/report.js; do
  code=$(curl -s -m 3 -o /dev/null -w '%{http_code}' "http://127.0.0.1:$((18800 + LEADER))/team/$asset")
  [ "$code" = "200" ] || { echo "FAIL: static asset $asset expected 200 got $code"; exit 1; }
done
code=$(curl -s -m 3 -o /dev/null -w '%{http_code}' "http://127.0.0.1:$((18800 + LEADER))/team/../relayd.c")
[ "$code" = "404" ] || { echo "FAIL: traversal must be 404 got $code"; exit 1; }
"$B/test_mailbox" "$LEADER" "https://127.0.0.1:18811/team" "https://127.0.0.1:18812/team" "https://127.0.0.1:18813/team" "$T/ca"

# ---- web OTP flow via cloudflared-like plain listener on follower node ----
WEB="http://127.0.0.1:$((18800 + ((LEADER % 3) + 1)))/team"
JAR="$T/cookies.txt"
st=$(curl -s -m 3 "$WEB/api/auth/status")
case "$st" in *'"otp_configured":true'*) ;; *) echo "FAIL: otp status $st"; exit 1;; esac
code=$("$B/relay-ctl" otp-code --secret-file "$T/totp.secret")
# wrong code first
rc=$(curl -s -m 3 -o /dev/null -w '%{http_code}' -X POST -d '{"code":"000000"}' "$WEB/api/auth/login")
[ "$rc" = "401" ] || { echo "FAIL: bad OTP expected 401 got $rc"; exit 1; }
code=$("$B/relay-ctl" otp-code --secret-file "$T/totp.secret")
rc=$(curl -s -m 3 -c "$JAR" -o /dev/null -w '%{http_code}' -X POST -d "{\"code\":\"$code\"}" "$WEB/api/auth/login")
[ "$rc" = "200" ] || { echo "FAIL: OTP login expected 200 got $rc"; exit 1; }
echo "OTP login ok (follower $WEB forwarded to leader)"
# no cookie => 401
rc=$(curl -s -m 3 -o /dev/null -w '%{http_code}' "$WEB/api/state")
[ "$rc" = "401" ] || { echo "FAIL: /api/state without session expected 401 got $rc"; exit 1; }
STATE=$(curl -s -m 3 -b "$JAR" "$WEB/api/state")
case "$STATE" in *'"role":"leader"'*'"alice"'*'"chatroom"'*) ;; *) echo "FAIL: state missing data: ${STATE:0:200}"; exit 1;; esac
# state window counts real messages, not progress heartbeats: 320 progress
# bodies must not push the task root out of /api/state
python3 - "$WEB" "$JAR" <<'PY'
import sys, json, http.client
from urllib.parse import urlsplit
u = urlsplit(sys.argv[1]); base = u.path.rstrip('/')
token = ''
for line in open(sys.argv[2]):
    parts = line.rstrip('\n').split('\t')
    if len(parts) >= 7 and parts[5] == 'relay_sess':
        token = parts[6]
assert token, 'no session cookie in jar'
conn = http.client.HTTPConnection(u.hostname, u.port, timeout=10)
def call(method, path, body=None):
    hdr = {'Cookie': 'relay_sess=' + token}
    payload = None
    if body is not None:
        payload = json.dumps(body).encode(); hdr['content-type'] = 'application/json'
    conn.request(method, base + path, payload, hdr)
    r = conn.getresponse(); data = r.read().decode()
    return r.status, json.loads(data or '{}')
st, task = call('POST', '/api/messages', {'from': 'lead', 'to': ['#chatroom'], 'kind': 'task', 'body': 'state window regression task'})
assert st == 200, (st, task)
tid = task['id']
for i in range(320):
    st, _ = call('POST', '/api/messages', {'from': 'alice', 'to': ['#chatroom'], 'kind': 'progress', 'reply_to': tid, 'body': f'#{tid} · {i}s · writing'})
    assert st == 200, st
st, state = call('GET', '/api/state')
ids = [m['id'] for m in state['messages']]
assert tid in ids, 'the task root must stay in the state window under 320 progress beats'
prog = [m for m in state['messages'] if m['kind'] == 'progress' and m.get('reply_to') == tid]
assert len(prog) == 0, f'ephemeral progress must stay out of the state message window: {prog}'
live = [p for p in state.get('live_progress', []) if p.get('task_id') == tid and p.get('from') == 'alice']
assert len(live) == 1 and '319s' in live[0]['body'], live
print('state window ok: task', tid, 'messages in state', len(ids))

# Long reports are previewed in /state (never bloating every 1.5s poll) while
# ?active=1 returns only queued/running task bodies for relay-loop checks.
long_body = 'R' * 20000
st, rep = call('POST', '/api/messages', {'from': 'lead', 'to': ['#chatroom'], 'kind': 'report', 'body': long_body, 'reply_to': tid})
assert st == 200, (st, rep)
st, state = call('GET', '/api/state')
rm = next((m for m in state['messages'] if m['id'] == rep['id']), None)
assert rm and rm.get('body_cut') is True, rm
assert len(rm.get('body') or '') == 4096 and rm.get('body_bytes') == 20000, (len(rm.get('body') or ''), rm.get('body_bytes'))
st, active = call('GET', '/api/state?active=1')
assert st == 200 and isinstance(active.get('messages'), list), active
assert all(m.get('kind') == 'task' and m.get('state') in ('queued', 'running') for m in active['messages']), active['messages']
assert all(not m.get('body_cut') for m in active['messages']), 'active tasks carry full bodies'
assert rep['id'] not in [m['id'] for m in active['messages']], 'active view must exclude reports'
st, delta_state = call('GET', f"/api/state?since={rep['id']}")
assert st == 200 and delta_state.get('delta') is True, delta_state
wf = state.get('window_from')
assert isinstance(wf, int) and wf > 0, state.get('window_from')
assert delta_state.get('window_from') == wf, (delta_state.get('window_from'), wf)
assert all(m['id'] >= wf or not m.get('reply_to') for m in state['messages']), 'messages below window_from must only be re-attached thread roots'
delta_ids = [m['id'] for m in delta_state.get('messages', [])]
assert rep['id'] not in delta_ids, 'incremental state must not resend unchanged reports'
assert all(m.get('state') in ('queued', 'running') for m in delta_state.get('messages', []) if m.get('id') <= rep['id']), delta_state['messages']
st, single = call('GET', f"/api/messages/{rep['id']}?single=1")
assert st == 200 and len(single.get('messages', [])) == 1, single
assert single['messages'][0]['id'] == rep['id'] and len(single['messages'][0].get('body') or '') == 20000, 'single fetch returns full body'
assert not single['messages'][0].get('body_cut'), single['messages'][0]
print('state preview/active/delta/single ok: report', rep['id'], 'preview', len(rm['body']), 'of', rm['body_bytes'])
PY
# Priority state window: a flood of internal-noise reports must not evict an
# older lead task from /api/state (mailbox #108580). Old newest-first selection
# dropped the important message once noise consumed the 256 KiB budget.
python3 - "$WEB" "$JAR" <<'PY'
import sys, json, http.client
from urllib.parse import urlsplit
u = urlsplit(sys.argv[1]); base = u.path.rstrip('/')
token = ''
for line in open(sys.argv[2]):
    parts = line.rstrip('\n').split('\t')
    if len(parts) >= 7 and parts[5] == 'relay_sess':
        token = parts[6]
conn = http.client.HTTPConnection(u.hostname, u.port, timeout=15)
def call(method, path, body=None):
    hdr = {'Cookie': 'relay_sess=' + token}
    payload = None
    if body is not None:
        payload = json.dumps(body).encode(); hdr['content-type'] = 'application/json'
    conn.request(method, base + path, payload, hdr)
    r = conn.getresponse(); data = r.read().decode()
    return r.status, json.loads(data or '{}')
st, imp = call('POST', '/api/messages', {'from': 'lead', 'to': ['#chatroom'], 'kind': 'task', 'body': 'priority state window important task'})
assert st == 200, (st, imp)
iid = imp['id']
noise_ids = []
for i in range(80):
    body = json.dumps({'v': 1, 'status': 'ok', 'narrative': f'## L1 review — report #{1000+i} (task #1)\n\n' + 'N' * 3800})
    st, m = call('POST', '/api/messages', {'from': 'alice', 'to': ['#chatroom'], 'kind': 'report', 'body': body})
    assert st == 200, (st, m)
    noise_ids.append(m['id'])
st, state = call('GET', '/api/state')
ids = {m['id'] for m in state['messages']}
assert iid in ids, 'important lead task must survive a flood of L1 review noise'
kept_noise = [n for n in noise_ids if n in ids]
assert len(kept_noise) < len(noise_ids), 'noise flood must be capped by the priority window budget'
assert noise_ids[0] not in ids, 'oldest noise must yield to the important message'
print('state priority window ok: important', iid, 'noise kept', len(kept_noise), '/', len(noise_ids))

# Historical failure reports must NOT starve newer lead tasks or status:ok reports
# out of /api/state (production #111532 / #112153 regression).
for i in range(70):
    err_body = json.dumps({'v': 1, 'status': 'error', 'narrative': f'historical failure #{i} ' + 'E' * 4200})
    st, _ = call('POST', '/api/messages', {'from': 'alice', 'to': ['#chatroom'], 'kind': 'report', 'body': err_body})
    assert st == 200, st
st, fresh_task = call('POST', '/api/messages', {'from': 'lead', 'to': ['#chatroom'], 'kind': 'task', 'body': 'fresh lead task after historical failures'})
assert st == 200, (st, fresh_task)
st, fresh_ok = call('POST', '/api/messages', {'from': 'alice', 'to': ['#chatroom'], 'kind': 'report', 'reply_to': fresh_task['id'], 'body': json.dumps({'v': 1, 'status': 'ok', 'narrative': 'fresh completed report'})})
assert st == 200, (st, fresh_ok)
st, state2 = call('GET', '/api/state')
ids2 = {m['id'] for m in state2['messages']}
assert fresh_task['id'] in ids2, 'recent lead task must not be starved by historical error reports'
assert fresh_ok['id'] in ids2, 'recent status:ok report must not be starved by historical error reports'
print('state failure starvation regression ok: task', fresh_task['id'], 'ok_report', fresh_ok['id'])
PY
# web send as lead
curl -s -m 5 -b "$JAR" -X POST -d '{"from":"lead","to":["#chatroom"],"kind":"task","body":"web control message"}' "$WEB/api/messages" | grep -q '"ok":true' || { echo "FAIL: web send"; exit 1; }
# close bob: system messages + web receives shutdown; bob sees shutdown then 410
curl -s -m 5 -b "$JAR" -X POST -d '{}' "$WEB/api/agents/bob/close" | grep -q '"ok":true' || { echo "FAIL: close bob"; exit 1; }
sleep 0.3
POLL=$(curl -s -m 4 --cacert "$T/ca/ca.crt" --cert "$T/ca/bob.crt" --key "$T/ca/bob.key" "https://127.0.0.1:18811/team/v1/agents/bob/poll?wait=0&max=10")
case "$POLL" in *'"kind":"shutdown"'*) ;; *) echo "FAIL: bob shutdown not received: ${POLL:0:200}"; exit 1;; esac
# state keeps only the newest progress per (task, agent); the thread keeps all
TASK=$(curl -s -m 5 -b "$JAR" -X POST -d '{"from":"lead","to":["#chatroom"],"kind":"task","body":"progress trim probe"}' "$WEB/api/messages")
TID=$(echo "$TASK" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
for i in 1 2 3; do
  curl -s -m 5 --cacert "$T/ca/ca.crt" --cert "$T/ca/alice.crt" --key "$T/ca/alice.key" \
    -X POST -d "{\"from\":\"alice\",\"to\":[\"#chatroom\"],\"kind\":\"progress\",\"body\":\"beat $i\",\"reply_to\":$TID}" \
    "https://127.0.0.1:$((18810 + LEADER))/team/v1/messages" >/dev/null
done
curl -s -m 5 -b "$JAR" "$WEB/api/state" | python3 -c "
import json,sys
st=json.load(sys.stdin)
live=[p for p in st.get('live_progress',[]) if p.get('task_id')==$TID and p.get('from')=='alice']
assert len(live)==1, live
assert live[0]['body']=='beat 3', live
" || { echo "FAIL: state should keep only the newest progress per task/agent"; exit 1; }
# thread fetch: root + replies, so a deep link survives the state window
ROOT_ID=$(echo "$POLL" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["messages"][0]["id"])')
curl -s -m 5 --cacert "$T/ca/ca.crt" --cert "$T/ca/carol.crt" --key "$T/ca/carol.key" \
  -X POST -d "{\"from\":\"carol\",\"to\":[\"@alice\"],\"kind\":\"msg\",\"body\":\"thread reply\",\"reply_to\":$ROOT_ID}" \
  "https://127.0.0.1:$((18810 + LEADER))/team/v1/messages" >/dev/null
curl -s -m 5 --cacert "$T/ca/ca.crt" --cert "$T/ca/carol.crt" --key "$T/ca/carol.key" \
  -X POST -d "{\"from\":\"carol\",\"to\":[\"@alice\"],\"kind\":\"msg\",\"body\":\"second reply\",\"reply_to\":$ROOT_ID}" \
  "https://127.0.0.1:$((18810 + LEADER))/team/v1/messages" >/dev/null
THREAD=$(curl -s -m 5 --cacert "$T/ca/ca.crt" --cert "$T/ca/alice.crt" --key "$T/ca/alice.key" "https://127.0.0.1:$((18810 + LEADER))/team/v1/messages/$ROOT_ID")
echo "$THREAD" | grep -q '"root":' || { echo "FAIL: thread fetch missing root: $THREAD"; exit 1; }
echo "$THREAD" | python3 -c "
import json,sys
d=json.load(sys.stdin)
ids=[m['id'] for m in d['messages']]
assert d['root']==$ROOT_ID, d['root']
assert any(m.get('reply_to')==$ROOT_ID for m in d['messages']), ids
" || { echo "FAIL: thread fetch did not include the reply"; exit 1; }
# paging: limit=1 returns the newest one message, has_more tells the client to go back
PAGE=$(curl -s -m 5 --cacert "$T/ca/ca.crt" --cert "$T/ca/alice.crt" --key "$T/ca/alice.key" \
  "https://127.0.0.1:$((18810 + LEADER))/team/v1/messages/$ROOT_ID?limit=1")
echo "$PAGE" | python3 -c "
import json,sys
d=json.load(sys.stdin)
assert any(m['id']==d['root'] for m in d['messages']), d
assert d['has_more'] is True, d
" || { echo "FAIL: paging limit=1: $PAGE"; exit 1; }
FIRST=$(echo "$PAGE" | python3 -c "import json,sys; print(max(m['id'] for m in json.load(sys.stdin)['messages']))")
OLDER=$(curl -s -m 5 --cacert "$T/ca/ca.crt" --cert "$T/ca/alice.crt" --key "$T/ca/alice.key" \
  "https://127.0.0.1:$((18810 + LEADER))/team/v1/messages/$ROOT_ID?limit=2&before=$FIRST")
echo "$OLDER" | python3 -c "
import json,sys
d=json.load(sys.stdin)
ids=[m['id'] for m in d['messages']]
assert ids and max(ids) < $FIRST, (ids, $FIRST)
" || { echo "FAIL: paging before=: $OLDER"; exit 1; }
IDS=$(echo "$POLL" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(",".join(str(m["id"]) for m in d["messages"]))')
curl -s -m 4 --cacert "$T/ca/ca.crt" --cert "$T/ca/bob.crt" --key "$T/ca/bob.key" -X POST -d "{\"id\":$IDS,\"lease_ms\":60000}" "https://127.0.0.1:18811/team/v1/agents/bob/claim" >/dev/null
curl -s -m 4 --cacert "$T/ca/ca.crt" --cert "$T/ca/bob.crt" --key "$T/ca/bob.key" -X POST -d "{\"id\":$IDS,\"status\":\"done\"}" "https://127.0.0.1:18811/team/v1/agents/bob/finish" >/dev/null
rc=$(curl -s -m 4 -o /dev/null -w '%{http_code}' --cacert "$T/ca/ca.crt" --cert "$T/ca/bob.crt" --key "$T/ca/bob.key" "https://127.0.0.1:18811/team/v1/agents/bob/poll?wait=0&max=10")
[ "$rc" = "410" ] || { echo "FAIL: closed bob poll expected 410 got $rc"; exit 1; }
# method and validation errors over the web session
rc=$(curl -s -m 3 -b "$JAR" -o /dev/null -w '%{http_code}' -X DELETE "$WEB/api/state")
[ "$rc" = "405" ] || { echo "FAIL: DELETE /api/state expected 405 got $rc"; exit 1; }
rc=$(curl -s -m 3 -b "$JAR" -o /dev/null -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"from":"lead","to":["#chatroom"],"body":"","kind":"task"}' "$WEB/api/messages")
[ "$rc" = "400" ] || { echo "FAIL: empty body expected 400 got $rc"; exit 1; }
rc=$(curl -s -m 3 -b "$JAR" -o /dev/null -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{"from":"lead","to":["bad target!"],"body":"x","kind":"task"}' "$WEB/api/messages")
[ "$rc" = "400" ] || { echo "FAIL: bad target expected 400 got $rc"; exit 1; }
rc=$(curl -s -m 3 -b "$JAR" -o /dev/null -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d '{bad' "$WEB/api/messages")
[ "$rc" = "400" ] || { echo "FAIL: malformed JSON expected 400 got $rc"; exit 1; }
# close idempotency: second close must not queue another shutdown message
BEFORE=$(curl -s -m 3 -b "$JAR" "$WEB/api/state" | python3 -c 'import json,sys; print(len(json.load(sys.stdin)["messages"]))')
curl -s -m 5 -b "$JAR" -X POST -d '{}' "$WEB/api/agents/bob/close" | grep -q '"ok":true' || { echo "FAIL: second close"; exit 1; }
AFTER=$(curl -s -m 3 -b "$JAR" "$WEB/api/state" | python3 -c 'import json,sys; print(len(json.load(sys.stdin)["messages"]))')
[ "$BEFORE" = "$AFTER" ] || { echo "FAIL: idempotent close queued duplicate message ($BEFORE -> $AFTER)"; exit 1; }
# no client cert to mTLS API must fail at TLS layer
if curl -s -m 4 --cacert "$T/ca/ca.crt" -o /dev/null "https://127.0.0.1:18811/team/v1/state" 2>/dev/null; then
  echo "FAIL: mTLS API accepted connection without client cert"; exit 1
fi
# reserved agent CNs must be rejected by relay-ctl issue-agent
for bad_cn in node-1 node-2-evil mailbox; do
  if "$B/relay-ctl" issue-agent --dir "$T/ca" --name "$bad_cn" >/dev/null 2>&1; then
    echo "FAIL: relay-ctl issue-agent accepted reserved name $bad_cn"; exit 1
  fi
done
# mint forged node-prefix and unknown-node certs directly from test CA to verify server rejects spoofing
for spoof in node-2-evil node-99; do
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -subj "/CN=$spoof" \
    -keyout "$T/ca/$spoof.key" -out "$T/ca/$spoof.csr" >/dev/null 2>&1
  openssl x509 -req -in "$T/ca/$spoof.csr" -CA "$T/ca/ca.crt" -CAkey "$T/ca/ca.key" -CAcreateserial \
    -out "$T/ca/$spoof.crt" -days 1 -sha256 >/dev/null 2>&1
done
LEADER_API="https://127.0.0.1:$((18810 + LEADER))/team"
for spoof in node-2-evil node-99; do
  rc=$(curl -s -m 4 -o /dev/null -w '%{http_code}' --cacert "$T/ca/ca.crt" --cert "$T/ca/$spoof.crt" --key "$T/ca/$spoof.key" \
    -H 'X-Relay-Principal: lead' -H 'X-Relay-Admin: 1' -X POST -d '{}' "$LEADER_API/v1/agents/alice/close")
  [ "$rc" = "403" ] || { echo "FAIL: spoofed node CN $spoof expected 403 on close got $rc"; exit 1; }
done
# non-admin agent cannot send kind=shutdown
rc=$(curl -s -m 4 -o /dev/null -w '%{http_code}' --cacert "$T/ca/ca.crt" --cert "$T/ca/alice.crt" --key "$T/ca/alice.key" \
  -X POST -d '{"from":"alice","to":["@carol"],"kind":"shutdown","body":"spoof"}' "$LEADER_API/v1/messages")
[ "$rc" = "403" ] || { echo "FAIL: non-admin shutdown kind expected 403 got $rc"; exit 1; }
# invalid claim/finish input must return 400, and a finished task must not be claimable
rc=$(curl -s -m 4 -o /dev/null -w '%{http_code}' --cacert "$T/ca/ca.crt" --cert "$T/ca/alice.crt" --key "$T/ca/alice.key" \
  -X POST -d '{"id":0}' "$LEADER_API/v1/agents/alice/claim")
[ "$rc" = "400" ] || { echo "FAIL: zero claim id expected 400 got $rc"; exit 1; }
rc=$(curl -s -m 4 -o /dev/null -w '%{http_code}' --cacert "$T/ca/ca.crt" --cert "$T/ca/alice.crt" --key "$T/ca/alice.key" \
  -X POST -d '{"id":1,"lease_ms":10}' "$LEADER_API/v1/agents/alice/claim")
[ "$rc" = "400" ] || { echo "FAIL: sub-second lease expected 400 got $rc"; exit 1; }
# malformed JSON on login returns 400; 7-digit code returns 401
rc=$(curl -s -m 3 -o /dev/null -w '%{http_code}' -X POST -d '{bad' "$WEB/api/auth/login")
[ "$rc" = "400" ] || { echo "FAIL: malformed JSON login expected 400 got $rc"; exit 1; }
rc=$(curl -s -m 3 -o /dev/null -w '%{http_code}' -X POST -d '{"code":"1234567"}' "$WEB/api/auth/login")
[ "$rc" = "401" ] || { echo "FAIL: 7-digit OTP expected 401 got $rc"; exit 1; }
# feedback transport red/green: the retired HTTP route must fail closed, while
# the supported ledger writer yields a durable record ID with independent readback.
FB_ITEM='{"from":"alice","category":"perf","severity":"high","title":"reduce state payload","body":"support incremental state diffs"}'
OLD_CODE=$(curl -s -m 4 -o "$T/old-feedback.json" -w '%{http_code}' --cacert "$T/ca/ca.crt" --cert "$T/ca/alice.crt" --key "$T/ca/alice.key" \
  -X POST -d "$FB_ITEM" "$LEADER_API/v1/feedback")
OLD_BODY=$(cat "$T/old-feedback.json")
[ "$OLD_CODE" = "404" ] || { echo "FAIL: retired POST /v1/feedback expected 404 got $OLD_CODE: $OLD_BODY"; exit 1; }
case "$OLD_BODY" in *'"ok":true'*|*'"id":'*) echo "FAIL: retired feedback route returned a success receipt: $OLD_BODY"; exit 1;; esac
OLD_GET=$(curl -s -m 4 -o /dev/null -w '%{http_code}' --cacert "$T/ca/ca.crt" --cert "$T/ca/alice.crt" --key "$T/ca/alice.key" "$LEADER_API/v1/feedback")
[ "$OLD_GET" = "404" ] || { echo "FAIL: retired GET /v1/feedback expected 404 got $OLD_GET"; exit 1; }
FB_LEDGER="$T/feedback-ledger"
mkdir -p "$FB_LEDGER"
FB_RECEIPT=$("$B/relay-ctl" feedback --ledger "$FB_LEDGER" --from alice --category perf --severity high \
  --title "reduce state payload" --body "support incremental state diffs")
FB_ID=$(printf '%s' "$FB_RECEIPT" | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d.get("ok") is True; print(d["id"])')
FB_PATH=$(printf '%s' "$FB_RECEIPT" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["path"])')
[ "$FB_ID" = "0001" ] || { echo "FAIL: expected ledger record 0001, got $FB_ID ($FB_RECEIPT)"; exit 1; }
[ -f "$FB_PATH" ] || { echo "FAIL: ledger record missing at $FB_PATH"; exit 1; }
"$B/relay-ctl" feedback --ledger "$FB_LEDGER" --show "$FB_ID" > "$T/fb-readback.md"
cmp -s "$FB_PATH" "$T/fb-readback.md" || { echo "FAIL: feedback ledger readback differs from durable record"; exit 1; }
grep -Fq 'id: "0001"' "$T/fb-readback.md" || { echo "FAIL: feedback readback missing record id"; exit 1; }
grep -Fq 'title: "reduce state payload"' "$T/fb-readback.md" || { echo "FAIL: feedback readback missing title"; exit 1; }
grep -Fq 'support incremental state diffs' "$T/fb-readback.md" || { echo "FAIL: feedback readback missing body"; exit 1; }
grep -q '\[0001\](0001-' "$FB_LEDGER/README.md" || { echo "FAIL: ledger index missing record 0001"; exit 1; }
METRICS=$(curl -s -m 4 -b "$JAR" "$WEB/api/metrics")
case "$METRICS" in *'"message_body_bytes"'*'"feedback_total":0'*'"raft_propose"'*'"raft_read_index"'*) ;; *) echo "FAIL: metrics missing expected fields: $METRICS"; exit 1;; esac
# pending count excludes actively running (leased) tasks so idle slots do not
# show "queued N" for in-flight work or double-subtract in todo-scheduler.
python3 - "$WEB" "$JAR" "$LEADER_API" "$T/ca" <<'PY'
import sys, json, ssl, http.client, urllib.request
from urllib.parse import urlsplit
u = urlsplit(sys.argv[1]); base = u.path.rstrip('/')
leader_api = sys.argv[3].rstrip('/')
ca_dir = sys.argv[4]
token = ''
for line in open(sys.argv[2]):
    parts = line.rstrip('\n').split('\t')
    if len(parts) >= 7 and parts[5] == 'relay_sess':
        token = parts[6]
ctx = ssl.create_default_context(cafile=f"{ca_dir}/ca.crt")
ctx.load_cert_chain(f"{ca_dir}/alice.crt", f"{ca_dir}/alice.key")
ctx.check_hostname = False
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), urllib.request.HTTPSHandler(context=ctx))
def api(method, path, body=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(leader_api + path, data=data, method=method)
    if data is not None: req.add_header('Content-Type', 'application/json')
    with opener.open(req, timeout=5) as r:
        return json.loads(r.read().decode() or '{}')
def web_get(path):
    conn = http.client.HTTPConnection(u.hostname, u.port, timeout=5)
    conn.request('GET', base + path, headers={'Cookie': 'relay_sess=' + token})
    r = conn.getresponse()
    return json.loads(r.read().decode() or '{}')
def pending_of(name):
    s = next(a['pending'] for a in web_get('/api/state')['agents'] if a['name'] == name)
    p = next(a['pending'] for a in api('GET', '/v1/pulse')['agents'] if a['name'] == name)
    ag = next(a['pending'] for a in api('GET', '/v1/agents')['agents'] if a['name'] == name)
    assert s == p == ag, (s, p, ag)
    return s

# Refresh alice presence so she appears in /v1/pulse
api('GET', '/v1/agents/alice/poll?wait=0&max=0')
base_p = pending_of('alice')
sent = api('POST', '/v1/messages', {'from': 'alice', 'to': ['@alice'], 'kind': 'task', 'body': 'pending slot accounting probe'})
tid = sent['id']
assert pending_of('alice') == base_p + 1, f'queued task must increment pending: {pending_of("alice")} vs {base_p + 1}'
api('POST', '/v1/agents/alice/claim', {'id': tid, 'lease_ms': 60000})
assert pending_of('alice') == base_p, f'claimed running task must not count as pending: {pending_of("alice")} vs {base_p}'
api('POST', '/v1/agents/alice/release', {'id': tid})
assert pending_of('alice') == base_p + 1, f'released task must return to pending: {pending_of("alice")} vs {base_p + 1}'
api('POST', '/v1/agents/alice/claim', {'id': tid, 'lease_ms': 60000})
api('POST', '/v1/agents/alice/finish', {'id': tid, 'status': 'done'})
assert pending_of('alice') == base_p, f'finished task must not count as pending: {pending_of("alice")} vs {base_p}'
print('pending slot accounting ok: base', base_p, 'tid', tid)
PY
# logout invalidates session cookie
rc=$(curl -s -m 3 -b "$JAR" -o /dev/null -w '%{http_code}' -X POST "$WEB/api/auth/logout")
[ "$rc" = "200" ] || { echo "FAIL: logout expected 200 got $rc"; exit 1; }
rc=$(curl -s -m 3 -b "$JAR" -o /dev/null -w '%{http_code}' "$WEB/api/state")
[ "$rc" = "401" ] || { echo "FAIL: logged-out session expected 401 got $rc"; exit 1; }
# snapshot compaction happened (messages > snapshot_entries 4)
SNAP=$(echo "$STATE" | python3 -c 'import json,sys; print(json.load(sys.stdin)["cluster"]["snapshot"])')
echo "snapshot_index=$SNAP"
# login rate limit: 8 failures in the window => 429
for i in 1 2 3 4 5 6 7 8; do curl -s -m 3 -o /dev/null -X POST -d '{"code":"000000"}' "$WEB/api/auth/login"; done
rc=$(curl -s -m 3 -o /dev/null -w '%{http_code}' -X POST -d '{"code":"000000"}' "$WEB/api/auth/login")
[ "$rc" = "429" ] || { echo "FAIL: login rate limit expected 429 got $rc"; exit 1; }
echo "OK: OTP login/401/429/logout/close(410, idempotent)/mTLS identity/CN-spoof/shutdown-acl/forwarding/validation/headers passed"
