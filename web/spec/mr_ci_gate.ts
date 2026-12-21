/**
 * Formal TLA+ (tla-ts) model of MR CI Stage Gate Policy (nmem: 2ff0d4a1).
 *
 * Contracts:
 *   "mr"      -> default MR delivery (gates pre-merge checks only)
 *   "release" -> explicit release contract (gates pre-merge AND post checks)
 *
 * Check classification:
 *   "pre"     -> any check without exact prefix "[Pipeline][after merge] "
 *   "post"    -> exact prefix "[Pipeline][after merge] " with non-empty suffix
 *
 * Check status:
 *   "pending" | "failed" | "succeeded" | "neutral"
 *
 * Run:
 *   npx tla spec/mr_ci_gate.ts
 */

let contract = "mr";        // "mr" | "release"
let preStatus = "pending";  // "pending" | "failed" | "succeeded" | "neutral"
let postStatus = "pending"; // "pending" | "failed" | "succeeded" | "neutral"
let shaMatches = true;
let enumComplete = true;
let agentBlocked = true;
let agentPollingPost = false;
let reportedPostRaw = "pending";
let delivered = false;

function isPassing(s: string): boolean {
  return s === "succeeded" || s === "neutral";
}

function shouldGatePost(): boolean {
  return contract === "release";
}

function canDeliver(): boolean {
  if (!shaMatches || !enumComplete) return false;
  if (!isPassing(preStatus)) return false;
  if (shouldGatePost() && !isPassing(postStatus)) return false;
  return true;
}

function recomputeDecision() {
  delivered = canDeliver();
  agentBlocked = !delivered;
  agentPollingPost = !delivered && shouldGatePost() && postStatus === "pending";
  // Always preserve raw post status verbatim (never rewrite pending/failed to succeeded).
  reportedPostRaw = postStatus;
}

// --- Actions ---

export function selectMrContract() {
  contract = "mr";
  recomputeDecision();
}

export function selectReleaseContract() {
  contract = "release";
  recomputeDecision();
}

export function preSucceeds() {
  preStatus = "succeeded";
  recomputeDecision();
}

export function preNeutral() {
  preStatus = "neutral";
  recomputeDecision();
}

export function preFails() {
  preStatus = "failed";
  recomputeDecision();
}

export function postPending() {
  postStatus = "pending";
  recomputeDecision();
}

export function postFails() {
  postStatus = "failed";
  recomputeDecision();
}

export function postSucceeds() {
  postStatus = "succeeded";
  recomputeDecision();
}

export function shaDrift() {
  shaMatches = false;
  recomputeDecision();
}

export function shaAligned() {
  shaMatches = true;
  recomputeDecision();
}

export function enumTruncated() {
  enumComplete = false;
  recomputeDecision();
}

export function enumRestored() {
  enumComplete = true;
  recomputeDecision();
}

// --- Safety Invariants ---

/** MR contract must NEVER block on post-merge checks when pre-merge is green and aligned. */
export function invMrNeverBlockedByPost(): boolean {
  if (contract === "mr" && shaMatches && enumComplete && isPassing(preStatus)) {
    return delivered && !agentBlocked && !agentPollingPost;
  }
  return true;
}

/** MR contract must NEVER poll post-merge check logs. */
export function invMrNeverPollsPost(): boolean {
  if (contract === "mr") {
    return !agentPollingPost;
  }
  return true;
}

/** Release contract MUST reject pending or failed post-merge checks. */
export function invReleaseGatesPost(): boolean {
  if (contract === "release" && !isPassing(postStatus)) {
    return !delivered;
  }
  return true;
}

/** Pre-merge failure, SHA drift, or truncated enumeration MUST always block delivery. */
export function invPreAndIdentityAlwaysGated(): boolean {
  if (!shaMatches || !enumComplete || !isPassing(preStatus)) {
    return !delivered;
  }
  return true;
}

/** Raw post status must never be falsified or rewritten to succeeded. */
export function invPostStatusPreservedVerbatim(): boolean {
  return reportedPostRaw === postStatus;
}
