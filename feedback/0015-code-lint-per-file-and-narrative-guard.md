---
id: "0015"
title: "Prevent trailing wakeups from dropping relay-dispatch blocks and skip HEAD target_ref in diff_anchor"
status: done
priority: P0
area: [relay-loop, worktree, runner]
created: 2026-12-22
target_gain: "Guarantee trailing wakeups never drop substantive reports or relay-dispatch blocks, and avoid empty HEAD..HEAD lint diffs"
---

## Problem
From `#10842` (`@gw`, MR `!1629`):
1. `relay-loop` invoked `code-lint check <file>...` (positional) instead of `--file` (fixed upstream in `09586f7`).
2. A 261-char trailing wakeup note exceeded the brittle `240`-char guard in `runner.rs`, overwriting the full turn-1 report and silently dropping its ` ```relay-dispatch ` block.
3. `diff_anchor()` ran `merge-base HEAD HEAD` when `target_ref == "HEAD"`, yielding an empty `HEAD..HEAD` diff.

## Fix
- `rs/relay-loop/src/worktree.rs`: skip `target_ref == "HEAD"` in `diff_anchor()` and reuse `diff_anchor()` in `run_post_lint()`.
- `rs/relay-loop/src/runner.rs`: preserve previous `st.text` whenever `prev_len >= 400 && (cur_len < 300 || cur_len * 2 < prev_len || (prev_has_dispatch && !cur_has_dispatch))`.
- Added regression test `codex_never_drops_relay_dispatch_block_on_followup_wakeup`.

## Verification
- `cargo test` in `rs/relay-loop` passed (`55/55`).
- Rebuilt and installed `/usr/local/bin/relay-loop` on `d2-ts`.
