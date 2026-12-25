---
id: "0022"
title: "Review SLA enforcement: 10m escalation thread, priority poll lane, and Todo surfacing"
status: open
priority: P0
area: [mailbox, review, attention]
created: 2026-12-25
target_gain: "Review is bounded to 10 minutes and never sits behind normal tasks; overdue reviews surface as a P0 human todo"
---

## Problem

The per-thread auto-review cap (3) existed, but a stalled `review` message had
no deadline: a reviewer busy with normal `task`/`msg` work could leave a review
queued indefinitely, and nothing told the operator it was overdue.

## Changes

- `src/mailbox/mailbox.c`:
  - `message_priority`: `control/shutdown` > `review` > `task` > `msg` >
    `probe` > other; `handle_poll` sorts deliverable queue entries by
    `(priority, message id)`, preserving FIFO within a class.
  - `review_escalate` Raft command: when the leader observes a queued/running
    `review` older than `REVIEW_SLA_MS` (10 minutes), it proposes an escalation
    record; apply dedupes by `reply_to` so retries/replays never duplicate it.
  - `review_escalation` is a record-only message kind in the same thread:
    `from=system`, body names the review id, wait seconds, state and owner.
  - `review_sla_thread`: leader-only 5s scan; followers never escalate.
- `web/src/lib/todo.ts`: unresolved `review_escalation` becomes a P0
  `review_sla` Todo (`Review SLA · 需人工决策`), resolved/dismissed by a later
  report or dismissal; `web/test/todo.test.mjs` covers all three cases.
- `docs/taste.md` TC-06 and `web/spec/review_rounds.ts` are the formal contract.

## Verification

- `make test` (d2): DST 64/64, OTP, mailbox model (including escalation dedupe
  checks), feedback ledger, mTLS/OTP integration passed.
- `npm run build && node --test web/test/*.test.mjs`: 122/122 passed; `web/dist`
  rebuilt.
- `cargo test --offline`: 183 passed (no Rust change in this record).
- tla-ts on d2: `review_rounds.ts` 192 distinct states / 0 errors;
  `make spec-check` green.

## Boundary

The 10-minute expiry is checked by the Raft leader's 5s scan, not by a client
clock; an offline leader pauses escalation until a new leader is elected. The
review verdict remains free-form until the structured verdict schema lands.
