#!/usr/bin/env bash
# Deploy crewd over mTLS (Raft 9790, API 8791, web 127.0.0.1:8790) to three hosts.
# Deployment-specific values are kept outside git; see deploy/nodes.conf for keys.
# Idempotent: certificates, OTP secret, ostore tokens and binary replacement are reused.
# Usage: deploy/deploy.sh [--skip-firewall]
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
LOCAL_CONF=${CREW_DEPLOY_CONF:-}
if [ -z "$LOCAL_CONF" ]; then
  if [ -f "$ROOT/.tmp/deploy.local.conf" ]; then LOCAL_CONF="$ROOT/.tmp/deploy.local.conf"
  elif [ -f /root/.crew-deploy.conf ]; then LOCAL_CONF=/root/.crew-deploy.conf
  fi
fi
if [ -n "$LOCAL_CONF" ] && [ -f "$LOCAL_CONF" ]; then . "$LOCAL_CONF"; else . "$HERE/nodes.conf"; fi
: "${NODES_SPEC:?NODES_SPEC is required; copy deploy/nodes.conf to a local config file}"
SKIP_FW=0
[ "${1:-}" = "--skip-firewall" ] && SKIP_FW=1

BIN_DIR=${BIN_DIR:-$ROOT/build/zig}
[ -x "$BIN_DIR/crewd" ] && [ -x "$BIN_DIR/crew-ctl" ] || { echo "missing zig release binaries in $BIN_DIR (run make release)"; exit 1; }

SSH_NODE2=${SSH_NODE2:-node-2}
SSH_NODE3=${SSH_NODE3:-node-3}
OTPDIR=${OTPDIR:-/var/lib/crew/otp-enroll}
SAN="DNS:mailbox,DNS:localhost,IP:127.0.0.1${SAN_EXTRA:+,$SAN_EXTRA}"
NODE1_OSTORE_URL=${NODE1_OSTORE_URL:-http://127.0.0.1:8781}
NODE2_OSTORE_URL=${NODE2_OSTORE_URL:-http://127.0.0.1:8783}
NODE3_OSTORE_URL=${NODE3_OSTORE_URL:-http://127.0.0.1:8783}
NODE1_OSTORE_ENV_FILE=${NODE1_OSTORE_ENV_FILE:-/etc/ostore.env}
NODE2_OSTORE_ENV_FILE=${NODE2_OSTORE_ENV_FILE:-/etc/ostore-worker.env}
NODE3_OSTORE_ENV_FILE=${NODE3_OSTORE_ENV_FILE:-/etc/ostore-worker.env}
CLUSTER_IPS=${CLUSTER_IPS:-}

PKI=/etc/crew/pki
umask 077
mkdir -p "$PKI" "$OTPDIR" /var/lib/crew
[ -f "$PKI/ca.crt" ] || "$BIN_DIR/crew-ctl" ca --dir "$PKI"
for n in 1 2 3; do
  [ -f "$PKI/node-$n.crt" ] || "$BIN_DIR/crew-ctl" issue-node --dir "$PKI" --name "node-$n"
  [ -f "$PKI/node-$n-api.crt" ] || "$BIN_DIR/crew-ctl" issue-mailbox --dir "$PKI" --name "node-$n" --san "$SAN"
done
if [ ! -f "$OTPDIR/secret" ]; then
  "$BIN_DIR/crew-ctl" otp-init --secret-file "$OTPDIR/secret" > "$OTPDIR/otpauth.txt"
fi
chmod 700 "$PKI" "$OTPDIR"; chmod 600 "$PKI"/*.key "$OTPDIR/secret" "$OTPDIR/otpauth.txt"
umask 022

NODE1_OSTORE_TOKEN=$(grep -oP '^OSTORE_TOKEN=\K.*' "$NODE1_OSTORE_ENV_FILE")
NODE2_OSTORE_TOKEN=$(ssh -o BatchMode=yes "$SSH_NODE2" "grep -oP '^OSTORE_TOKEN=\K.*' '$NODE2_OSTORE_ENV_FILE'")
NODE3_OSTORE_TOKEN=$(ssh -o BatchMode=yes "$SSH_NODE3" "grep -oP '^OSTORE_TOKEN=\K.*' '$NODE3_OSTORE_ENV_FILE'")
PREFIX_BASE="crew/v2"

write_env() { # id url token
  cat <<ENV
CREW_ID=$1
CREW_NODES="$NODES_SPEC"
CREW_PKI=/etc/crew/pki
CREW_OTP_FILE=/etc/crew/totp.secret
CREW_SESSION_FILE=/var/lib/crew/sessions
CREW_STORE_KIND=ostore
CREW_OSTORE_URL=$2
CREW_OSTORE_TOKEN=$3
CREW_OSTORE_PREFIX=$PREFIX_BASE/node$1
ENV
}

install_local() {
  local id=$1 url=$2 tok=$3
  install -d -m 0755 /opt/crew/bin /opt/crew/web
  install -m 0755 "$BIN_DIR/crewd" /opt/crew/bin/crewd.new && mv -f /opt/crew/bin/crewd.new /opt/crew/bin/crewd
  install -m 0755 "$BIN_DIR/crew-ctl" /opt/crew/bin/crew-ctl.new && mv -f /opt/crew/bin/crew-ctl.new /opt/crew/bin/crew-ctl
  install -m 0755 "$HERE/run-crewd.sh" /opt/crew/bin/run-crewd.sh.new && mv -f /opt/crew/bin/run-crewd.sh.new /opt/crew/bin/run-crewd.sh
  install -m 0644 "$ROOT/web/index.html" /opt/crew/web/index.html
  install -m 0644 "$HERE/crewd.service" /etc/systemd/system/crewd.service
  install -d -m 0700 "$PKI"
  chmod 600 "$PKI"/ca.crt "$PKI"/node-$id.crt "$PKI"/node-$id.key "$PKI"/node-$id-api.crt "$PKI"/node-$id-api.key
  install -d -m 0700 /etc/crew
  install -m 0600 "$OTPDIR/secret" /etc/crew/totp.secret
  umask 077; write_env "$id" "$url" "$tok" > /etc/crew.env; chmod 600 /etc/crew.env; umask 022
  systemctl daemon-reload
  systemctl enable crewd >/dev/null 2>&1 || true
  systemctl restart crewd
  sleep 0.6
  systemctl is-active --quiet crewd && echo "local node $id: crewd active"
}

install_remote() {
  local host=$1 id=$2 url=$3 tok=$4
  ssh -o BatchMode=yes "$host" "install -d -m 0755 /opt/crew/bin /opt/crew/web; install -d -m 0700 /etc/crew/pki /var/lib/crew"
  scp -q -o BatchMode=yes "$BIN_DIR/crewd" "$host:/opt/crew/bin/crewd.new"
  scp -q -o BatchMode=yes "$BIN_DIR/crew-ctl" "$host:/opt/crew/bin/crew-ctl.new"
  scp -q -o BatchMode=yes "$HERE/run-crewd.sh" "$host:/opt/crew/bin/run-crewd.sh.new"
  scp -q -o BatchMode=yes "$ROOT/web/index.html" "$host:/opt/crew/web/index.html"
  scp -q -o BatchMode=yes "$HERE/crewd.service" "$host:/etc/systemd/system/crewd.service"
  scp -q -o BatchMode=yes "$PKI/ca.crt" "$host:/etc/crew/pki/ca.crt"
  for f in node-$id.crt node-$id.key node-$id-api.crt node-$id-api.key; do
    scp -q -o BatchMode=yes "$PKI/$f" "$host:/etc/crew/pki/$f"
  done
  scp -q -o BatchMode=yes "$OTPDIR/secret" "$host:/etc/crew/totp.secret"
  umask 077; write_env "$id" "$url" "$tok" > "/tmp/crew.env.$id"; umask 022
  scp -q -o BatchMode=yes "/tmp/crew.env.$id" "$host:/etc/crew.env"; rm -f "/tmp/crew.env.$id"
  ssh -o BatchMode=yes "$host" "chmod 755 /opt/crew/bin/crewd.new /opt/crew/bin/crew-ctl.new /opt/crew/bin/run-crewd.sh.new; \
mv -f /opt/crew/bin/crewd.new /opt/crew/bin/crewd; mv -f /opt/crew/bin/crew-ctl.new /opt/crew/bin/crew-ctl; mv -f /opt/crew/bin/run-crewd.sh.new /opt/crew/bin/run-crewd.sh; \
chmod 600 /etc/crew.env /etc/crew/totp.secret /etc/crew/pki/*.key; systemctl daemon-reload; systemctl enable crewd >/dev/null 2>&1 || true; systemctl restart crewd; sleep 0.6; \
systemctl is-active --quiet crewd && echo 'remote $host node $id: crewd active'"
}

setup_firewall() {
  [ -n "$CLUSTER_IPS" ] || { echo "CLUSTER_IPS empty; skipping firewall rules"; return 0; }
  for host in "$SSH_NODE2" "$SSH_NODE3"; do
    ssh -o BatchMode=yes "$host" "set -e
for port in 9790; do
  iptables -C INPUT -s 127.0.0.1/32 -p tcp --dport \$port -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s 127.0.0.1/32 -p tcp --dport \$port -j ACCEPT
  for ip in $CLUSTER_IPS; do
    iptables -C INPUT -s \$ip -p tcp --dport \$port -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s \$ip -p tcp --dport \$port -j ACCEPT
  done
  iptables -C INPUT -p tcp --dport \$port -j DROP 2>/dev/null || iptables -A INPUT -p tcp --dport \$port -j DROP
done" >/dev/null
  done
  for port in 9790; do
    iptables -C INPUT -s 127.0.0.1/32 -p tcp --dport "$port" -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s 127.0.0.1/32 -p tcp --dport "$port" -j ACCEPT
    for ip in $CLUSTER_IPS; do
      iptables -C INPUT -s "$ip" -p tcp --dport "$port" -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s "$ip" -p tcp --dport "$port" -j ACCEPT
    done
    iptables -C INPUT -p tcp --dport "$port" -j DROP 2>/dev/null || iptables -A INPUT -p tcp --dport "$port" -j DROP
  done
}

install_local 1 "$NODE1_OSTORE_URL" "$NODE1_OSTORE_TOKEN"
install_remote "$SSH_NODE2" 2 "$NODE2_OSTORE_URL" "$NODE2_OSTORE_TOKEN"
install_remote "$SSH_NODE3" 3 "$NODE3_OSTORE_URL" "$NODE3_OSTORE_TOKEN"
[ "$SKIP_FW" = 1 ] || setup_firewall
sleep 3
echo "--- cluster health (web listener on 127.0.0.1:8790)"
echo "node-1: $(curl -s -m 3 http://127.0.0.1:8790/team/healthz)"
echo "node-2: $(ssh -o BatchMode=yes "$SSH_NODE2" 'curl -s -m 3 http://127.0.0.1:8790/team/healthz')"
echo "node-3: $(ssh -o BatchMode=yes "$SSH_NODE3" 'curl -s -m 3 http://127.0.0.1:8790/team/healthz')"
echo "OTP enrollment file: $OTPDIR/otpauth.txt (0600, operator only)"
