#!/usr/bin/env bash
# Deploy crewd to cc (local), cc2 and rn via ssh. Idempotent.
# Usage: deploy/deploy.sh [--skip-firewall]
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
. "$HERE/nodes.conf"
SKIP_FW=0
[ "${1:-}" = "--skip-firewall" ] && SKIP_FW=1

# Reuse existing secrets when present so redeploys keep the same cluster identity.
[ -f /root/.crew-secrets ] && . /root/.crew-secrets
if [ -n "${RAFT_SECRET:-}" ]; then CREW_RAFT_SECRET="$RAFT_SECRET"; fi
CREW_TOKEN=${CREW_TOKEN:-$(openssl rand -hex 24)}
RAFT_SECRET=${CREW_RAFT_SECRET:-$(openssl rand -hex 24)}
export CREW_TOKEN RAFT_SECRET

# Per-host ostore token (each host stores its own raft state locally)
CC_OSTORE_URL=http://127.0.0.1:8781
CC_OSTORE_TOKEN=$(grep -oP '^OSTORE_TOKEN=\K.*' /etc/ostore.env)
CC2_OSTORE_URL=http://127.0.0.1:8783
CC2_OSTORE_TOKEN=$(ssh -o BatchMode=yes cc2 "grep -oP '^OSTORE_TOKEN=\K.*' /etc/ostore-worker.env")
RN_OSTORE_URL=http://127.0.0.1:8783
RN_OSTORE_TOKEN=$(ssh -o BatchMode=yes rn "grep -oP '^OSTORE_TOKEN=\K.*' /etc/ostore-worker.env")

install_local() {
  # id, ostore_url, ostore_token
  local id=$1 url=$2 tok=$3 prefix=$4
  install -d -m 0755 /opt/crew/bin /opt/crew/web
  # atomic replace (rename over a running executable avoids ETXTBSY)
  install -m 0755 "$ROOT/build/crewd" /opt/crew/bin/crewd.new && mv -f /opt/crew/bin/crewd.new /opt/crew/bin/crewd
  install -m 0755 "$HERE/run-crewd.sh" /opt/crew/bin/run-crewd.sh.new && mv -f /opt/crew/bin/run-crewd.sh.new /opt/crew/bin/run-crewd.sh
  install -m 0644 "$ROOT/web/index.html" /opt/crew/web/index.html
  install -m 0644 "$HERE/crewd.service" /etc/systemd/system/crewd.service
  umask 077
  cat > /etc/crew.env <<ENV
CREW_ID=$id
CREW_NODES="$NODES_SPEC"
CREW_STORE_KIND=ostore
CREW_OSTORE_URL=$url
CREW_OSTORE_TOKEN=$tok
CREW_OSTORE_PREFIX=$prefix
CREW_BASE_PATH=/team
CREW_WEB_ROOT=/opt/crew/web
CREW_TOKEN=$CREW_TOKEN
CREW_RAFT_SECRET=$RAFT_SECRET
ENV
  chmod 600 /etc/crew.env
  umask 022
  systemctl daemon-reload
  systemctl enable crewd >/dev/null 2>&1 || true
  systemctl restart crewd
  sleep 0.5
  systemctl is-active --quiet crewd && echo "local node $id: crewd active"
}

install_remote() {
  local host=$1 id=$2 url=$3 tok=$4 prefix=$5
  ssh -o BatchMode=yes "$host" "install -d -m 0755 /opt/crew/bin /opt/crew/web"
  scp -q -o BatchMode=yes "$ROOT/build/crewd" "$host:/opt/crew/bin/crewd.new"
  scp -q -o BatchMode=yes "$HERE/run-crewd.sh" "$host:/opt/crew/bin/run-crewd.sh.new"
  scp -q -o BatchMode=yes "$ROOT/web/index.html" "$host:/opt/crew/web/index.html"
  scp -q -o BatchMode=yes "$HERE/crewd.service" "$host:/etc/systemd/system/crewd.service"
  ssh -o BatchMode=yes "$host" "chmod 755 /opt/crew/bin/crewd.new /opt/crew/bin/run-crewd.sh.new; mv -f /opt/crew/bin/crewd.new /opt/crew/bin/crewd; mv -f /opt/crew/bin/run-crewd.sh.new /opt/crew/bin/run-crewd.sh; umask 077; cat > /etc/crew.env <<'ENV'
CREW_ID=$id
CREW_NODES=\"$NODES_SPEC\"
CREW_STORE_KIND=ostore
CREW_OSTORE_URL=$url
CREW_OSTORE_TOKEN=$tok
CREW_OSTORE_PREFIX=$prefix
CREW_BASE_PATH=/team
CREW_WEB_ROOT=/opt/crew/web
CREW_TOKEN=$CREW_TOKEN
CREW_RAFT_SECRET=$RAFT_SECRET
ENV
chmod 600 /etc/crew.env; umask 022; systemctl daemon-reload; systemctl enable crewd >/dev/null 2>&1 || true; systemctl restart crewd; sleep 0.5; systemctl is-active --quiet crewd && echo 'remote $host node $id: crewd active'"
}

setup_firewall() {
  # allow only the 3 cluster IPs + localhost on 8790 (http) and 9790 (raft), drop the rest; idempotent
  for host in cc2 rn; do
    ssh -o BatchMode=yes "$host" 'set -e
for port in 8790 9790; do
  iptables -C INPUT -s 127.0.0.1/32 -p tcp --dport $port -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s 127.0.0.1/32 -p tcp --dport $port -j ACCEPT
  for ip in 203.88.122.188 113.20.5.130 192.129.240.103; do
    iptables -C INPUT -s $ip -p tcp --dport $port -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s $ip -p tcp --dport $port -j ACCEPT
  done
  iptables -C INPUT -p tcp --dport $port -j DROP 2>/dev/null || iptables -A INPUT -p tcp --dport $port -j DROP
done' | sed "s/^/[$host] /"
  done
  for port in 8790 9790; do
    iptables -C INPUT -s 127.0.0.1/32 -p tcp --dport $port -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s 127.0.0.1/32 -p tcp --dport $port -j ACCEPT
    for ip in 203.88.122.188 113.20.5.130 192.129.240.103; do
      iptables -C INPUT -s $ip -p tcp --dport $port -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -s $ip -p tcp --dport $port -j ACCEPT
    done
    iptables -C INPUT -p tcp --dport $port -j DROP 2>/dev/null || iptables -A INPUT -p tcp --dport $port -j DROP
  done
}

install_local 1 "$CC_OSTORE_URL" "$CC_OSTORE_TOKEN" crew/raft/node1
install_remote cc2 2 "$CC2_OSTORE_URL" "$CC2_OSTORE_TOKEN" crew/raft/node2
install_remote rn 3 "$RN_OSTORE_URL" "$RN_OSTORE_TOKEN" crew/raft/node3
[ "$SKIP_FW" = 1 ] || setup_firewall

# persist secrets for the operator (root only)
umask 077
printf 'CREW_TOKEN=%s\nCREW_RAFT_SECRET=%s\n' "$CREW_TOKEN" "$RAFT_SECRET" > /root/.crew-secrets
umask 022
echo "cluster deployed; token saved in /root/.crew-secrets"
