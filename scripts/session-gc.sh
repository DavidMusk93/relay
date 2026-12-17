#!/usr/bin/env bash
# Garbage-collect a Codex-shaped runner's session store.
#
# Relay owns the session id, so it also owns the store that grows around it:
# every turn of a long-lived agent leaves a rollout file behind. This prunes
# files that are older than N days AND are not the session any agent is using
# right now. It moves them to a trash directory (never `rm`), so a restore is
# one command.
#
# Usage:
#   scripts/session-gc.sh                 # dry run: report only
#   scripts/session-gc.sh --apply         # move candidates to the trash
#   scripts/session-gc.sh --restore       # undo: move everything back
#   scripts/session-gc.sh --self-test
#
# Options:
#   --min-age-days N   age threshold (default 14)
#   --sessions-dir DIR runner session store (default $HOME/.trae/cli/sessions)
#   --keep-dir DIR     relay session files (default /var/lib/relay-agents/sessions)
#   --trash DIR        trash root (default /var/lib/relay-agents/.trash/sessions)
set -uo pipefail

APPLY=0; RESTORE=0; SELF_TEST=0
MIN_AGE_DAYS=${MIN_AGE_DAYS:-14}
SESSIONS_DIR=${SESSIONS_DIR:-${HOME:-/root}/.trae/cli/sessions}
KEEP_DIR=${KEEP_DIR:-/var/lib/relay-agents/sessions}
TRASH=${TRASH:-/var/lib/relay-agents/.trash/sessions}

while [ $# -gt 0 ]; do
  case "$1" in
    --apply) APPLY=1 ;;
    --restore) RESTORE=1 ;;
    --self-test) SELF_TEST=1 ;;
    --min-age-days) MIN_AGE_DAYS=$2; shift ;;
    --sessions-dir) SESSIONS_DIR=$2; shift ;;
    --keep-dir) KEEP_DIR=$2; shift ;;
    --trash) TRASH=$2; shift ;;
    -h|--help) sed -n '2,23p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

# Session ids relay is using right now: `<flavour> <id>` per line, one file per
# agent and slot. A file naming one of these ids is never a candidate.
active_ids() {
  local keep_dir=$1
  [ -d "$keep_dir" ] || return 0
  cat "$keep_dir"/*.session 2>/dev/null | awk 'NF>=2 {print $2}'
}

gc() { # sessions_dir keep_dir trash min_age_days apply
  local dir=$1 keep=$2 trash=$3 days=$4 apply=$5
  [ -d "$dir" ] || { echo "no session store at $dir"; return 0; }
  local ids; ids=$(active_ids "$keep")
  local moved=0 kept=0 bytes=0 f rel id
  while IFS= read -r f; do
    rel=${f#"$dir"/}
    id=$(basename "$f" | grep -oE '[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}' | head -1)
    if [ -n "$id" ] && printf '%s\n' "$ids" | grep -qx "$id"; then
      kept=$((kept + 1)); continue
    fi
    bytes=$((bytes + $(stat -c %s "$f" 2>/dev/null || echo 0)))
    moved=$((moved + 1))
    if [ "$apply" = 1 ]; then
      mkdir -p "$trash/$(dirname "$rel")"
      mv -f "$f" "$trash/$rel"
    fi
  done < <(find "$dir" -type f -mtime +"$days" 2>/dev/null | sort)
  echo "candidates=$moved active_kept=$kept bytes=$bytes min_age_days=$days apply=$apply"
  [ "$moved" -gt 0 ] && echo "$trash"
  return 0
}

restore() { # trash sessions_dir
  local trash=$1 dir=$2 moved=0
  [ -d "$trash" ] || { echo "nothing to restore ($trash missing)"; return 0; }
  while IFS= read -r f; do
    local rel=${f#"$trash"/}
    mkdir -p "$dir/$(dirname "$rel")"
    mv -f "$f" "$dir/$rel" && moved=$((moved + 1))
  done < <(find "$trash" -type f 2>/dev/null)
  find "$trash" -type d -empty -delete 2>/dev/null
  echo "restored=$moved"
}

self_test() {
  local tmp fail=0; tmp=$(mktemp -d)
  mkdir -p "$tmp/sessions/2026/01" "$tmp/keep"
  local live=11111111-1111-4111-8111-111111111111 old=22222222-2222-4222-8222-222222222222
  printf 'codex-json %s\n' "$live" > "$tmp/keep/se.session"
  echo '{}' > "$tmp/sessions/2026/01/rollout-$live.jsonl"
  echo '{}' > "$tmp/sessions/2026/01/rollout-$old.jsonl"
  touch -d '30 days ago' "$tmp/sessions/2026/01/rollout-$old.jsonl"
  local out; out=$(SESSIONS_DIR="$tmp/sessions" KEEP_DIR="$tmp/keep" TRASH="$tmp/trash" \
                   gc "$tmp/sessions" "$tmp/keep" "$tmp/trash" 14 0)
  case "$out" in *"candidates=1 active_kept=0"*) ;; *) echo "self-test: wrong candidate count: $out"; fail=1 ;; esac
  gc "$tmp/sessions" "$tmp/keep" "$tmp/trash" 14 1 >/dev/null
  [ -f "$tmp/trash/2026/01/rollout-$old.jsonl" ] || { echo "self-test: old file not trashed"; fail=1; }
  [ -f "$tmp/sessions/2026/01/rollout-$live.jsonl" ] || { echo "self-test: live session was touched"; fail=1; }
  restore "$tmp/trash" "$tmp/sessions" >/dev/null
  [ -f "$tmp/sessions/2026/01/rollout-$old.jsonl" ] || { echo "self-test: restore did not move the file back"; fail=1; }
  rm -rf "$tmp"
  [ "$fail" = 0 ] && echo "self-test: 3/3 passed"
  return "$fail"
}

if [ "$SELF_TEST" = 1 ]; then self_test; exit $?; fi
if [ "$RESTORE" = 1 ]; then restore "$TRASH" "$SESSIONS_DIR"; exit $?; fi
gc "$SESSIONS_DIR" "$KEEP_DIR" "$TRASH" "$MIN_AGE_DAYS" "$APPLY"
