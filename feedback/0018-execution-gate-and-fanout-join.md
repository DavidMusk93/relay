# 0018 — Execution-Path Gate, SOTA Escalation & Fan-Out/Fan-In Join Barrier

## Context
- External architectural input: *智能体的工业革命：用流程确定性对抗推理随机性* (`xicilion/thoughts`).
- Core thesis applied to Relay BE:
  1. **Execution-path gate > prose rules**: Weak/standard models skip or misread prose rules (`team-rules.md`), while piling more prose onto prompts turns into a "cage" for SOTA models. Deterministic quality gates (`post_lint`, empty-output check) must sit on the **execution path** inside `relay-loop` with a bounded automatic repair loop (`max_gate_retries`) instead of passively noting failures and emitting `status: "ok"`.
  2. **Self-organizing multi-agent orchestration**: Parallel fan-out (`K >= 2` subtasks) previously woke the coordinator prematurely on every single child completion; failed standard-tier tasks had no automatic escalation path to a SOTA model agent.

## Formal TLA+ Models (Shift-Left)
- [`web/spec/execution_gate.ts`](../web/spec/execution_gate.ts): 31 states, 22 distinct, depth 8, 0 errors.
  - Proves `invNoUnverifiedOk`, `invBoundedGateRetries`, `invBoundedEscalationDepth`, `invNoSelfOrSotaEscalation`, `invDegradedOnlyOnGateFail`.
- [`web/spec/fanout_join.ts`](../web/spec/fanout_join.ts): 45 states, 26 distinct, depth 6, 0 errors.
  - Proves `invNoPrematureWake`, `invAtMostOnceWake`, `invSettledBounded`, `invJoinedMeansAllSettled`, `invTimeoutWakesOnce`.
  - Caught a real late-callback edge case after timeout (`settled` vs `lateIgnored`) before writing Rust code.

## Relay BE Implementation (`rs/relay-loop/src/main.rs`)
- New harness config keys:
  - `agent_tier = standard | sota | specialist`
  - `max_gate_retries = 1` (cap `3`)
  - `escalation_agent = <agent>` (ready for upcoming SOTA model agent)
  - `join_timeout = 600` (clamp `30..3600`)
- `evaluate_execution_gate()` + bounded repair loop in `process_task()`: intercepts lint/empty-output failures before `status: "ok"`, feeds exact mechanical errors back to the same session, and degrades `result.succeeded = false` if retries exhaust.
- `escalation_target()` + automatic structured handoff to `@<escalation_agent>` on degraded/failed non-SOTA tasks.
- `JoinBarrier`: tracks `K >= 2` parallel dispatches per parent task, holds intermediate child callbacks, wakes the coordinator **once** with a synthesized multi-child summary when all settle (or on bounded `join_timeout`), and ignores late duplicates.
