# Relay Feedback Ledger

Inspired by `ai-gen/feedback/`, every operator correction or architectural defect becomes an immutable numbered record bound to concrete verification (unit tests, `tla-ts` specs, and commits).

| ID | Title | Status | Gate / Verification | Commit |
|---|---|---|---|---|
| [0001](0001-fe-unified-composer-and-open-task.md) | Unified `composerTarget()` and `openTask()` state machine | done | `web/spec/interactions.ts` (`1082` states, `0` errors) | `40fdf7f`, `fe6fe8f`, `56ecfdc` |
| [0002](0002-fe-lifecycle-and-ownership.md) | FE refresh lifecycle, deep-link ownership, latest owner, and dismiss cache key | done | `web/spec/lifecycle_ownership.ts` (`3901` states, `0` errors) | `56ecfdc` |
| [0003](0003-mr-ci-stage-boundary.md) | MR CI stage boundary (`pre-merge` vs `[Pipeline][after merge] `) | done | `web/spec/mr_ci_gate.ts` (`1153` states, `0` errors) + `flowkit AGENTS.md` | `03938db`, `d6f167a4` |
| [0004](0004-traex-4070-backoff-and-terminal-status.md) | `traex code=4070` rate-limit backoff and truthful partial-output error status | done | `web/spec/loop_retry.ts` + `cargo test` (`46/46`) | `c2f2678`, `63c9643`, `d21d6df` |
| [0005](0005-worktree-toolchains-diff-and-token-efficiency.md) | Warm shared worktrees, Orca-style diff drawer, 60s trace resync, and `omp` token rules | done | `cargo test` (`46/46`) + `npm test` (`32/32`) | `97d73fa`, `2acf021`, `7d2482b`, `be4e952` |
| [0006](0006-audit-gaps-and-feedback-removal.md) | Audit close-out: remove FE/BE feedback leftovers and register `layerfs-mcp` | done | `make release` + `npm test` (`32/32`) + 3/3 deploy | `b96e348` |
| [0007](0007-css-integrity-gate.md) | Mechanical CSS/HTML integrity gate in `npm test` | done | `web/test/css-integrity.test.mjs` (`37/37`) | `3bf989d` |
| [0008](0008-process-group-reap-and-grep-guard.md) | First-principles fix for orphan grep storms (PGID reap + fail-fast guard) | done | `cargo test` (`46/46`) + wrapper probe | `5072c32` |
| [0009](0009-intelligent-ui-charts.md) | Intelligent UI charts: compact layout, subplots, shared crosshair hover | done | `web/test/charts.test.mjs` (`42/42`) + 3/3 deploy | `73caa68`, `f88a849`, `a4c8e30`, `c4caa46`, `83787f3`, `050656f`, `4e20e5c` |
| [0010](0010-session-budget-and-silence-kill-retry.md) | Shift-left TLA+ for `#10693`: hard token rotation & silence-kill rate-limit retry | done | `loop_retry.ts` (`62` states) + `session_budget.ts` (`173` states) + `cargo test` (`48/48`) | `24db0ba` |
| [0011](0011-long-horizon-done-gate-and-team-rules.md) | Long-horizon done gate, anti-passive-wait, and background probe drain | done | `nmem_hint` + `d2-ts:/etc/relay-agents/team-rules.md` | `17591c7` |
| [0012](0012-followup-successor-note.md) | Surface incomplete `successor_id` handoffs as `followup` notes | done | `cargo test` (`extract_successor_id_flags_unfinished_handoffs`) | `c801f3c` |
| [0013](0013-diff-anchor-merge-base.md) | Anchor `collect_diff()` to `merge-base(base_ref, HEAD)` | done | `cargo test` (`50/50`) | `daa5656` |
| [0014](0014-fe-followup-warning-pill.md) | Render `followup: incomplete` notes as warning pills in Relay FE | done | `web` `npm test` (`44/44`) | `b98dcb4` |
| [0015](0015-code-lint-per-file-and-narrative-guard.md) | Protect `relay-dispatch` from wakeup overwrite & skip `HEAD` in `diff_anchor` | done | `cargo test` (`55/55`) + `d2-ts` rebuild | `e430954` |
| [0016](0016-agent-dispatch-tla-and-parser-fixes.md) | TLA+ verified agent dispatch: fix header leak, multi-target fan-out, round-trip handoff | done | `agent_dispatch.ts` (`58` states) + `cargo test` (`56/56`) | `bad646f` |
| [0017](0017-delegate-callback-and-depth-5.md) | Raise `max_dispatch_depth` to `5` & auto-wake upstream caller after delegated report | done | `cargo test` (`57/57`) + `d2-ts` deploy | `5c29d1f` |
| [0018](0018-execution-gate-and-fanout-join.md) | Execution-path gate, SOTA escalation, and fan-out/fan-in join barrier | done | `execution_gate.ts` (`31` states) + `fanout_join.ts` (`45` states) + `cargo test` (`60/60`) | pending |
