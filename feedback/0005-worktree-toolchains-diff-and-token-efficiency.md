---
id: "0005"
title: "Warm shared worktrees, Orca-style diff drawer, 60s trace resync, and omp token rules"
status: done
priority: P1
area: [relay-loop, web, token-efficiency]
created: 2026-12-21
target_gain: "<1s worktree reuse, shared uv/python toolchains, visible code diffs & annotations, resilient live trace, lower prompt-cache churn"
---

## Changes
- **Warm slot worktrees** (`97d73fa`): reuse `slot-<slot>` via `checkout --detach --force` + `clean -fd`; emit immediate `preparing workspace` heartbeat.
- **Shared toolchains** (`be4e952`): symlink `<repo>/.tmp/venvs` into every worktree; installed `tla-ts` wrapper at `/usr/local/bin/tla` using Node 22; added `/opt/node22/bin` to `relay-agent@.service` `PATH`.
- **Code diff & review loop** (`2acf021`): automatic `worktree::collect_diff()`, `relay-notes` annotations, Orca-style split diff drawer, and repo-specialist `Review @agent` routing.
- **Live trace resilience** (`7d2482b`): 60s quiet pulse forces bounded trace-tail resync so `relayd` restarts never blank live output.
- **`omp`-style token efficiency**: `prompt_for_mode()` skips static boilerplate on resumed turns, keeps dynamic `pulse` append-only at the tail, and enforces >10 KB spill-to-`.tmp/`.

## Verification
- `relay-loop`: `46/46` unit tests passed.
- `web`: `32/32` unit tests passed.
- `ostore` L3 isolation: `2d2c5bd` (`145/145` passed; missing `relay/v2/*` returns `404` in `2ms`).
