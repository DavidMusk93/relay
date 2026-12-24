#!/usr/bin/env bash
# Install one systemd instance per relay agent loop so "offline" cannot happen
# because a loop decided to exit after an idle window.
#
#   WORKDIR=/srv/relay SERVER=https://127.0.0.1:8791/team PKIDIR=/etc/relay/pki \
#   AGENTS="agy-dev pi-go pi-od" deploy/install-agent-loops.sh
#
# Defaults: LOOP_BIN=$WORKDIR/rs/relay-loop/target/release/relay-loop,
# AGENT_UNIT=relay-loop@.service, TURN_TIMEOUT=600, TURN_CAP=3600,
# PROGRESS_SECS=10. The runner PATH is resolved from `pi` / `agy` at install
# time, because systemd's default PATH does not include user tool directories.
set -euo pipefail

WORKDIR="${WORKDIR:?set WORKDIR to the relay checkout}"
SERVER="${SERVER:?set SERVER to the agent API base, e.g. https://node:8791/team}"
PKIDIR="${PKIDIR:?set PKIDIR to the directory holding ca.crt and <agent>.crt/.key}"
AGENTS="${AGENTS:?set AGENTS to a space separated list, e.g. 'agy-dev pi-go pi-od'}"
LOOP_BIN="${LOOP_BIN:-$WORKDIR/rs/relay-loop/target/release/relay-loop}"
UNIT_DIR="${UNIT_DIR:-/etc/systemd/system}"
UNIT_NAME="${UNIT_NAME:-relay-loop@.service}"
TURN_TIMEOUT="${TURN_TIMEOUT:-}"
TURN_CAP="${TURN_CAP:-}"
PROGRESS_SECS="${PROGRESS_SECS:-}"

[ -x "$LOOP_BIN" ] || { echo "loop binary not executable: $LOOP_BIN" >&2; exit 1; }
[ -d "$WORKDIR/examples/harness" ] || { echo "no harness dir under $WORKDIR" >&2; exit 1; }

runner_dirs=()
for bin in pi agy; do
  if p="$(command -v "$bin" 2>/dev/null)"; then runner_dirs+=("$(dirname "$p")"); fi
done
RUNNER_PATH="$(printf '%s\n' "${runner_dirs[@]}" /usr/local/sbin /usr/local/bin /usr/sbin /usr/bin /sbin /bin \
  | awk 'NF && !seen[$0]++' | paste -sd: -)"

unit="$UNIT_DIR/$UNIT_NAME"
mkdir -p "$UNIT_DIR"
if [ -f "$unit" ]; then cp -p "$unit" "$unit.bak.$(date +%Y%m%d-%H%M%S)"; fi
tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
EXTRA_BUDGET_FLAGS=""
[ -n "$TURN_TIMEOUT" ] && EXTRA_BUDGET_FLAGS="$EXTRA_BUDGET_FLAGS --turn-timeout $TURN_TIMEOUT"
[ -n "$TURN_CAP" ] && EXTRA_BUDGET_FLAGS="$EXTRA_BUDGET_FLAGS --turn-cap $TURN_CAP"
[ -n "$PROGRESS_SECS" ] && EXTRA_BUDGET_FLAGS="$EXTRA_BUDGET_FLAGS --progress-secs $PROGRESS_SECS"
cat > "$tmp" <<UNIT
[Unit]
Description=Relay agent loop %i
After=network-online.target relayd.service
Wants=network-online.target

[Service]
Type=simple
WorkingDirectory=$WORKDIR
Environment=PATH=$RUNNER_PATH
ExecStart=$LOOP_BIN --harness $WORKDIR/examples/harness/%i.harness \\
  --server $SERVER --ca $PKIDIR/ca.crt --cert $PKIDIR/%i.crt --key $PKIDIR/%i.key \\
  --max-turns 0 --idle-exit 0 --wait-kickoff 0$EXTRA_BUDGET_FLAGS \\
  --log-file $WORKDIR/.tmp/logs/%i.log
Restart=always
RestartSec=3
TimeoutStopSec=30

[Install]
WantedBy=multi-user.target
UNIT
# systemd does not accept backslash continuations inside ExecStart values;
# join them into one line.
awk 'BEGIN { joined = "" } /\\$/ { sub(/[[:space:]]*\\$/, ""); joined = joined $0 " "; next } { print (joined == "" ? $0 : joined $0); joined = "" }' "$tmp" > "$tmp.joined"
install -m 644 "$tmp.joined" "$unit"
systemctl daemon-reload

tmpl="${UNIT_NAME%.service}"
tmpl="${tmpl%@}"
for a in $AGENTS; do
  systemctl enable "$tmpl@$a" >/dev/null 2>&1 || true
  systemctl restart "$tmpl@$a"
done
sleep 2
rc=0
for a in $AGENTS; do
  state=$(systemctl is-active "$tmpl@$a" || true)
  printf '%-10s %s\n' "$a" "$state"
  [ "$state" = active ] || rc=1
done
if [ $rc -ne 0 ]; then
  for a in $AGENTS; do
    echo "--- $a"; journalctl -u "$tmpl@$a" -n 10 --no-pager 2>/dev/null || true
  done
  exit 1
fi

# `is-active` only proves a process exists. A loop keeps the inode it started
# from, so a replaced binary or a partial restart leaves old behaviour running
# behind a green unit state; verify runtime identity (sha256, start time,
# capability marker) for every unit this script just started.
script_dir=$(cd "$(dirname "$0")" && pwd)
unit_args=()
for a in $AGENTS; do unit_args+=(--unit "$tmpl@$a.service"); done
if ! "$script_dir/verify-agent-runtime.sh" "${unit_args[@]}"; then
  echo "runtime identity gate failed; the installed binary is not what the loops run" >&2
  exit 1
fi

# A deploy-time check only covers the moment of deploy. Drift happens later:
# an operator replaces the binary by hand, one instance gets restarted alone, or
# a stale inode keeps answering. Install the gate next to a timer so the host
# re-verifies every five minutes and a red state lands in `systemctl --failed`.
install -d -m 0755 /usr/local/sbin
install -m 0755 "$script_dir/verify-agent-runtime.sh" /usr/local/sbin/relay-verify-agent-runtime.sh
install -m 0644 "$script_dir/relay-agent-runtime-identity.service" "$UNIT_DIR/relay-agent-runtime-identity.service"
install -m 0644 "$script_dir/relay-agent-runtime-identity.timer" "$UNIT_DIR/relay-agent-runtime-identity.timer"
systemctl daemon-reload
systemctl enable --now relay-agent-runtime-identity.timer >/dev/null 2>&1 || true

echo "installed $unit and started: $AGENTS"
echo "runtime identity gate armed: relay-agent-runtime-identity.timer (every 5 min)"
