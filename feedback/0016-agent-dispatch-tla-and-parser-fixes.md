---
id: "0016"
title: "TLA+ verified agent-to-agent dispatch: fix header leak, multi-target fan-out, and round-trip handoff"
status: done
priority: P0
area: [relay-loop, tla-ts, orchestration]
created: 2026-12-22
target_gain: "Clean, reliable multi-agent @mention and relay-dispatch orchestration ready for incoming SOTA models"
---

## Problem
Auditing `rs/relay-loop/src/main.rs` (`parse_dispatches` & `check_dispatch`) uncovered 4 real orchestration defects:
1. `continue;` inside the inner `for (key, field)` loop fell through to the outer loop, leaking `to:` and `kind:` header lines into `d.body` on every dispatch (and allowing header-only empty blocks to send garbage).
2. Multi-target `to: @se, @fd` and backticked `` `@gw` `` were rejected by `dispatch_target_ok()`.
3. Single-visit cycle rejection blocked legitimate `A -> B -> A` review/handoff round-trips.
4. No formal `tla-ts` model verified agent-to-agent dispatch invariants.

## Fix
- Added `/root/relay/web/spec/agent_dispatch.ts` verifying header separation, self-dispatch blocking, target validity, bounded depth, per-turn caps, deduplication, and bounded ping-pong prevention.
- Rewrote `parse_dispatches()` with `parse_dispatch_targets()` (multi-target fan-out, backtick stripping, deduplication, strict header/body separation).
- Updated `check_dispatch()` to allow one round-trip return while blocking `>= 2` repeat visits.

## Verification
- `npx tla spec/agent_dispatch.ts`: `58` states, `21` distinct, depth `14`, `0` errors.
- `cargo test` in `rs/relay-loop`: `56/56` passed.
