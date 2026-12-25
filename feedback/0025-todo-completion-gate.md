---
id: "0025"
title: "Todo-module completion gate: open inferred work cannot be dropped by a clean report"
status: open
priority: P0
area: [relay-loop, todo, review]
created: 2026-12-25
target_gain: "A status=ok report that leaves open work inferred by the existing Todo module automatically continues the same agent instead of ending the task"
---

## Problem

Relay's completion gate used to decide a report was terminal from structured
markers parsed out of that single report (`successor_id`, `relay-contract`,
`relay-wait`, `relay-dispatch`). A report that merely narrated pending work
("waiting for the build, then merge/deploy/verify") carried none of those
markers, so the task finished and nobody continued it (report #64047).

The web Auto-Todo module already inferred an open P0 `ci_mr` Todo for that
task/report pair. Completion should follow the Todo module's lifecycle state,
not a second set of prose regexes inside `relay-loop`.

## Changes

- `scripts/todo-eval.mjs`: evaluates a task message plus a provisional report
  by importing the canonical `web/dist/lib/todo.js` (`extractAutoTodos` +
  `mergeTrackedTodos`). No reimplementation of the Todo rules.
- `rs/relay-loop/src/main.rs`: after a clean `status=ok` report with no
  structured obligation, fetch the Todo projection for that task/report pair.
  If any non-done Todo remains, record `todo_gate: open ...` in the report and
  dispatch a `[relay-todo <id> attempt=N]` continuation task to the same agent
  in the same thread. After 3 automatic continuations the loop records a
  `review_escalation` for human decision instead of continuing forever.

## Verification

- `cargo test --offline` on d2 (including a regression that feeds the #64047
  task/report shape through the real Todo module and requires the open
  `ci_mr` Todo).
- `make docs-check`.

## Boundary

The gate runs only for clean executor reports that did not already emit a
`relay-dispatch`, `relay-wait`, `relay-contract`, incomplete `successor_id`,
review escalation, or async wait. Those paths keep their existing behavior.
