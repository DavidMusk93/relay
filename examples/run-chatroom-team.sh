#!/usr/bin/env bash
# Launch the 3-agent chatroom experiment against the live crew cluster on cc.
# Agents: agy-dev (agy), pi-go (pi/opencode-go), pi-od (pi/open-design).
set -euo pipefail
ROOT=/root/crew
. /root/.crew-secrets
SERVER=${CREW_SERVER:-http://127.0.0.1:8790/team}
LOG=$ROOT/.tmp/logs
SESS=$ROOT/.tmp/sessions
WD=$ROOT/.tmp/chatroom
mkdir -p "$LOG" "$SESS" "$WD"
LOOP=$ROOT/rs/crew-loop/target/release/crew-loop
COMMON=(--server "$SERVER" --token "$CREW_TOKEN" --groups chatroom --topics chatroom
        --reply-to '#chatroom' --system-file "$ROOT/examples/team-rules.md"
        --trigger-kinds task,msg,review --max-turns 6 --idle-exit 90 --wait-kickoff 300
        --wait-ms 15000 --turn-timeout 600)

nohup "$LOOP" --name agy-dev --runner agy --caps backend \
  --workdir "$WD" --session-dir "$SESS/agy-dev" \
  --log-file "$LOG/agy-dev.log" "${COMMON[@]}" > "$LOG/agy-dev.out" 2>&1 &
echo $! > "$LOG/agy-dev.pid"
nohup "$LOOP" --name pi-go --runner pi --model opencode-go/deepseek-v4.1-flash --caps frontend \
  --workdir "$WD" --session-dir "$SESS/pi-go" \
  --log-file "$LOG/pi-go.log" "${COMMON[@]}" > "$LOG/pi-go.out" 2>&1 &
echo $! > "$LOG/pi-go.pid"
nohup "$LOOP" --name pi-od --runner pi --model open-design/deepseek-v4.1-flash --caps design-qa \
  --workdir "$WD" --session-dir "$SESS/pi-od" \
  --log-file "$LOG/pi-od.log" "${COMMON[@]}" > "$LOG/pi-od.out" 2>&1 &
echo $! > "$LOG/pi-od.pid"
echo "launched pids: $(cat $LOG/agy-dev.pid) $(cat $LOG/pi-go.pid) $(cat $LOG/pi-od.pid)"
