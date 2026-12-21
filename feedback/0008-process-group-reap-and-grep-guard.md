---
id: "0008"
title: "First-principles fix for orphan grep storms: PGID reap + fail-fast grep guard"
status: done
priority: P0
area: [relay-loop, d2, reliability]
created: 2026-12-21
target_gain: "Zero PPID=1 orphan grandchildren after runner exit; unbounded recursive grep fails in <10ms instead of blocking D-state IO for hours"
---

## Problem
22 runaway `grep -R/-rl/-rn` processes ran for 1h–3.2d on `d2` (most in `D` IO wait, consuming >250% CPU and pushing load to `38.40`), scanning `/root`, `/data00`, `/data00/ci-cache`, `/opt`, and `.trae*`.
Two root causes:
1. `relay-loop` only called `cancel.kill_group(...)` on cancel/timeout, so normal exits leaked grandchild processes to `PID 1`.
2. `traex` bash calls allowed unbounded `grep -R` across giant cache/home roots with no fail-fast boundary.

## Fix
- `rs/relay-loop/src/main.rs`: unconditionally reap the turn's process group (`SIGTERM`, 50ms, `SIGKILL`) before `cancel.clear_pgid()`.
- `d2-ts:/usr/local/lib/relay-guard/grep` (prepended only to `relay-agent@.service` `PATH`): immediately fails `exit 2` with guidance (`timeout 30 rg` / `codebase-memory-mcp`) when recursive `grep` targets giant root paths, while passing all normal `grep` calls through to `/usr/bin/grep`.
- Recorded `## Hard Ban: Unbounded grep -R` in `d2-ts:/etc/relay-agents/team-rules.md`.

## Verification
- Verified wrapper blocks `/root` and `/data00/ci-cache/cmake-foundation` (`blocked_rc=2`) and passes normal piped `grep` through.
- `relay-loop` unit tests (`46/46`) and release build on local + `d2-ts`.
