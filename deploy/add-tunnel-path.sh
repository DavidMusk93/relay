#!/usr/bin/env bash
# Add a path-based ingress to a cloudflared tunnel configuration (idempotent,
# validated, backed up). Usage:
#   TUNNEL_HOST=mailbox.example.com deploy/add-tunnel-path.sh '<path-regex>' <service-url>
# Optional: TUNNEL_WWW (default www.$TUNNEL_HOST), TUNNEL_CONFIG, TUNNEL_UNIT.
set -euo pipefail
TUNNEL_HOST="${TUNNEL_HOST:?set TUNNEL_HOST to the public hostname}"
TUNNEL_WWW="${TUNNEL_WWW:-www.$TUNNEL_HOST}"
CONF="${TUNNEL_CONFIG:-/root/.cloudflared/config.yml}"
UNIT="${TUNNEL_UNIT:-cloudflared-nmem}"
REGEX="${1:?usage: add-tunnel-path.sh '<path-regex>' <service-url>}"
SERVICE="${2:?usage: add-tunnel-path.sh '<path-regex>' <service-url>}"
if grep -q "path: ${REGEX}$" "$CONF"; then echo "ingress path $REGEX already present"; exit 0; fi
BACKUP="$CONF.bak.$(date +%Y%m%d-%H%M%S)"
cp -p "$CONF" "$BACKUP"
CAND=$(mktemp); trap 'rm -f "$CAND"' EXIT
python3 - "$CONF" "$CAND" "$REGEX" "$SERVICE" "$TUNNEL_HOST" "$TUNNEL_WWW" <<'PY'
import sys
src, dst, rx, svc, host, www = sys.argv[1:7]
lines = open(src).read().splitlines()
idx = None
for i, ln in enumerate(lines):
    if ln.strip() == f'- hostname: {host}' and i + 1 < len(lines):
        nxt = lines[i + 1].strip()
        if nxt.startswith('service:') and 'path:' not in nxt:
            idx = i
            break
if idx is None:
    sys.stderr.write(f"cannot find hostname catch-all ingress block for {host}\n"); sys.exit(2)
block = [f'  - hostname: {host}', f'    path: {rx}', f'    service: {svc}',
         f'  - hostname: {www}', f'    path: {rx}', f'    service: {svc}']
lines[idx:idx] = block
open(dst, 'w').write('\n'.join(lines) + '\n')
print(f"inserted before catch-all at line {idx + 1}")
PY
VOUT=$(cloudflared tunnel --config "$CAND" ingress validate 2>&1) || { printf '%s\n' "$VOUT" >&2; echo "candidate INVALID — aborted" >&2; exit 1; }
printf '%s\n' "$VOUT" | grep -q '^OK$' || { printf '%s\n' "$VOUT" >&2; echo "unexpected validate output" >&2; exit 1; }
cat "$CAND" > "$CONF"; chown root:root "$CONF"; chmod 644 "$CONF"
timeout 180 systemctl restart "$UNIT"
ok=0
for _ in $(seq 1 30); do
  ha=$(curl -s -m 3 http://127.0.0.1:20241/metrics 2>/dev/null | awk '/cloudflared_tunnel_ha_connections\{/{s+=$2} END{print s+0}' || true)
  if [ "${ha:-0}" -gt 0 ]; then ok=1; break; fi
  sleep 1
done
if [ "$ok" != 1 ]; then
  echo "tunnel not connected; rolling back" >&2
  cp -p "$BACKUP" "$CONF"; systemctl restart "$UNIT" || true; exit 1
fi
echo "OK: added $REGEX -> $SERVICE (backup $BACKUP, ha_connections=$ha)"
