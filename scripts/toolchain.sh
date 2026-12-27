#!/usr/bin/env bash
# Fetch pinned toolchains into .tmp/toolchain (gitignored) with SHA-256 checks.
#   Fil-C 0.686   : correctness gate (C compiler/runtime, musl-based distribution)
#   Zig 0.17.0    : release compiler (LLVM 22) via `zig cc`
#
# Egress: the fetch honours https_proxy when the environment sets it. When it is
# not set, the egress falls back to the git proxy configuration for GitHub
# (`git config --get http.https://github.com/.proxy`, then `https.proxy`), so a
# host that reaches GitHub only through its git proxy needs no manual export.
# `scripts/toolchain.sh proxy` prints the resolved egress and exits; that is the
# contract tests/toolchain_proxy_test.sh checks.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
DIR="${RELAY_TOOLCHAIN_DIR:-$ROOT/.tmp/toolchain}"
PROXY_REPO="${RELAY_TOOLCHAIN_PROXY_REPO:-$ROOT}"
ZIG_URL="https://ziglang.org/download/0.17.0/zig-x86_64-linux-0.17.0.tar.xz"
ZIG_SHA="1cbe9df9f27e6b78d14ccbca43b6703a404ef79ef1c463de901d7f088d4e2026"
FILC_URL="https://github.com/pizlonator/fil-c/releases/download/v0.686/filc-0.686-linux-x86_64.tar.xz"
FILC_SHA="60bfbe8ee63d7e462394aa8d5e44fee675de892bcf800d9cc80d86378cad6b07"
TLA_VERSION="0.0.30"
TLA_DIR="$DIR/tla-ts"
TLA_BIN="$TLA_DIR/node_modules/.bin/tla"

# Print (and export) the egress curl must use. Environment first, git config
# second, direct last. Never invents a proxy that is not configured, and an
# absent config key is an expected answer rather than a failure.
resolve_proxy() {
  local env_proxy=${https_proxy:-${HTTPS_PROXY:-}}
  if [ -n "$env_proxy" ]; then
    echo "proxy: environment ($env_proxy)"
    return 0
  fi
  local cfg_proxy=""
  cfg_proxy=$(git -C "$PROXY_REPO" config --get "http.https://github.com/.proxy" 2>/dev/null || true)
  if [ -z "$cfg_proxy" ]; then
    cfg_proxy=$(git -C "$PROXY_REPO" config --get https.proxy 2>/dev/null || true)
  fi
  if [ -z "$cfg_proxy" ]; then
    cfg_proxy=$(git config --global --get http.proxy 2>/dev/null || true)
  fi
  if [ -z "$cfg_proxy" ]; then
    echo "proxy: none (direct egress)"
    return 0
  fi
  export https_proxy="$cfg_proxy" http_proxy="$cfg_proxy"
  export HTTPS_PROXY="$cfg_proxy" HTTP_PROXY="$cfg_proxy"
  echo "proxy: git config ($cfg_proxy)"
}

# The pinned Fil-C clang is a glibc binary that needs glibc >= 2.34 (Debian 12).
# A Debian 10 host (glibc 2.28) can fetch it and still use Zig, so the fetch only
# warns; `filc-check` fails loudly for the Fil-C gate instead of letting the
# dynamic loader dump undefined GLIBC_* symbols.
filc_check() {
  local clang="$DIR/filc-0.686-linux-x86_64/build/bin/clang"
  if [ ! -x "$clang" ]; then
    echo "filc: missing ($clang); run make toolchain first" >&2
    return 3
  fi
  local version
  if version=$("$clang" --version 2>/dev/null | head -1) && [ -n "$version" ]; then
    echo "  filc $version"
    return 0
  fi
  echo "filc: pinned clang cannot run on this host (needs glibc >= 2.34; $(ldd --version | head -1 | sed 's/.*GLIBC //;s/).*//'))" >&2
  echo "      run make verify-filc on a Debian 12 host; make release only needs Zig" >&2
  return 3
}

fetch() { # url sha tarball dir
  local url=$1 sha=$2 tar=$3 dir=$4
  if [ -f "$DIR/$tar" ]; then
    echo "$sha  $DIR/$tar" | sha256sum -c --status - || rm -f "$DIR/$tar"
  fi
  if [ ! -f "$DIR/$tar" ]; then
    echo "fetching $url"
    curl -fsSL --retry 3 --retry-delay 2 --retry-connrefused --connect-timeout 20 \
      -o "$DIR/$tar.part" "$url"
    echo "$sha  $DIR/$tar.part" | sha256sum -c --status - || { echo "sha256 mismatch for $url" >&2; exit 1; }
    mv "$DIR/$tar.part" "$DIR/$tar"
  fi
  if [ ! -d "$DIR/$dir" ]; then tar -xf "$DIR/$tar" -C "$DIR"; fi
}

tla_fetch() {
  if [ -x "$TLA_BIN" ]; then
    echo "$TLA_BIN"
    return 0
  fi
  if command -v tla >/dev/null 2>&1; then
    command -v tla
    return 0
  fi
  command -v npm >/dev/null 2>&1 || { echo "tla-ts: npm is required to install tla-ts@$TLA_VERSION" >&2; return 2; }
  mkdir -p "$TLA_DIR"
  resolve_proxy >&2
  npm --prefix "$TLA_DIR" install --no-save --no-audit --no-fund "tla-ts@$TLA_VERSION" >&2
  [ -x "$TLA_BIN" ] || { echo "tla-ts: install finished without $TLA_BIN" >&2; return 2; }
  echo "$TLA_BIN"
}

case "${1:-fetch}" in
  fetch)
    mkdir -p "$DIR"
    resolve_proxy
    fetch "$ZIG_URL" "$ZIG_SHA" zig.tar.xz zig-x86_64-linux-0.17.0
    fetch "$FILC_URL" "$FILC_SHA" filc.tar.xz filc-0.686-linux-x86_64
    if [ ! -f "$DIR/filc-0.686-linux-x86_64/.setup-done" ]; then
      if [ -x "$DIR/filc-0.686-linux-x86_64/pizfix/bin/minilute" ]; then
        touch "$DIR/filc-0.686-linux-x86_64/.setup-done"
      else
        (cd "$DIR/filc-0.686-linux-x86_64" && ./setup.sh >/dev/null && touch .setup-done)
      fi
    fi
    echo "toolchain ready:"
    echo "  zig  $("$DIR"/zig-x86_64-linux-0.17.0/zig version)"
    filc_check || true
    ;;
  filc-check)
    filc_check
    ;;
  tla-fetch)
    tla_fetch
    ;;
  proxy)
    resolve_proxy
    ;;
  *) echo "usage: scripts/toolchain.sh [fetch|filc-check|tla-fetch|proxy]" >&2; exit 2 ;;
esac
