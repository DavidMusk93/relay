#!/usr/bin/env bash
# Deploy crewd v2 (oar: mTLS raft, mTLS agent API on :8791, OTP web on 127.0.0.1:8790)
# to cc (local), cc2 and rn. Idempotent: certs, OTP secret, ostore tokens and
# zero-downtime binary replace (.new + mv) are all reused/atomic.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
. "$HERE/nodes.conf"
BIN_DIR=${BIN_DIR:-$ROOT/build/zig}
[ -x "$BIN_DIR/crewd" ] && [ -x "$BIN_DIR/crew-ctl" ] || { echo "missing zig release binaries in $BIN_DIR (run make release)"; exit 1; }

PKI=/etc/crew/pki
OTPDIR=/root/.crew-otp
SAN="DNS:mailbox,DNS:localhost,IP:127.0.0.1,IP:203.88.122.188,IP:113.20.5.130,IP:192.129.240.103"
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

CC_OSTORE_URL=http://127.0.0.1:8781
CC_OSTORE_TOKEN=$(grep -oP '^OSTORE_TOKEN=\K.*' /etc/ostore.env)
CC2_OSTORE_URL=http://127.0.0.1:8783
CC2_OSTORE_TOKEN=$(ssh -o BatchMode=yes cc2 "grep -oP '^OSTORE_TOKEN=\K.*' /etc/ostore-worker.env")
RN_OSTORE_URL=http://127.0.0.1:8783
RN_OSTORE_TOKEN=$(ssh -o BatchMode=yes rn "grep -oP '^OSTORE_TOKEN=\K.*' /etc/ostore-worker.env")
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
  umask 077; write_env "$id" "$url" "$tok" > /tmp/crew.env.$id; umask 022
  scp -q -o BatchMode=yes "/tmp/crew.env.$id" "$host:/etc/crew.env"; rm -f "/tmp/crew.env.$id"
  ssh -o BatchMode=yes "$host" "chmod 755 /opt/crew/bin/crewd.new /opt/crew/bin/crew-ctl.new /opt/crew/bin/run-crewd.sh.new; \
mv -f /opt/crew/bin/crewd.new /opt/crew/bin/crewd; mv -f /opt/crew/bin/crew-ctl.new /opt/crew/bin/crew-ctl; mv -f /opt/crew/bin/run-crewd.sh.new /opt/crew/bin/run-crewd.sh; \
chmod 600 /etc/crew.env /etc/crew/totp.secret /etc/crew/pki/*.key; systemctl daemon-reload; systemctl enable crewd >/dev/null 2>&1 || true; systemctl restart crewd; sleep 0.6; \
systemctl is-active --quiet crewd && echo 'remote $host node $id: crewd active'"
}

setup_firewall() {
  for host in cc2 rn; do
    ssh -o BatchMode=yes "$host" 'set -e
for port in 9790; do
  iptables -C INPUT -s 127.0.0.1/32 -p tcp --dport $port -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s 127.0.0.1/32 -p tcp --dport $port -j ACCEPT
  for ip in 203.88.122.188 113.20.5.130 192.129.240.103; do
    iptables -C INPUT -s $ip -p tcp --dport $port -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s $ip -p tcp --dport $port -j ACCEPT
  done
  iptables -C INPUT -p tcp --dport $port -j DROP 2>/dev/null || iptables -A INPUT -p tcp --dport $port -j DROP
done' >/dev/null
  done
  for port in 9790; do
    iptables -C INPUT -s 127.0.0.1/32 -p tcp --dport $port -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s 127.0.0.1/32 -p tcp --dport $port -j ACCEPT
    for ip in 203.88.122.188 113.20.5.130 192.129.240.103; do
      iptables -C INPUT -s $ip -p tcp --dport $port -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s $ip -p tcp --dport $port -j ACCEPT
    done
    iptables -C INPUT -p tcp --dport $port -j DROP 2>/dev/null || iptables -A INPUT -p tcp --dport $port -j DROP
  done
}

install_local 1 "$CC_OSTORE_URL" "$CC_OSTORE_TOKEN"
install_remote cc2 2 "$CC2_OSTORE_URL" "$CC2_OSTORE_TOKEN"
install_remote rn 3 "$RN_OSTORE_URL" "$RN_OSTORE_TOKEN"
setup_firewall
sleep 3
echo "--- cluster health (web listener on 127.0.0.1:8790)"
echo "cc : $(curl -s -m 3 http://127.0.0.1:8790/team/healthz)"
echo "cc2: $(ssh -o BatchMode=yes cc2 'curl -s -m 3 http://127.0.0.1:8790/team/healthz')"
echo "rn : $(ssh -o BatchMode=yes rn 'curl -s -m 3 http://127.0.0.1:8790/team/healthz')"
echo "OTP enrollment file: $OTPDIR/otpauth.txt (0600, root only)"
