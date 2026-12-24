#!/usr/bin/env bash
# Regression test for scripts/toolchain.sh egress resolution.
# A host that reaches GitHub only through its git proxy must not need a manual
# `export https_proxy=...` before `make toolchain`, and the script must never
# invent a proxy that is not configured.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TOOLCHAIN="$ROOT/scripts/toolchain.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/home" "$tmp/repo"
fail() { echo "FAIL: $*" >&2; exit 1; }

# 1. The environment wins when it sets a proxy.
out=$(env https_proxy=http://env-proxy.example:3128 RELAY_TOOLCHAIN_PROXY_REPO="$tmp/repo" "$TOOLCHAIN" proxy)
case "$out" in
  *"proxy: environment (http://env-proxy.example:3128)"*) ;;
  *) fail "environment proxy not reported: $out" ;;
esac

# 2. No environment proxy -> the git config for github.com is used.
git -C "$tmp/repo" init -q
git -C "$tmp/repo" config "http.https://github.com/.proxy" http://git-proxy.example:8118
out=$(env -u https_proxy -u HTTPS_PROXY -u http_proxy -u HTTP_PROXY HOME="$tmp/home" \
  RELAY_TOOLCHAIN_PROXY_REPO="$tmp/repo" "$TOOLCHAIN" proxy)
case "$out" in
  *"proxy: git config (http://git-proxy.example:8118)"*) ;;
  *) fail "git config fallback not reported: $out" ;;
esac

# 3. Nothing configured -> direct egress, no fabricated proxy.
git -C "$tmp/repo" config --unset "http.https://github.com/.proxy"
out=$(env -u https_proxy -u HTTPS_PROXY -u http_proxy -u HTTP_PROXY HOME="$tmp/home" \
  RELAY_TOOLCHAIN_PROXY_REPO="$tmp/repo" "$TOOLCHAIN" proxy)
case "$out" in
  *"proxy: none (direct egress)"*) ;;
  *) fail "direct egress not reported: $out" ;;
esac

# 4. A host without the toolchain gets one clear Fil-C diagnostic, not a
#    dynamic-loader dump, and a non-zero exit for the gate.
out=$(RELAY_TOOLCHAIN_DIR="$tmp/empty" "$TOOLCHAIN" filc-check 2>&1; echo "rc=$?")
case "$out" in
  *"filc: missing"*"rc=3"*) ;;
  *) fail "filc-check diagnostic missing: $out" ;;
esac

echo "toolchain egress/filc contract: 4/4 cases pass"
