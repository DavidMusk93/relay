#!/usr/bin/env bash
# Full local CI: fetch pinned toolchains, run tests plus the web build and spec gates, Fil-C, Zig release, and Markdown check.
set -euo pipefail
cd "$(dirname "$0")/.."
if ! command -v md-lint >/dev/null 2>&1; then
  echo "md-lint not found in PATH (install Flowkit md-lint)" >&2
  exit 2
fi
make toolchain-proxy-test
scripts/toolchain.sh fetch
make test
make web-test
make web-build-check
make spec-check
make verify-filc
make release
make docs-check
echo "CI PASS: test + web-test + web-build-check + spec-check + verify-filc + release + docs-check"
