---
id: "0021"
title: "Role lock + tla-ts review/attention/dispatch models + quantifiable taste ledger"
status: open
priority: P0
area: [relay-loop, tla-ts, attention, review]
created: 2026-12-25
target_gain: "Make review bounding and attention gating formal, enforce reviewer/self-iterator no-dispatch in code, and give design taste numbered claims"
---

## Decisions

- `@opencode` is the dedicated reviewer; `@opendesign` is the Relay
  self-iteration agent.
- Review SLA is 10 minutes; a task gets at most 3 automatic review rounds,
  then escalates to a human.
- A blind global `max_dispatch_depth = 1` conflicts with the deployed depth-5
  delegation/callback/fan-out design (feedback 0017/0018), so the one-layer
  rule is applied to the review topology: reviewer and self-iterator roles
  never dispatch, while executors keep the delegation budget.
- Design taste is a numbered, machine-checked claim ledger (`docs/taste.md`,
  `TC-01`..`TC-06`), with tla-ts models as the behavioural spec.

## Changes

- `web/spec/review_rounds.ts`: gate receipt required, diff-hash dedupe,
  3-round cap, 10-minute deadline escalation, fail never becomes passed.
- `web/spec/attention.ts`: L0/L1/L2 gate, noise never creates unread or L2,
  at most 3 visible L2 items.
- `web/spec/dispatch_depth.ts`: role lock, reviewer/self-iterator never
  dispatch, delegation depth <= 5, review escalation hop <= 6.
- `rs/relay-loop/src/main.rs`: new `role` config key (`executor` default,
  `reviewer`, `self_iterator`), `role_cannot_dispatch` enforced in
  `check_dispatch`; role prompt hints; prompt omits orchestration for locked
  roles.
- `docs/taste.md`: taste-claim ledger and tla-ts index.
- `Makefile`: `spec-check` runs the three new models.

## Verification

- `make test` on d2: DST 64/64, OTP, mailbox model, feedback ledger, mTLS/OTP
  integration passed.
- `cd rs/relay-loop && cargo test --offline`: 183 passed, 0 failed.
- tla-ts on d2: `review_rounds.ts` 181 distinct states / 0 errors;
  `attention.ts` 170 distinct / 0 errors; `dispatch_depth.ts` 22 distinct /
  0 errors.
- `md-lint check README.md AGENTS.md docs examples`: passed.

## Follow-ups

- Wire the 10-minute SLA timer and escalation to a human in the loop or
  mailbox scheduler.
- Enable `role = reviewer` / `role = self_iterator` in the deployed harnesses
  after review/self-iteration flow is wired end to end.
- UI Attention strip (<= 3 L2 items) and meaningful unread classification.
