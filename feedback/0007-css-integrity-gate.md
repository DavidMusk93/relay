---
id: "0007"
title: "Mechanical CSS/HTML integrity gate in npm test"
status: done
priority: P1
area: [web, testing, harness]
created: 2026-12-21
target_gain: "Catch undefined CSS tokens, mismatched tab grid column counts, and accidental --feed width clamps before commit"
---

## Problem
- Removing the `Feedback` tab left `repeat(3, 1fr)` / `repeat(5, 1fr)` dead columns.
- A stale `@media (min-width: 1500px) { :root { --feed: 1040px; } }` override silently undid widening `--feed`.
- Undefined `--border`, `--fg`, and `--faint-soft` tokens degraded silently.

## Fix
- Added `web/test/css-integrity.test.mjs` running automatically inside `npm test`:
  - verifies every `var(--token)` without fallback is defined;
  - verifies `.tabs` and `.mobile-nav` `repeat(N, 1fr)` counts match `index.html` button counts;
  - forbids clamping `--feed` to a fixed narrow pixel value;
  - forbids retired `feedback` UI selectors from re-appearing.
- Immediately caught and fixed real undefined `--faint-soft` (`.probe-row .kind.probe`) and unguarded `--node` (`.entry.live::before`).

## Verification
- `web` `npm test`: `37/37` passed (`css-integrity` + unit tests).
