/**
 * Formal TLA+ (tla-ts) model of Relay's self-contained review packet protocol
 * (rs/relay-loop/src/main.rs: preflight_forwarded_reports, review escalation,
 * parse_thread_page review diff hashes).
 *
 * Contract under test:
 *   - a review request is queued only when the executor attached deterministic
 *     applet receipts and the packet carries the current diff hash;
 *   - the reviewer judges the attached packet (diff + receipts + narrative) in
 *     one round and never dispatches another agent (no buck-passing);
 *   - a PASS closes the review; a FAIL bounces directly to the requesting
 *     executor with the findings;
 *   - the same diff hash is never re-reviewed after a fail: an unchanged diff
 *     escalates to the human instead of burning another review round;
 *   - at most 3 automatic review rounds; a missing verdict escalates to the
 *     human and a failed verdict never becomes passed.
 *
 * Run:
 *   tla web/spec/review_packet.ts
 */

const MAX_ROUNDS = 3;
const REVIEWER_MAY_DISPATCH = false;

let phase = "idle";      // "idle" | "queued" | "reviewing" | "passed" | "bounced" | "human"
let round = 0;           // automatic review rounds requested, 0..MAX_ROUNDS
let diffHash = "d0";     // "d0".."d4"; changes only through fixCode
let requestedHash = "";  // diff hash carried by the active review request
let lastReviewedHash = ""; // diff hash of the most recent review request
let sameHashReviews = 0; // reviews opened for the current diff, 0..1
let packetHash = "";     // diff hash embedded in the queued review packet
let packetReceipts = 0;  // deterministic applet receipts attached, 0..1
let packetComplete = false;
let receiptsReady = false;
let reviewerDispatches = 0;
let bounceTarget = "none"; // "none" | "executor"
let needsFix = false;
let escalated = false;

export function attachAppletReceipts() {
  if (phase !== "idle") return;
  packetReceipts = 1;
  receiptsReady = true;
}

export function fixCode() {
  if (phase !== "idle" && phase !== "bounced") return;
  if (!needsFix) return;
  if (diffHash === "d0") diffHash = "d1";
  else if (diffHash === "d1") diffHash = "d2";
  else if (diffHash === "d2") diffHash = "d3";
  else if (diffHash === "d3") diffHash = "d4";
  else return;
  needsFix = false;
  sameHashReviews = 0;
  phase = "idle";
}

export function reportFromExecutor() {
  if (phase !== "idle" && phase !== "bounced") return;
  if (!receiptsReady) return;
  // An unchanged diff after a failed review is never re-reviewed: escalate.
  if (needsFix && diffHash === lastReviewedHash) {
    phase = "human";
    escalated = true;
    return;
  }
  if (sameHashReviews >= 1) {
    phase = "human";
    escalated = true;
    return;
  }
  if (round >= MAX_ROUNDS) {
    phase = "human";
    escalated = true;
    return;
  }
  round = round + 1;
  sameHashReviews = sameHashReviews + 1;
  requestedHash = diffHash;
  lastReviewedHash = diffHash;
  packetHash = diffHash;
  packetComplete = true;
  phase = "queued";
}

export function claimReview() {
  if (phase !== "queued") return;
  if (!packetComplete) return;
  if (packetHash !== diffHash) return;
  if (packetReceipts < 1) return;
  phase = "reviewing";
}

export function verdictPass() {
  if (phase !== "reviewing") return;
  if (!packetComplete) return;
  phase = "passed";
  needsFix = false;
}

export function verdictFail() {
  if (phase !== "reviewing") return;
  needsFix = true;
  if (round >= MAX_ROUNDS) {
    phase = "human";
    escalated = true;
    return;
  }
  bounceTarget = "executor";
  phase = "bounced";
}

export function verdictUnknown() {
  if (phase !== "reviewing") return;
  phase = "human";
  escalated = true;
}

// The reviewer is read-only: a dispatch attempt is a no-op. Flipping the
// policy constant trips invNoReviewerDispatch.
export function reviewerDispatch() {
  if (phase !== "reviewing") return;
  if (!REVIEWER_MAY_DISPATCH) return;
  reviewerDispatches = reviewerDispatches + 1;
}

// --- Safety Invariants ---

export function invRoundBounded(): boolean {
  return round <= MAX_ROUNDS;
}

export function invNoReviewerDispatch(): boolean {
  return reviewerDispatches === 0;
}

export function invPacketCarriesDiffAndReceipts(): boolean {
  if (phase === "queued" || phase === "reviewing") {
    return packetComplete && packetHash === diffHash && packetReceipts >= 1;
  }
  return true;
}

export function invNoDuplicateDiffReview(): boolean {
  return sameHashReviews <= 1;
}

export function invReviewMatchesCurrentDiff(): boolean {
  if (phase === "queued" || phase === "reviewing") {
    return requestedHash === diffHash && packetHash === diffHash;
  }
  return true;
}

export function invBounceDirectToExecutor(): boolean {
  if (phase === "bounced") return bounceTarget === "executor";
  if (phase === "human" && needsFix && sameHashReviews >= 1) {
    return bounceTarget === "executor" || bounceTarget === "none";
  }
  return true;
}

export function invFailNeverBecomesPassed(): boolean {
  if (phase === "passed") return !needsFix && round >= 1 && round <= MAX_ROUNDS;
  return true;
}

export function invEscalationIsHuman(): boolean {
  return escalated === (phase === "human");
}
