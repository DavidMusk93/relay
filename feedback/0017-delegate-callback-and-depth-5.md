---
id: "0017"
title: "Raise max_dispatch_depth to 5 and automatically wake upstream caller on delegated task completion"
status: done
priority: P0
area: [relay-loop, orchestration]
created: 2026-12-22
target_gain: "Eliminate stalled multi-agent handoffs (#10621 -> #10627) by sending an automatic callback to the caller agent"
---

## Problem
When `e2e` delegated `#10621` to `se` (`depth=1, chain=['e2e']`), `se` finished by posting report `#10627` to `#byte-devops` (`depth=0, chain=[]`). Because group `report` messages do not trigger agents, `e2e` was never woken back up until the operator manually intervened (`#10637`).

## Fix
- `rs/relay-loop/src/main.rs`:
  - Raised default `max_dispatch_depth` from `3` to `5`.
  - Added `delegate_caller()` and automatic `kind: "msg"` callback to `@caller` after posting a delegated task's final report (unless cancelled, exceeding depth budget, caller is `lead`/`system`/`agy-dev`/self, or caller was already explicitly dispatched).
- `d2-ts:/etc/relay-agents/harness/*.harness`: set `max_dispatch_depth = 5` across all 6 agents.
- `web/spec/agent_dispatch.ts`: updated `maxDepth = 5`.

## Verification
- `cargo test` in `rs/relay-loop`: `57/57` passed.
- Rebuilt and installed `/usr/local/bin/relay-loop` on `d2-ts`.
