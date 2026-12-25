---
id: "0024"
title: "Review fail bounce-back before round 3 + Attention bar and meaningful unread"
status: open
priority: P0
area: [relay-loop, web, attention]
created: 2026-12-25
target_gain: "Close the review self-correction loop without human noise, and make the first screen show only what needs a human"
---

## Changes

- `rs/relay-loop/src/main.rs`:
  - `review_bounce_target`: picks the last agent in the review task chain (or
    the sender), refusing self, `lead`, `system`, `agy-dev`.
  - A `fail` verdict at round < 3 sends a `task` back to the executor with the
    review findings and round counter, silently (no human wake-up); round >= 3
    or `unknown` still escalates via `review_escalation`.
- `web/src/lib/view.ts`: `selectAttentionItems(todos, max=3)` — unresolved
  items only, P0 > P1 > P2, then newest, hard cap 3.
- `web/src/app.ts` + `web/index.html` + `web/style.css`: Attention bar above
  the feed (`#attentionBar`) showing the top three items with one-click jump;
  unread classification skips routing lines and status-only reports
  (`reportSignal(...) === 'status'`).
- `web/test/view.test.mjs`: selection/cap/ordering test.

## Verification

- `cargo test --offline` on d2: 187 passed, 0 failed.
- `npm run build && node --test web/test/*.test.mjs`: 123/123 passed;
  `web/dist` rebuilt.

## Boundary

Attention bar is driven by the existing deterministic Todo extractor; it does
not yet include the per-thread structured `verdict` pill or a server-side
attention projection.
