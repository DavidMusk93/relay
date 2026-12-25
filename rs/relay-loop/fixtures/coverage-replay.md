# Coverage replay fixtures

Every case here is a real `L1 review` the operator received: a report whose open
`relay-contract` items were already carried by active sibling tasks escalated
because the loop that read it predated the typed coverage gate. The fixture
replays the mailbox data through `evaluate_acceptance_coverage` so the gate is
measured against history instead of a report written next to the
implementation.

| Case             | Report                                                     | Open items                                                                                                                                                                                     | Carriers                                                                                                                                                                                                                                        | Expected `covered_by`   |
| ---------------- | ---------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------- |
| L1 review #39731 | #39729 (task #33285, `@se`, 2026-12-24T14:48Z)             | `paired-performance-and-ablations`, `isolated-dir-withdraw-at-window-end`, `original-DCDN`                                                                                                     | #38157 queued, #38089 running (explicit env-owner bindings; `original-DCDN` unrecoverable naming #38089)                                                                                                                                        | `[38089, 38157]`        |
| (L1 review)      | #39856 (task #36996, `@se`, 2026-12-24T14:57Z)             | `paired-performance-and-ablations`                                                                                                                                                             | #38157 queued                                                                                                                                                                                                                                   | `[38157]`               |
| L1 review #23600 | #23598 (task #22023, `@opencode`, 2026-12-24)              | `release-artifact-abi-gate` (approval-pending), `online-effect` (out-of-scope)                                                                                                                 | #22923 queued read-only                                                                                                                                                                                                                         | `[22923]`               |
| (L1 review)      | #28819 (task #17922, `@velox`, 2026-12-24T10:47Z)          | `source-host-allocation-receipt`, `paired-performance-and-ablations`, `dcdn-corpus`                                                                                                            | #18532 queued `@lead` approval, #22693 watcher (#28285 `relay-wait`), #17105 running topic carrier (also #26782 queued); successor #17105                                                                                                       | `[17105]`               |
| L1 review #29891 | #29887 (task #18056, `@velox`, 2026-12-24)                 | `probe-upstreaming`, `source-host-allocation-receipt`, `paired-performance-and-ablations`, `dcdn-corpus`                                                                                       | #29077/#30658 queued probe carriers, #18532→#28035 queued `@lead` approval, #17105 running topic carrier, #22693 watcher (#28285 `relay-wait`)                                                                                                  | `[29077, 17105]`        |
| L1 review #29811 | #29810 (task #17854, `@velox`, 2026-12-24T11:05Z)          | `source-host-allocation-receipt`, `paired-performance-and-ablations`, `dcdn-original-corpus`                                                                                                   | #18532→#28035 queued `@lead` approval, #17105 running topic carrier (no literal item id), #22693 watcher (#28285 `relay-wait`)                                                                                                                  | `[17105]`               |
| L1 review #29701 | #29695 (task #26655, `@e2e`, 2026-12-24)                   | `strict-type-and-seal-ownership`, `private-cube-final-sha` (operator halt)                                                                                                                     | #28975 queued (status-annotated head `#28975（queued）`); successor `#28975 (queued @flowkit, existing)`                                                                                                                                        | `[28975]`               |
| L1 review #34487 | #34485 (task #27748, `@opencode`, 2026-12-24T12:50–12:59Z) | `#17105 paired sampling started` (head cites `#33285 (queued)` and `#32962`)                                                                                                                   | #33285 queued carrier, #32962 queued MR !1435 prereq; default page >3s / 37 reviews / `has_more=true`                                                                                                                                           | `[33285]`               |
| L1 review #34942 | #34941 (task #20788, `@flowkit`, 2026-12-24T13:00–13:15Z)  | `native-multi-block-publish-api`, `worker-trigger-and-receipt`                                                                                                                                 | #20409/#21722 running, #27212/#24322 queued across pages; successor #24322; default page >3s / 36 reviews / `has_more=true`                                                                                                                     | `[20409, 24322]`        |
| L1 review #32741 | #32739 (task #31718, `@e2e`, 2026-12-24T12:09–12:19Z)      | `effective-off-arm-merged` (MR !1435), `source-host-allocation-receipt`, `final-switchable-worker-manifest`, `candidate-process-read-106`, `paired-performance-and-ablations`, `original-DCDN` | #17894/#32924 MR !1435 carriers, #24911 queued manifest, #20989/#30658/#29077 paired carriers, #18532→#28035→#32595 queued `@lead` approval, `original-DCDN` external-owner unrecoverable; default page 201 msgs / 35 reviews / `has_more=true` | `[17894, 24911, 20989]` |
| L1 review #36365 | #36362 (task #22697, `@flowkit`, 2026-12-24)               | `differential-performance-tlb`, `differential-performance-dcdn`                                                                                                                                | #33285 queued cross-task owner reference, #28285 `relay-wait` and #33412 external-owner structured `relay-blocker` terminal reports, #17105/#17894/#20576/#22693 done                                                                           | `[33285]`               |
| L1 review #37398 | #37397 (task #23885, `@flowkit`, 2026-12-24T13:51Z)        | `differential-performance-tlb`, `differential-performance-dcdn`                                                                                                                                | #33285 queued cross-task owner reference (cites #17105), #18532 queued `@lead` approval, #17105/#17894/#20576 done owners, DCDN `owner response missing`; default page 6,288,354 B / `curl -m 3` rc=28 at 81,920 B                              | `[33285]`               |

`queued_receipts` replays settled subtasks whose delegation callback `msg` is
still queued in the parent inbox: an open item explicitly delegated to that
subtask is covered so the parent does not duplicate dispatch before processing
the receipt.

Report #37729 / L1 review #37731 is intentionally not a `COVERAGE_REPLAYS` case:
its `isolated-dir-withdraw-at-window-end` item only states a future 15:30Z
cleanup window and names no owner, so a complete readback confirms it as
uncovered rather than fully covered. `REPORT_37729` stays available for the
dedicated `report_37729_paginated_review_budget_time_deferred_and_rc28_unknown`
regression, which replays the 6.2 MB / 201-message / 28-review thread:
paginated readback recovers all 28 reviews and the queued `#33285` owner, the
28-review budget halts auto-escalation, `curl -m 3` rc=28 and non-2xx/non-JSON
reads report `review_count=-1` and `LookupUnavailable`, truncation reports
`ReadbackIncomplete`, a time-deferred `relay-wait after:` or explicit owner
task binding defers the window item, and unowned/wrong-env/truly uncovered
items still escalate.

Each case also replays twice as a negative control: with the carriers and
external deferral context removed the same report must produce `Uncovered`, and
an `unavailable` readback must produce `LookupUnavailable`. A gate that
suppressed unconditionally would pass the first assertion and fail these.

## Adding a case

1. Copy the report's fenced `relay-contract` block into a new
   `CoverageReplay` constant in `coverage_replay.rs`.
2. Add the sibling tasks, queued `@lead` messages, done tasks, direct reports
   (with their `relay-wait` flag), and incomplete `successor_id` declaration the
   readback returned for that thread.
3. Register the constant in `COVERAGE_REPLAYS`.

`src/main.rs` includes this file inside `mod tests`; no other change is needed.

## Sanitisation

Bodies keep every token the gate matches — contract item ids, task ids, task
states — but host names, IP addresses and absolute host paths are replaced with
placeholders (`node-source`, `/srv/relay-fixture/scale-run`) and long digests
are elided with `…`, per the repository privacy rule.
