---
id: "0012"
title: "Surface incomplete successor_id handoffs as explicit followup notes in relay-loop"
status: done
priority: P1
area: [relay-loop, observability]
created: 2026-12-22
target_gain: "Make unfinished long-horizon tasks carrying successor_id explicitly visible instead of silent green reports"
---

## Problem
In `#10723`, `@e2e` exited `succeeded=true` (`status: ok`) while explicitly declaring `successor_id: velox-new-clang1606-migration` in its report trace. Operators had to read raw trace lines to realize the migration was still incomplete.

## Fix
- Added `extract_successor_id()` in `rs/relay-loop/src/main.rs` scanning both `result.output` and `result.trace_tail`.
- Emits `followup: incomplete (successor=<id>)` into `report.notes` whenever a succeeded report declares a non-`none` `successor_id`.
- Added unit test `extract_successor_id_flags_unfinished_handoffs`.

## Verification
- `cargo test` in `rs/relay-loop` passed cleanly.
