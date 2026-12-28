#!/usr/bin/env bash
# Fast, token-efficient local development verification harness.
# Runs targeted suites for the changed layer(s) and prints a compact summary
# instead of flooding stdout with verbose test output.
#
# Usage:
#   scripts/dev-gate.sh [--scope py|web|rust|c|spec|docs|all] [--verbose]
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

SCOPE="all"
VERBOSE=0
while [ $# -gt 0 ]; do
  case "$1" in
    --scope) SCOPE="${2:-all}"; shift 2 ;;
    --verbose|-v) VERBOSE=1; shift ;;
    -h|--help)
      echo "Usage: scripts/dev-gate.sh [--scope py|web|rust|c|spec|docs|all] [--verbose]"
      exit 0
      ;;
    *) echo "Unknown argument: $1" >&2; exit 2 ;;
  esac
done

TMP_LOG=$(mktemp -t relay-dev-gate.XXXXXX)
trap 'rm -f "$TMP_LOG"' EXIT

run_step() {
  local label="$1"
  shift
  local t0 t1 dt
  t0=$(date +%s)
  if [ "$VERBOSE" -eq 1 ]; then
    echo ">>> [$label]"
    "$@"
  else
    if ! "$@" >"$TMP_LOG" 2>&1; then
      t1=$(date +%s); dt=$((t1 - t0))
      echo "FAIL [$label] (${dt}s) — tail:" >&2
      tail -n 40 "$TMP_LOG" >&2
      return 1
    fi
  fi
  t1=$(date +%s); dt=$((t1 - t0))
  echo "PASS [$label] (${dt}s)"
}

check_py() {
  run_step "py:todo-scheduler" python3 -m unittest tests/test_todo_scheduler.py
}

check_web() {
  if [ ! -d web/node_modules ]; then
    run_step "web:npm-ci" bash -c "cd web && npm ci --no-audit --no-fund"
  fi
  run_step "web:build" bash -c "cd web && npm run build"
  run_step "web:test" bash -c "cd web && node --test test/*.test.mjs"
}

check_rust() {
  run_step "rust:test" bash -c "cd rs/relay-loop && cargo test --offline"
}

check_c() {
  run_step "c:test" make test
}

check_spec() {
  run_step "spec:tla-ts" make spec-check
}

check_docs() {
  run_step "docs:md-lint" make docs-check
}

case "$SCOPE" in
  py)   check_py ;;
  web)  check_web ;;
  rust) check_rust ;;
  c)    check_c ;;
  spec) check_spec ;;
  docs) check_docs ;;
  all)
    check_py
    check_web
    check_rust
    check_spec
    check_c
    check_docs
    ;;
  *)
    echo "Invalid scope: $SCOPE (expected py|web|rust|c|spec|docs|all)" >&2
    exit 2
    ;;
esac
