#!/usr/bin/env bash
# systemd wrapper; runtime config in /etc/crew.env (0600) and /etc/crew/pki (0700).
set -euo pipefail
. /etc/crew.env
exec /opt/crew/bin/crewd --id "$CREW_ID" $CREW_NODES \
  --ca "$CREW_PKI/ca.crt" \
  --raft-cert "$CREW_PKI/node-$CREW_ID.crt" --raft-key "$CREW_PKI/node-$CREW_ID.key" \
  --api-cert "$CREW_PKI/node-$CREW_ID-api.crt" --api-key "$CREW_PKI/node-$CREW_ID-api.key" \
  --totp-secret-file "$CREW_OTP_FILE" --session-file "${CREW_SESSION_FILE:-/var/lib/crew/sessions}" \
  --store "$CREW_STORE_KIND" --data-dir "${CREW_DATA_DIR:-/var/lib/crew}" \
  --ostore-url "${CREW_OSTORE_URL:-}" --ostore-token "${CREW_OSTORE_TOKEN:-}" --ostore-prefix "${CREW_OSTORE_PREFIX:-crew/raft}" \
  --raft-bind 0.0.0.0:9790 --web-bind 127.0.0.1:8790 --api-bind 0.0.0.0:8791 \
  --base-path /team --web-root /opt/crew/web --snapshot-entries 256
