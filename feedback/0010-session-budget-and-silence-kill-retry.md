---
id: "0010"
title: "Shift-left TLA+ verification for #10693: hard token rotation and rate-limit retry after silence kill"
status: done
priority: P0
area: [relay-loop, tla-ts, reliability]
created: 2026-12-22
target_gain: "Zero runaway 50MB/886K-token sessions bypassing max_session_tokens; rate-limited runs retry even after silence kill"
---

## Problem
`#10664` (report `#10693`) ran for `10,339s` (2h52m) and failed with `rl_retries=0` after hitting `code=4070` (`Per-minute request or token limit exceeded`) and hanging silently for `3600s`.
Root causes:
1. `rs/relay-loop/src/main.rs` skipped `rotate_session()` whenever `auto_compacts(Flavor::CodexJson)` was true, so `flowkit.t4135.budget` reached `22 1387257195` (`54 MB` rollout, `~886K` input tokens per LLM call).
2. The retry gate included `&& !res.timed_out`, so a `silence kill` carrying `code=4070` in `stderr_tail` never retried.
3. The old `web/spec/loop_retry.ts` invariant had the exact same `&& !timedOut` blind spot, and no spec modeled session token ceiling enforcement.

## Fix
- `rs/relay-loop/src/main.rs` (`24db0ba`): enforce hard `rotate_session()` when `last_tokens >= max_session_tokens` even for `CodexJson`/`traex`; introduce `should_retry_rate_limit()` removing `!res.timed_out`; tighten defaults to `900s` warn / `1200s` silence kill.
- `d2-ts:/etc/relay-agents/harness/*.harness`: set `max_session_tokens = 400000`, `turn_timeout = 900`, `turn_silence_kill = 1200` on all 6 agents.
- `web/spec/loop_retry.ts`: added `finishSilenceKillWithRateLimit()` and removed `&& !timedOut` from `invRateLimitRetriesBeforeFailing()`.
- `web/spec/session_budget.ts`: formal model proving no runner (even after native auto-compaction fails) may execute at or above `maxTokens`.

## Verification
- `cargo test` in `rs/relay-loop`: `48/48` passed.
- `npx tla spec/loop_retry.ts`: `62` states, `30` distinct, depth `6`, `0` errors.
- `npx tla spec/session_budget.ts`: `173` states, `86` distinct, depth `18`, `0` errors.
