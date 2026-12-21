---
id: "0003"
title: "MR CI stage boundary (pre-merge vs [Pipeline][after merge] )"
status: done
priority: P0
area: [policy, flowkit, ci]
created: 2026-12-20
target_gain: "Agents never block or poll post-merge CI logs under default MR delivery"
---

## Problem
- Decision `nmem 2ff0d4a1` existed only in `nmem`, missing from `team-rules.md` and `flowkit/AGENTS.md`.
- Long-running `#9127` polled CI checks without the stage boundary in its prompt/policy.

## Fix
- Added `## MR CI Stage Boundary (nmem: 2ff0d4a1)` to `d2-ts:/etc/relay-agents/team-rules.md`.
- Added the exact rule to `flowkit/AGENTS.md` (`d6f167a4` on `main`, passed `md-lint` and `.githooks/pre-commit`).
- Stopped `#9127` (`PID 3377443`) and re-dispatched corrected `#10452`.

## Verification
- `web/spec/mr_ci_gate.ts` (`npx tla spec/mr_ci_gate.ts`): `1153` generated, `96` distinct, depth `6`, `0` violations.
- Commits: `03938db` (relay), `d6f167a4` (flowkit).
