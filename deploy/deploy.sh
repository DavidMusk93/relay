#!/usr/bin/env bash
# Deploy relayd over mTLS (Raft 9790, API 8791, web 127.0.0.1:8790) to three hosts.
# Deployment-specific values are kept outside git; see deploy/nodes.conf for keys.
# Idempotent: certificates, OTP secret, ostore tokens and binary replacement are reused.
# Usage: deploy/deploy.sh [--skip-firewall]
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
LOCAL_CONF=${RELAY_DEPLOY_CONF:-}
if [ -z "$LOCAL_CONF" ]; then
  if [ -f "$ROOT/.tmp/deploy.local.conf" ]; then LOCAL_CONF="$ROOT/.tmp/deploy.local.conf"
  elif [ -f /root/.relay-deploy.conf ]; then LOCAL_CONF=/root/.relay-deploy.conf
  fi
fi
if [ -n "$LOCAL_CONF" ] && [ -f "$LOCAL_CONF" ]; then . "$LOCAL_CONF"; else . "$HERE/nodes.conf"; fi
: "${NODES_SPEC:?NODES_SPEC is required; copy deploy/nodes.conf to a local config file}"
SKIP_FW=0
[ "${1:-}" = "--skip-firewall" ] && SKIP_FW=1

BIN_DIR=${BIN_DIR:-$ROOT/build/zig}
[ -x "$BIN_DIR/relayd" ] && [ -x "$BIN_DIR/relay-ctl" ] || { echo "missing zig release binaries in $BIN_DIR (run make release)"; exit 1; }

SSH_NODE2=${SSH_NODE2:-node-2}
SSH_NODE3=${SSH_NODE3:-node-3}
OTPDIR=${OTPDIR:-/var/lib/relay/otp-enroll}
SAN="DNS:mailbox,DNS:localhost,IP:127.0.0.1${SAN_EXTRA:+,$SAN_EXTRA}"
NODE1_OSTORE_URL=${NODE1_OSTORE_URL:-http://127.0.0.1:8781}
NODE2_OSTORE_URL=${NODE2_OSTORE_URL:-http://127.0.0.1:8783}
NODE3_OSTORE_URL=${NODE3_OSTORE_URL:-http://127.0.0.1:8783}
NODE1_OSTORE_ENV_FILE=${NODE1_OSTORE_ENV_FILE:-/etc/ostore.env}
NODE2_OSTORE_ENV_FILE=${NODE2_OSTORE_ENV_FILE:-/etc/ostore-worker.env}
NODE3_OSTORE_ENV_FILE=${NODE3_OSTORE_ENV_FILE:-/etc/ostore-worker.env}
CLUSTER_IPS=${CLUSTER_IPS:-}

PKI=/etc/relay/pki
umask 077
mkdir -p "$PKI" "$OTPDIR" /var/lib/relay
[ -f "$PKI/ca.crt" ] || "$BIN_DIR/relay-ctl" ca --dir "$PKI"
for n in 1 2 3; do
  [ -f "$PKI/node-$n.crt" ] || "$BIN_DIR/relay-ctl" issue-node --dir "$PKI" --name "node-$n"
  [ -f "$PKI/node-$n-api.crt" ] || "$BIN_DIR/relay-ctl" issue-mailbox --dir "$PKI" --name "node-$n" --san "$SAN"
done
if [ ! -f "$OTPDIR/secret" ]; then
  "$BIN_DIR/relay-ctl" otp-init --secret-file "$OTPDIR/secret" > "$OTPDIR/otpauth.txt"
fi
chmod 700 "$PKI" "$OTPDIR"; chmod 600 "$PKI"/*.key "$OTPDIR/secret" "$OTPDIR/otpauth.txt"
umask 022

NODE1_OSTORE_TOKEN=$(grep -oP '^OSTORE_TOKEN=\K.*' "$NODE1_OSTORE_ENV_FILE")
NODE2_OSTORE_TOKEN=$(ssh -o BatchMode=yes "$SSH_NODE2" "grep -oP '^OSTORE_TOKEN=\K.*' '$NODE2_OSTORE_ENV_FILE'")
NODE3_OSTORE_TOKEN=$(ssh -o BatchMode=yes "$SSH_NODE3" "grep -oP '^OSTORE_TOKEN=\K.*' '$NODE3_OSTORE_ENV_FILE'")
PREFIX_BASE="relay/v2"

write_env() { # id url token
  cat <<ENV
RELAY_ID=$1
RELAY_NODES="$NODES_SPEC"
RELAY_PKI=/etc/relay/pki
RELAY_OTP_FILE=/etc/relay/totp.secret
RELAY_SESSION_FILE=/var/lib/relay/sessions
RELAY_STORE_KIND=ostore
RELAY_OSTORE_URL=$2
RELAY_OSTORE_TOKEN=$3
RELAY_OSTORE_PREFIX=$PREFIX_BASE/node$1
ENV
}

install_local() {
  local id=$1 url=$2 tok=$3
  install -d -m 0755 /opt/relay/bin /opt/relay/web
  install -m 0755 "$BIN_DIR/relayd" /opt/relay/bin/relayd.new && mv -f /opt/relay/bin/relayd.new /opt/relay/bin/relayd
  install -m 0755 "$BIN_DIR/relay-ctl" /opt/relay/bin/relay-ctl.new && mv -f /opt/relay/bin/relay-ctl.new /opt/relay/bin/relay-ctl
  install -m 0755 "$HERE/run-relayd.sh" /opt/relay/bin/run-relayd.sh.new && mv -f /opt/relay/bin/run-relayd.sh.new /opt/relay/bin/run-relayd.sh
  install -m 0755 "$HERE/fetch-doc.sh" /opt/relay/bin/fetch-doc.new && mv -f /opt/relay/bin/fetch-doc.new /opt/relay/bin/fetch-doc
  # The web root is the built tree: index.html, style.css, app.js, lib/*.js.
  install -d -m 0755 /opt/relay/web.new
  cp -a "$ROOT/web/dist/." /opt/relay/web.new/
  [ -f /opt/relay/web/delivery-dags.json ] && cp -a /opt/relay/web/delivery-dags.json /opt/relay/web.new/delivery-dags.json || true
  rm -rf /opt/relay/web.old && { [ -d /opt/relay/web ] && mv /opt/relay/web /opt/relay/web.old || true; }
  mv /opt/relay/web.new /opt/relay/web && chmod -R a+rX /opt/relay/web
  install -m 0644 "$HERE/relayd.service" /etc/systemd/system/relayd.service
  install -d -m 0700 "$PKI"
  chmod 600 "$PKI"/ca.crt "$PKI"/node-$id.crt "$PKI"/node-$id.key "$PKI"/node-$id-api.crt "$PKI"/node-$id-api.key
  install -d -m 0700 /etc/relay
  install -m 0600 "$OTPDIR/secret" /etc/relay/totp.secret
  umask 077; write_env "$id" "$url" "$tok" > /etc/relay.env; chmod 600 /etc/relay.env; umask 022
  systemctl daemon-reload
  systemctl enable relayd >/dev/null 2>&1 || true
  systemctl restart relayd
  sleep 0.6
  systemctl is-active --quiet relayd && echo "local node $id: relayd active"
}

install_remote() {
  local host=$1 id=$2 url=$3 tok=$4
  ssh -o BatchMode=yes "$host" "install -d -m 0755 /opt/relay/bin /opt/relay/web; install -d -m 0700 /etc/relay/pki /var/lib/relay"
  scp -q -o BatchMode=yes "$BIN_DIR/relayd" "$host:/opt/relay/bin/relayd.new"
  scp -q -o BatchMode=yes "$BIN_DIR/relay-ctl" "$host:/opt/relay/bin/relay-ctl.new"
  scp -q -o BatchMode=yes "$HERE/run-relayd.sh" "$host:/opt/relay/bin/run-relayd.sh.new"
  ssh -o BatchMode=yes "$host" "rm -rf /opt/relay/web.new && install -d -m 0755 /opt/relay/web.new"
  scp -q -r -o BatchMode=yes "$ROOT/web/dist/." "$host:/opt/relay/web.new/"
  ssh -o BatchMode=yes "$host" "[ -f /opt/relay/web/delivery-dags.json ] && cp -a /opt/relay/web/delivery-dags.json /opt/relay/web.new/delivery-dags.json || true; rm -rf /opt/relay/web.old; { [ -d /opt/relay/web ] && mv /opt/relay/web /opt/relay/web.old || true; }; mv /opt/relay/web.new /opt/relay/web; chmod -R a+rX /opt/relay/web"
  scp -q -o BatchMode=yes "$HERE/relayd.service" "$host:/etc/systemd/system/relayd.service"
  scp -q -o BatchMode=yes "$PKI/ca.crt" "$host:/etc/relay/pki/ca.crt"
  for f in node-$id.crt node-$id.key node-$id-api.crt node-$id-api.key; do
    scp -q -o BatchMode=yes "$PKI/$f" "$host:/etc/relay/pki/$f"
  done
  scp -q -o BatchMode=yes "$OTPDIR/secret" "$host:/etc/relay/totp.secret"
  umask 077; write_env "$id" "$url" "$tok" > "/tmp/relay.env.$id"; umask 022
  scp -q -o BatchMode=yes "/tmp/relay.env.$id" "$host:/etc/relay.env"; rm -f "/tmp/relay.env.$id"
  ssh -o BatchMode=yes "$host" "chmod 755 /opt/relay/bin/relayd.new /opt/relay/bin/relay-ctl.new /opt/relay/bin/run-relayd.sh.new; \
mv -f /opt/relay/bin/relayd.new /opt/relay/bin/relayd; mv -f /opt/relay/bin/relay-ctl.new /opt/relay/bin/relay-ctl; mv -f /opt/relay/bin/run-relayd.sh.new /opt/relay/bin/run-relayd.sh; \
chmod 600 /etc/relay.env /etc/relay/totp.secret /etc/relay/pki/*.key; systemctl daemon-reload; systemctl enable relayd >/dev/null 2>&1 || true; systemctl restart relayd; sleep 0.6; \
systemctl is-active --quiet relayd && echo 'remote $host node $id: relayd active'"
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
