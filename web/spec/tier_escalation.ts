/**
 * Formal TLA+ (tla-ts) model of receipt-gated monotonic model tier escalation
 * (rs/relay-loop/src/tier.rs).
 *
 * Tiers:
 *   0 = deterministic gate / applet (0 tokens)
 *   1 = fast / cheap model
 *   2 = frontier / strong model
 *
 * Guarantees:
 *   1. Tier transitions are strictly monotonic (no Tier-2 -> Tier-1 ping-pong).
 *   2. Escalating to Tier-2 requires a concrete failure receipt from Tier-1.
 *   3. Total escalations per task are bounded (<= 2) before human handoff.
 *
 * Run:
 *   tla web/spec/tier_escalation.ts
 */

let tier = 0;                 // 0 | 1 | 2
let maxTierSeen = 0;
let status = "pending";       // "pending" | "running" | "failed" | "passed" | "human"
let hasFailureReceipt = false;
let escalations = 0;
let unreceiptedEscalation = false;

// --- Actions ---

export function tier0Pass() {
  if (status !== "pending" || tier !== 0) return;
  status = "passed";
}

export function tier0NeedsLlm() {
  if (status !== "pending" || tier !== 0) return;
  tier = 1;
  maxTierSeen = 1;
  status = "running";
  hasFailureReceipt = false;
  escalations = escalations + 1;
}

export function tier1Pass() {
  if (status !== "running" || tier !== 1) return;
  status = "passed";
}

export function tier1FailWithReceipt() {
  if (status !== "running" || tier !== 1) return;
  status = "failed";
  hasFailureReceipt = true;
}

export function tier1FailNoReceipt() {
  if (status !== "running" || tier !== 1) return;
  status = "failed";
  hasFailureReceipt = false;
}

export function escalateToTier2() {
  if (status !== "failed" || tier !== 1) return;
  if (!hasFailureReceipt) {
    // Guard: refuse blind escalation without a deterministic failure receipt.
    status = "human";
    return;
  }
  tier = 2;
  maxTierSeen = 2;
  status = "running";
  escalations = escalations + 1;
}

export function tier2Pass() {
  if (status !== "running" || tier !== 2) return;
  status = "passed";
}

export function tier2FailToHuman() {
  if (status !== "running" || tier !== 2) return;
  // Terminal: never downgrade back to Tier-1.
  status = "human";
}

// --- Safety Invariants ---

/** Tier never decreases once escalated. */
export function invMonotonicTier(): boolean {
  return tier >= maxTierSeen;
}

/** Entering Tier-2 always requires a deterministic failure receipt. */
export function invEscalationRequiresReceipt(): boolean {
  if (tier === 2) {
    return hasFailureReceipt && !unreceiptedEscalation;
  }
  return !unreceiptedEscalation;
}

/** Total tier escalations per task never exceed 2 (0->1->2). */
export function invBoundedEscalations(): boolean {
  return escalations <= 2;
}
