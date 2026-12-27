# Design taste: quantifiable and speakable

Taste is a numbered contract, not an adjective. Every claim below states the
desired quality, a measurable threshold, the check that enforces it, and the
evidence. A reviewer cites the claim id (`TC-xx`) instead of saying "it feels
cluttered".

## Layers

```text
+-----------------------+
| principle             |
| why this is better    |
+-----------------------+
           | decomposed into
           v
+-----------------------+
| taste claim (TC-xx)   |
| threshold + counterex |
+-----------------------+
           | enforced by
           v
+-----------------------+
| gate                  |
| tla / unit / perf     |
+-----------------------+
```

| Layer     | Artifact                                      | Owner               |
| --------- | --------------------------------------------- | ------------------- |
| principle | `docs/philosophy.md`, this document           | operator            |
| claim     | numbered `TC-xx` row with threshold           | operator + reviewer |
| gate      | tla-ts spec, unit test, perf or DOM assertion | code, CI            |

## Baseline claims

| ID    | Claim                                          | Threshold                                                                                           | Gate                                                                         |
| ----- | ---------------------------------------------- | --------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| TC-01 | The first screen shows only what needs a human | at most 3 visible "needs you" items, each conclusion first, <= 450 chars                            | `web/spec/attention.ts` + FE test                                            |
| TC-02 | Process noise does not interrupt               | duplicate heartbeats produce no unread and no notification                                          | `web/spec/attention.ts` + notify planner tests                               |
| TC-03 | Task cards lead with the conclusion            | default view: one-line outcome + delta since last visit + next action                               | FE snapshot / DOM assertions                                                 |
| TC-04 | Emphasis is singular                           | one accent semantics (Needs you); state not encoded by hue alone                                    | CSS integrity gate + accessibility check                                     |
| TC-05 | Performance is part of taste                   | first paint, render p95, scroll p95, state payload within budget                                    | `make perf-check`, `scripts/perf/budget.json`                                |
| TC-06 | Review is bounded and predictable              | end-to-end review p95 <= 10 min; 100% escalated at 10 min; cap 3 rounds                             | `web/spec/review_rounds.ts` + mailbox/loop unit tests                        |
| TC-07 | Token usage is budgeted and cache-disciplined  | thread/task token cap breach = 0; steady-state prompt cache hit >= 75%; wasted token ratio <= 15%   | `web/spec/budget_tree.ts` + `web/spec/session_budget.ts` + `budget.rs` tests |
| TC-08 | Divergent exploration is fast and bounded      | at most 3 parallel branches, <= 30K tokens/branch, <= 1 promoted winner, 0 orphan losers            | `web/spec/branch_race.ts` + `explore.rs` tests                               |
| TC-09 | Execution escalates monotonically on receipts  | Tier-0 deterministic gate first; Tier-1 -> Tier-2 escalation requires failure receipt; 0 downgrades | `web/spec/tier_escalation.ts` + `tier.rs` tests                              |
| TC-10 | Formal coverage is complete and non-vacuous    | 100% of `web/spec/*.ts` in `make spec-check`; critical specs verified by `make spec-mutate`         | `make spec-check` + `make spec-mutate`                                       |

## tla-ts as the cornerstone

Behavioural claims are modelled before they are implemented. The model is the
spec: invariants live in TypeScript, TLC searches the reachable state space,
and a mutation that breaks a guard trips a named invariant.

| Model                              | Contract                                                                 |
| ---------------------------------- | ------------------------------------------------------------------------ |
| `web/spec/review_rounds.ts`        | gate receipt required, diff hash dedupe, 3-round cap, 10-minute SLA      |
| `web/spec/review_packet.ts`        | packet carries diff+receipts, no reviewer dispatch, no duplicate review  |
| `web/spec/attention.ts`            | L0/L1/L2 gate, no unread for noise, at most 3 visible L2 items           |
| `web/spec/dispatch_depth.ts`       | role lock: reviewer/self-iterator never dispatch, depth <= 5 (+1 review) |
| `web/spec/agent_dispatch.ts`       | multi-target dispatch, self/cap/depth bounds                             |
| `web/spec/dispatch_scheduler.ts`   | capacity, work-conserving fan-out, no same-thread hotspot                |
| `web/spec/execution_gate.ts`       | execution-path gate retries and bounded escalation                       |
| `web/spec/fanout_join.ts`          | fan-out/fan-in join barrier wake semantics                               |
| `web/spec/notify_planner.ts`       | desktop notification dedupe, cooldown and visibility                     |
| `web/spec/notify_delivery_gate.ts` | presence (visible + focused), sleep/suspension delivery, cold start      |
| `web/spec/session_budget.ts`       | session token budget and hard rotation                                   |
| `web/spec/budget_tree.ts`          | hierarchical thread/task token caps and wrap-up dispatch gate            |
| `web/spec/tier_escalation.ts`      | receipt-gated monotonic Tier-0 -> Tier-1 -> Tier-2 escalation            |
| `web/spec/branch_race.ts`          | bounded 3-branch micro-budget exploration, single winner, loser cleanup  |

Run every spec with `make spec-check` (`scripts/toolchain.sh tla-fetch` auto-installs `tla-ts` when missing). Each run must report 0 errors and print the generated state count.

## Roles and review policy

| Role            | Harness example  | Dispatch                                          | Review behaviour                                  |
| --------------- | ---------------- | ------------------------------------------------- | ------------------------------------------------- |
| `executor`      | `fd`, `se`, `gw` | delegation within depth 5; review handoff allowed | reports after the deterministic gate              |
| `reviewer`      | `opencode`       | never                                             | read-only verdict; 10 min SLA, max 3 rounds       |
| `self_iterator` | `opendesign`     | never                                             | proposes, gates, self-repairs, then asks reviewer |

`role` is a relay-loop config key; the default is `executor` so existing
harnesses keep working. The dedicated reviewer and self-iteration agent are
configured with `role = reviewer` / `role = self_iterator` on the host that
owns them.

## Status

The claim thresholds are a first baseline and are calibrated after a week of
real use. New claims are added as immutable numbered rows; existing thresholds
are changed only with a feedback record that names the counterexample.
