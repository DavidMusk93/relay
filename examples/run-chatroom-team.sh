#!/usr/bin/env bash
# Launch the 3-agent chatroom experiment over the mTLS mailbox API.
# Certificates come from the crew PKI (crew-ctl issue-agent); set CREW_CA/CREW_CERT_DIR/CREW_SERVER.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
SERVER=${CREW_SERVER:-https://127.0.0.1:8791/team}
PKI=${CREW_CERT_DIR:-/etc/crew/agents}
CA=${CREW_CA:-/etc/crew/pki/ca.crt}
LOG=$ROOT/.tmp/logs; SESS=$ROOT/.tmp/sessions; WD=$ROOT/.tmp/chatroom
mkdir -p "$LOG" "$SESS" "$WD"
LOOP=$ROOT/rs/crew-loop/target/release/crew-loop
for h in agy-dev pi-go pi-od; do
  nohup "$LOOP" --harness "examples/harness/$h.harness" \
    --server "$SERVER" --ca "$CA" --cert "$PKI/$h.crt" --key "$PKI/$h.key" \
    --log-file "$LOG/$h.log" > "$LOG/$h.out" 2>&1 &
  echo $! > "$LOG/$h.pid"
done
echo "launched pids: $(cat $LOG/agy-dev.pid) $(cat $LOG/pi-go.pid) $(cat $LOG/pi-od.pid)"
