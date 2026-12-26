---
id: "0026"
title: "Self-contained review packet, deterministic applet receipts, and no reviewer buck-passing"
status: open
priority: P0
area: [relay-loop, review, token-efficiency]
created: 2026-12-26
target_gain: "Reviewers judge the exact diff and applet receipts in one round instead of rediscovering the change or bouncing work across agents"
---

## Problem

A `review` task started cold in a fresh session on the reviewer's own worktree
(which can be a different repository than the executor's) while the forwarded
context carried only the report narrative.

- The reviewer never saw the diff or deterministic lint receipts.
- The escalation body asked the reviewer to `emit a crisp relay-dispatch to the
  best execution agent`, which is buck-passing.
- `post_lint` was opt-in, so most harnesses never ran the applets at all.
- A simple change therefore consumed several review rounds and tokens.

## Changes

- `rs/relay-loop/src/main.rs`:
  - `render_forwarded_report_packet` builds a self-contained review packet from
    the forwarded report JSON: status, diff file list, full-patch SHA-256,
    bounded diff patch, deterministic `notes`/lint receipts, and narrative.
  - `build_review_request_body` asks for ONE direct PASS/FAIL verdict, carries
    `diff_hash=<sha256>`, and forbids reviewer dispatch; the tier label no
    longer says "dispatch".
  - `parse_thread_page` / `ThreadReadback` collect `diff_hash=` from `review`
    bodies. `review_diff_already_reviewed` dedupes an unchanged diff: no second
    review is opened, and the loop records a `review_escalation` asking for a
    human decision instead.
  - Review prompts require the applets (`code-lint`, `md-lint`, `mr-lint`,
    `nmem-lint`, `mr-deliver`) and this harness's own `nmem_hint`.
  - `post_lint` defaults to `true`.
- `rs/relay-loop/src/worktree.rs`:
  - `DiffSummary` carries the full-patch SHA-256 (`hash`).
  - `run_post_lint` also runs `mr-lint check --file <mr-body> --branch <branch>`
    when a feature branch carries `.tmp/mr-body.md` or `mr-body.md`.
- `web/spec/review_packet.ts` + `Makefile`: tla-ts model of the one-round
  packet protocol (packet completeness, no reviewer dispatch, no duplicate diff
  review, direct executor bounce, bounded rounds) in `make spec-check`.

## Verification

- `tla web/spec/review_packet.ts`: 21 distinct states, 0 errors.
- `cargo test --offline` on d2: 200 passed, 0 failed.
- New tests: packet rendering (diff + receipts + narrative),
  review-request body (no dispatch, direct verdict, diff hash),
  review diff-hash parsing/dedupe, default `post_lint`, and mr-lint branch gate.

## Boundary

- The review packet is built from the report JSON the executor already emitted.
- A report with no diff (for example a read-only docs task) carries narrative
  and receipts only.
- `mr-lint` runs only when the worktree has a named feature branch and an MR
  narrative, so relay repo tasks that push directly stay unaffected.
