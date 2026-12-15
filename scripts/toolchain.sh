#!/usr/bin/env bash
# Fetch pinned toolchains into .tmp/toolchain (gitignored) with SHA-256 checks.
#   Fil-C 0.686   : correctness gate (C compiler/runtime, musl-based distribution)
#   Zig 0.17.0    : release compiler (LLVM 22) via `zig cc`
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
DIR="$ROOT/.tmp/toolchain"
ZIG_URL="https://ziglang.org/download/0.17.0/zig-x86_64-linux-0.17.0.tar.xz"
ZIG_SHA="1cbe9df9f27e6b78d14ccbca43b6703a404ef79ef1c463de901d7f088d4e2026"
FILC_URL="https://github.com/pizlonator/fil-c/releases/download/v0.686/filc-0.686-linux-x86_64.tar.xz"
FILC_SHA="60bfbe8ee63d7e462394aa8d5e44fee675de892bcf800d9cc80d86378cad6b07"
mkdir -p "$DIR"
fetch() { # url sha tarball dir
  local url=$1 sha=$2 tar=$3 dir=$4
  if [ -f "$DIR/$tar" ]; then
    echo "$sha  $DIR/$tar" | sha256sum -c --status - || rm -f "$DIR/$tar"
  fi
  if [ ! -f "$DIR/$tar" ]; then
    echo "fetching $url"
    curl -fsSL -o "$DIR/$tar.part" "$url"
    echo "$sha  $DIR/$tar.part" | sha256sum -c --status - || { echo "sha256 mismatch for $url" >&2; exit 1; }
    mv "$DIR/$tar.part" "$DIR/$tar"
  fi
  if [ ! -d "$DIR/$dir" ]; then tar -xf "$DIR/$tar" -C "$DIR"; fi
}
case "${1:-fetch}" in
  fetch)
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
    echo "  filc $("$DIR"/filc-0.686-linux-x86_64/build/bin/clang --version | head -1)"
    ;;
  *) echo "usage: scripts/toolchain.sh fetch"; exit 2;;
esac
