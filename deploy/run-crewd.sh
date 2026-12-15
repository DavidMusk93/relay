#!/usr/bin/env bash
# Wrapper started by systemd; all node config lives in /etc/crew.env (0600).
set -euo pipefail
. /etc/crew.env
exec /opt/crew/bin/crewd --id "$CREW_ID" $CREW_NODES \
  --store "$CREW_STORE_KIND" --data-dir "${CREW_DATA_DIR:-/var/lib/crew}" \
  --ostore-url "${CREW_OSTORE_URL:-}" --ostore-token "${CREW_OSTORE_TOKEN:-}" --ostore-prefix "${CREW_OSTORE_PREFIX:-crew/raft}" \
  --http-bind "0.0.0.0:8790" --base-path "${CREW_BASE_PATH:-/team}" \
  --token "${CREW_TOKEN:-}" --raft-secret "${CREW_RAFT_SECRET:-}" \
  --web-root "${CREW_WEB_ROOT:-/opt/crew/web}"
