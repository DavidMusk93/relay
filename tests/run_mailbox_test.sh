#!/usr/bin/env bash
# Three-node crewd with mTLS raft + mTLS agent API + OTP web API (file store).
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
B=$ROOT/build
T=$ROOT/.tmp/mailbox-test
rm -rf "$T"; mkdir -p "$T"
OUT=$( { "$B/crew-ctl" ca --dir "$T/ca"; for n in node-1 node-2 node-3; do "$B/crew-ctl" issue-node --dir "$T/ca" --name $n; "$B/crew-ctl" issue-mailbox --dir "$T/ca" --name $n --san "DNS:mailbox,DNS:localhost,IP:127.0.0.1"; done; for a in alice bob carol; do "$B/crew-ctl" issue-agent --dir "$T/ca" --name $a; done; } 2>&1 ) || { echo "$OUT"; exit 1; }
OTP=$("$B/crew-ctl" otp-init --secret-file "$T/totp.secret" | sed -n 's/^secret: //p')
[ -n "$OTP" ] || { echo "otp-init failed"; exit 1; }
NODES="--node 1,127.0.0.1:19801,127.0.0.1:18811 --node 2,127.0.0.1:19802,127.0.0.1:18812 --node 3,127.0.0.1:19803,127.0.0.1:18813"
PIDS=(); cleanup(){ for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; wait 2>/dev/null || true; }; trap cleanup EXIT
for n in 1 2 3; do
  "$B/crewd" --id $n $NODES \
    --ca "$T/ca/ca.crt" --raft-cert "$T/ca/node-$n.crt" --raft-key "$T/ca/node-$n.key" \
    --api-cert "$T/ca/node-$n-api.crt" --api-key "$T/ca/node-$n-api.key" \
    --totp-secret-file "$T/totp.secret" --session-file "$T/sessions.$n" \
    --store file --data-dir "$T/data$n" --snapshot-entries 4 --base-path /team --web-root "$ROOT/web" \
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
"$B/test_mailbox" "$LEADER" "https://127.0.0.1:18811/team" "https://127.0.0.1:18812/team" "https://127.0.0.1:18813/team" "$T/ca"

# ---- web OTP flow via cloudflared-like plain listener on follower node ----
WEB="http://127.0.0.1:$((18800 + ((LEADER % 3) + 1)))/team"
JAR="$T/cookies.txt"
st=$(curl -s -m 3 "$WEB/api/auth/status")
case "$st" in *'"otp_configured":true'*) ;; *) echo "FAIL: otp status $st"; exit 1;; esac
code=$("$B/crew-ctl" otp-code --secret-file "$T/totp.secret")
# wrong code first
rc=$(curl -s -m 3 -o /dev/null -w '%{http_code}' -X POST -d '{"code":"000000"}' "$WEB/api/auth/login")
[ "$rc" = "401" ] || { echo "FAIL: bad OTP expected 401 got $rc"; exit 1; }
code=$("$B/crew-ctl" otp-code --secret-file "$T/totp.secret")
rc=$(curl -s -m 3 -c "$JAR" -o /dev/null -w '%{http_code}' -X POST -d "{\"code\":\"$code\"}" "$WEB/api/auth/login")
[ "$rc" = "200" ] || { echo "FAIL: OTP login expected 200 got $rc"; exit 1; }
echo "OTP login ok (follower $WEB forwarded to leader)"
# no cookie => 401
rc=$(curl -s -m 3 -o /dev/null -w '%{http_code}' "$WEB/api/state")
[ "$rc" = "401" ] || { echo "FAIL: /api/state without session expected 401 got $rc"; exit 1; }
STATE=$(curl -s -m 3 -b "$JAR" "$WEB/api/state")
case "$STATE" in *'"role":"leader"'*'"alice"'*'"chatroom"'*) ;; *) echo "FAIL: state missing data: ${STATE:0:200}"; exit 1;; esac
# web send as lead
curl -s -m 5 -b "$JAR" -X POST -d '{"from":"lead","to":["#chatroom"],"kind":"task","body":"web control message"}' "$WEB/api/messages" | grep -q '"ok":true' || { echo "FAIL: web send"; exit 1; }
# close bob: system messages + web receives shutdown; bob sees shutdown then 410
curl -s -m 5 -b "$JAR" -X POST -d '{}' "$WEB/api/agents/bob/close" | grep -q '"ok":true' || { echo "FAIL: close bob"; exit 1; }
sleep 0.3
POLL=$(curl -s -m 4 --cacert "$T/ca/ca.crt" --cert "$T/ca/bob.crt" --key "$T/ca/bob.key" "https://127.0.0.1:18811/team/v1/agents/bob/poll?wait=0&max=10")
case "$POLL" in *'"kind":"shutdown"'*) ;; *) echo "FAIL: bob shutdown not received: ${POLL:0:200}"; exit 1;; esac
IDS=$(echo "$POLL" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(",".join(str(m["id"]) for m in d["messages"]))')
curl -s -m 4 --cacert "$T/ca/ca.crt" --cert "$T/ca/bob.crt" --key "$T/ca/bob.key" -X POST -d "{\"ids\":[$IDS]}" "https://127.0.0.1:18811/team/v1/agents/bob/ack" >/dev/null
rc=$(curl -s -m 4 -o /dev/null -w '%{http_code}' --cacert "$T/ca/ca.crt" --cert "$T/ca/bob.crt" --key "$T/ca/bob.key" "https://127.0.0.1:18811/team/v1/agents/bob/poll?wait=0&max=10")
[ "$rc" = "410" ] || { echo "FAIL: closed bob poll expected 410 got $rc"; exit 1; }
# no client cert to mTLS API must fail at TLS layer
if curl -s -m 4 --cacert "$T/ca/ca.crt" -o /dev/null "https://127.0.0.1:18811/team/v1/state" 2>/dev/null; then
  echo "FAIL: mTLS API accepted connection without client cert"; exit 1
fi
# snapshot compaction happened (messages > snapshot_entries 4)
SNAP=$(echo "$STATE" | python3 -c 'import json,sys; print(json.load(sys.stdin)["cluster"]["snapshot"])')
echo "snapshot_index=$SNAP"
echo "OK: OTP web login/session/close + mTLS identity + web->leader forwarding + closed-agent 410 passed"
