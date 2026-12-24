---
id: "0019"
title: "relay-feedback client POSTs a /v1/feedback route the server removed"
status: open
priority: P1
area: [feedback]
created: 2026-12-24
target_gain: "Durable structured feedback record in the maintained numbered ledger"
---

## Problem

d594534 adds `mbp_feedback` POST `/v1/feedback`; the route was deliberately retired by b96e348 and both GET and POST return 404. `src/mailbox/mailbox.c` has no `/v1/feedback` route, while `src/mbproto/mbproto.c`, `rs/relay-loop`, and `README.md` still targeted or documented it. Structured feedback now records into the maintained numbered ledger through `feedback_ledger_record` / `relay-ctl feedback`; record IDs are read back independently with `relay-ctl feedback --ledger DIR --show ID`.

## Provenance

- Source: opencode
- Category: protocol
- Severity: high
- Transport: maintained `feedback/` ledger (`feedback_ledger_record`)

## Verification

- Read back the immutable record by ID: `relay-ctl feedback --ledger <dir> --show 0019`.
