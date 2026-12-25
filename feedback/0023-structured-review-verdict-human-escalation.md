---
id: "0023"
title: "Structured review verdict (pass/fail) and human escalation at round 3 or budget exhaustion"
status: open
priority: P0
area: [relay-loop, review, escalation]
created: 2026-12-25
target_gain: "Review outcomes become machine-readable, and exhausted review loops stop silently by escalating to the operator"
---

## Problem

A `review` task's report was free-form prose and the executor-side 3-round
budget only wrote a report note when exhausted; no durable signal reached the
operator, and a reviewer could finish without stating pass or fail.

## Changes

- `rs/relay-loop/src/main.rs`:
  - `ReviewVerdict` + `parse_review_verdict`: parses fenced
    `relay-verdict` blocks (JSON or `verdict: pass|fail`), explicit
    `VERDICT: PASS|FAIL` lines including markdown and `+Ns >>` trace prefixes;
    generic prose containing "fail" is ignored. Missing verdict => Unknown.
  - Reviewer reports carry `verdict: {result, source}` in the report JSON and a
    `verdict: <result> (<source>)` note; reviewer prompt asks for an explicit
    verdict.
  - Non-pass / unknown verdict at round >= 3 (`MAX_THREAD_AUTO_REVIEWS`) or
    executor thread budget exhaustion sends a `review_escalation` record
    (deduped via thread readback's new `review_escalated` flag) that the FE
    surfaces as a P0 `review_sla` Todo.
- `ThreadPage` / `ThreadReadback` track `review_escalated`.

## Verification

- `cargo test --offline` on d2: 186 passed, 0 failed (new tests:
  `review_verdict_parses_explicit_lines_blocks_and_json`,
  `review_report_json_carries_machine_readable_verdict`,
  `thread_page_marks_review_escalation_records`).

## Boundary

A `fail`/`unknown` verdict before round 3 is logged and recorded in the report,
but automatic bounce-back to the executor is not wired yet; the operator Todo
and slack of manual dispatch still cover it.
