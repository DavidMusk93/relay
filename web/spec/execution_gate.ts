/**
 * Formal TLA+ (tla-ts) model of Relay BE Execution-Path Gate,
 * Bounded Deterministic Repair Loop, and SOTA Model Escalation
 * (rs/relay-loop/src/main.rs).
 *
 * Principle: "Execution-path gate > prose rules."
 * Weak/standard models cannot bypass lint/completion gates by ignoring prompts:
 * relay-loop intercepts post-turn output on the execution path, runs
 * deterministic checks, triggers a bounded repair pass if needed, and
 * self-escalates to a configured SOTA/specialist agent if retries are exhausted.
 *
 * Run:
 *   npx tla spec/execution_gate.ts
 */

let phase = "idle"; // "idle" | "running" | "gate_check" | "repairing" | "reported_ok" | "reported_degraded" | "escalated"
let gateStatus = "unknown"; // "unknown" | "pass" | "fail"
let gateRetries = 0;
let maxGateRetries = 2;
let depth = 0;
let maxDepth = 5;
let hasEscalationTarget = true;
let escalationInChain = false;
let selfEscalated = false;
let unverifiedOk = false;
let agentTier = "standard"; // "standard" | "sota"

// --- Actions ---

export function startStandardTask() {
  if (phase !== "idle") return;
  phase = "running";
  gateStatus = "unknown";
  gateRetries = 0;
  agentTier = "standard";
  hasEscalationTarget = true;
  escalationInChain = false;
}

export function startSotaTask() {
  if (phase !== "idle") return;
  phase = "running";
  gateStatus = "unknown";
  gateRetries = 0;
  agentTier = "sota";
  hasEscalationTarget = false;
  escalationInChain = true;
}

export function finishTurnToGate() {
  if (phase !== "running" && phase !== "repairing") return;
  phase = "gate_check";
}

export function gatePass() {
  if (phase !== "gate_check") return;
  gateStatus = "pass";
  phase = "reported_ok";
}

export function gateFailAndRepair() {
  if (phase !== "gate_check") return;
  if (gateRetries >= maxGateRetries) return;
  gateStatus = "fail";
  gateRetries = gateRetries + 1;
  phase = "repairing";
}

export function gateExhaustedEscalate() {
  if (phase !== "gate_check") return;
  if (gateRetries < maxGateRetries) return;
  if (!hasEscalationTarget || escalationInChain || agentTier === "sota") return;
  if (depth + 1 > maxDepth) return;
  gateStatus = "fail";
  depth = depth + 1;
  escalationInChain = true;
  phase = "escalated";
}

export function gateExhaustedDegrade() {
  if (phase !== "gate_check") return;
  if (gateRetries < maxGateRetries) return;
  // When no escalation target is available (or already SOTA / depth cap reached),
  // release an explicitly degraded report rather than falsely claiming ok.
  if (hasEscalationTarget && !escalationInChain && agentTier !== "sota" && depth + 1 <= maxDepth) return;
  gateStatus = "fail";
  phase = "reported_degraded";
}

export function resetForNextTask() {
  if (phase !== "reported_ok" && phase !== "reported_degraded" && phase !== "escalated") return;
  phase = "idle";
  gateStatus = "unknown";
  gateRetries = 0;
  depth = 0;
  escalationInChain = false;
}

// --- Safety Invariants ---

/** Never emit reported_ok when the deterministic gate failed or was skipped. */
export function invNoUnverifiedOk(): boolean {
  if (phase === "reported_ok") return gateStatus === "pass" && !unverifiedOk;
  return !unverifiedOk;
}

/** Deterministic repair retries are strictly bounded by maxGateRetries. */
export function invBoundedGateRetries(): boolean {
  return gateRetries <= maxGateRetries;
}

/** Escalation never exceeds maxDepth. */
export function invBoundedEscalationDepth(): boolean {
  return depth <= maxDepth;
}

/** An agent never self-escalates, and a SOTA agent never escalates further. */
export function invNoSelfOrSotaEscalation(): boolean {
  if (phase === "escalated" && agentTier === "sota") return false;
  return !selfEscalated;
}

/** Degraded or escalated outcomes always correspond to a failed gate. */
export function invDegradedOnlyOnGateFail(): boolean {
  if (phase === "reported_degraded" || phase === "escalated") {
    return gateStatus === "fail" && gateRetries === maxGateRetries;
  }
  return true;
}
