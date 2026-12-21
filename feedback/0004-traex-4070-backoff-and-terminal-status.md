---
id: "0004"
title: "traex code=4070 rate-limit backoff and truthful partial-output error status"
status: done
priority: P0
area: [relay-loop, reliability]
created: 2026-12-20
target_gain: "Automatic bounded retry with shared slot cooldown on real traex rate-limit errors; failed runs never report status=ok"
---

## Problem
- `traex` emitted `Per-minute request or token limit exceeded ... code=4070`, missing `is_rate_limit_error()` keywords (`rl_retries=0`).
- `report_json()` emitted `"status":"ok"` whenever `output` was non-empty, masking failed `#10458`.

## Fix
- Matched `code=4070`, `per-minute`, `request limit`, `token limit`, `limit exceeded`, `reduce your request rate`, `try again later`.
- Fixed `report_json()` to emit `"status":"error"` with `failed (partial output): ...` when `!result.succeeded && !output.is_empty()`.
- Formalized retry/cooldown/terminal invariants in `web/spec/loop_retry.ts`.

## Verification
- `web/spec/loop_retry.ts` (`npx tla spec/loop_retry.ts`): `39` generated, `25` distinct, depth `6`, `0` violations.
- `relay-loop` regression tests: `46/46` passed.
- Commits: `c2f2678`, `63c9643`, `d21d6df`.
