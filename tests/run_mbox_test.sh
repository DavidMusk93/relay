#!/usr/bin/env bash
# Starts 3 local crewd nodes (file store), runs test_mbox against them, then tears down.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
B=$ROOT/build
TMP=$ROOT/.tmp/mbox-test
rm -rf "$TMP"; mkdir -p "$TMP"
PIDS=()
cleanup() { for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; wait 2>/dev/null || true; }
trap cleanup EXIT

NODES="--node 1,127.0.0.1:19791,127.0.0.1:18791 --node 2,127.0.0.1:19792,127.0.0.1:18792 --node 3,127.0.0.1:19793,127.0.0.1:18793"
for i in 1 2 3; do
  "$B/crewd" --id "$i" $NODES --store file --data-dir "$TMP/n$i" \
    --base-path /team --token testtoken --raft-secret testsecret --web-root "$ROOT/web" \
    >"$TMP/n$i.log" 2>&1 &
  PIDS+=($!)
done
# wait for a leader via healthz
for _ in $(seq 1 100); do
  ok=0
  for p in 18791 18792 18793; do
    body=$(curl -s -m 1 "http://127.0.0.1:$p/team/healthz" || true)
    case "$body" in *'"role":"leader"'*) ok=1;; esac
  done
  [ "$ok" = 1 ] && break
  sleep 0.1
done
[ "$ok" = 1 ] || { echo "no leader elected"; for i in 1 2 3; do echo "--- n$i"; cat "$TMP/n$i.log"; done; exit 1; }
"$B/test_mbox"
