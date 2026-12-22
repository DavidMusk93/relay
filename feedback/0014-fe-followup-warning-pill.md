---
id: "0014"
title: "Render followup incomplete successor_id notes as warning pills in Relay FE"
status: done
priority: P1
area: [web, ux, observability]
created: 2026-12-22
target_gain: "Operators immediately spot unfinished long-horizon tasks carrying successor_id without digging through traces"
---

## Problem
When `relay-loop` (`c801f3c`) emits `followup: incomplete (successor=<id>)` into `report.notes`, `reportNotes()` fell through to plain bullet text instead of surfacing it as an actionable status pill.

## Fix
- `web/src/app.ts`: render `followup: ...` notes as `.meta-pill.followup-pill` in `.meta-pills`.
- `web/style.css`: highlight `.meta-pill.followup-pill` with `--warn` border and bold monospace typography.

## Verification
- `cd /root/relay/web && npm run build && npm test`: `44/44` passed.
