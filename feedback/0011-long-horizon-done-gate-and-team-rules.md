---
id: "0011"
title: "Long-horizon done gate, anti-passive-wait rule, and background probe drain"
status: done
priority: P0
area: [relay-loop, harness, team-rules]
created: 2026-12-22
target_gain: "Eliminate premature 'done' reports, passive blocking on cross-repo MRs, post-merge CI waiting, and stale turn-2 wakeups"
---

## Problem
Observed across `#10723`, `#10739`, `#10743`, `#10749`, `#10753`:
- Agents marked `status: ok` / `successor_id: none` with core acceptance items incomplete.
- Agents waited passively on cross-repo MRs (`!1391`/`!3068`) or human review (`review_not_passed` on MR !1640) because `team-rules.md` lacked explicit bypass/anti-wait directives.
- Leftover background probe processes triggered spurious 3-second turn-2 wakeups after final reports.

## Fix
- Added explicit **Long-horizon completion & ownership** contract to `rs/relay-loop/src/main.rs` (`nmem_hint`).
- Added `## Long-Horizon Execution & No Passive Wait` to `d2-ts:/etc/relay-agents/team-rules.md`.

## Verification
- Verified `relay-loop` builds and passes tests cleanly.
- Verified `d2-ts:/etc/relay-agents/team-rules.md` contains the updated rules.
