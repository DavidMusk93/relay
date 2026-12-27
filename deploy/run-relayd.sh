#!/usr/bin/env bash
# systemd wrapper; runtime config in /etc/relay.env (0600) and /etc/relay/pki (0700).
set -euo pipefail
. /etc/relay.env
exec /opt/relay/bin/relayd --id "$RELAY_ID" $RELAY_NODES \
  --ca "$RELAY_PKI/ca.crt" \
  --raft-cert "$RELAY_PKI/node-$RELAY_ID.crt" --raft-key "$RELAY_PKI/node-$RELAY_ID.key" \
  --api-cert "$RELAY_PKI/node-$RELAY_ID-api.crt" --api-key "$RELAY_PKI/node-$RELAY_ID-api.key" \
  --totp-secret-file "$RELAY_OTP_FILE" --session-file "${RELAY_SESSION_FILE:-/var/lib/relay/sessions}" \
  --store "$RELAY_STORE_KIND" --data-dir "${RELAY_DATA_DIR:-/var/lib/relay}" \
  --ostore-url "${RELAY_OSTORE_URL:-}" --ostore-token "${RELAY_OSTORE_TOKEN:-}" --ostore-prefix "${RELAY_OSTORE_PREFIX:-relay/raft}" \
  --raft-bind 0.0.0.0:9790 --web-bind 127.0.0.1:8790 --api-bind 0.0.0.0:8791 \
  --base-path /team --web-root /opt/relay/web --snapshot-entries "${RELAY_SNAPSHOT_ENTRIES:-2048}"
