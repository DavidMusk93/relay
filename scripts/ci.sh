#!/usr/bin/env bash
# Full local CI: fetch pinned toolchains, run tests, Fil-C gate, Zig release, and Markdown check.
set -euo pipefail
cd "$(dirname "$0")/.."
if ! command -v md-lint >/dev/null 2>&1; then
  echo "md-lint not found in PATH (install Flowkit md-lint)" >&2
  exit 2
fi
scripts/toolchain.sh fetch
make test
make web-test
make verify-filc
make release
make docs-check
echo "CI PASS: test + web-test + verify-filc + release + docs-check"
