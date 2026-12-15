#!/usr/bin/env bash
# Add a path-based ingress to the xyz69.top cloudflared tunnel (idempotent, validated, backed up).
# Usage: deploy/add-tunnel-path.sh '<path-regex>' <service-url>
set -euo pipefail
REGEX="${1:?usage: add-tunnel-path.sh '<path-regex>' <service-url>}"
SERVICE="${2:?usage: add-tunnel-path.sh '<path-regex>' <service-url>}"
CONF=/root/.cloudflared/config.yml
UNIT=cloudflared-nmem

if grep -q "path: ${REGEX}$" "$CONF"; then echo "ingress path $REGEX already present"; exit 0; fi
BACKUP="$CONF.bak.$(date +%Y%m%d-%H%M%S)"
cp -p "$CONF" "$BACKUP"
CAND=$(mktemp); trap 'rm -f "$CAND"' EXIT
python3 - "$CONF" "$CAND" "$REGEX" "$SERVICE" <<'PY'
import sys
src, dst, rx, svc = sys.argv[1:5]
lines = open(src).read().splitlines()
idx = None
for i, ln in enumerate(lines):
    if ln.strip() == '- hostname: xyz69.top' and i + 1 < len(lines) and '18080' in lines[i + 1]:
        idx = i
        break
if idx is None:
    sys.stderr.write("cannot find xyz69.top catch-all ingress block\n"); sys.exit(2)
block = [f'  - hostname: xyz69.top', f'    path: {rx}', f'    service: {svc}',
         f'  - hostname: www.xyz69.top', f'    path: {rx}', f'    service: {svc}']
lines[idx:idx] = block
open(dst, 'w').write('\n'.join(lines) + '\n')
print(f"inserted before catch-all at line {idx+1}")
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
