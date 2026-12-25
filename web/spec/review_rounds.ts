/**
 * Formal TLA+ (tla-ts) model of the Relay review protocol.
 *
 * Contract under test:
 *   - a review_request is created only from a report that carries a usable
 *     deterministic gate receipt (`gateOk`);
 *   - the same diff_hash is never re-reviewed while in flight or after a fail
 *     until the executor produces a new diff (`fixCode`);
 *   - each task gets at most 3 automatic review rounds; a fail on round 3
 *     escalates to a human and no fourth review is queued;
 *   - a request that is queued or in review for more than 10 minutes
 *     escalates to a human;
 *   - a failed verdict never becomes a delivered (passed) result.
 *
 * Run:
 *   tla spec/review_rounds.ts
 */

const SLA_MINUTES = 10;
const MAX_ROUNDS = 3;

let phase = "idle";       // "idle" | "queued" | "reviewing" | "passed" | "human"
let round = 0;            // review rounds requested so far, 0..3
let diffHash = "d0";      // "d0".."d4" (changes only via fixCode)
let gateOk = false;       // deterministic pre-report gate receipt present
let clock = 0;            // minutes since the active request was created
let deadline = SLA_MINUTES;
let requestedHash = "";   // diff_hash carried by the latest review_request
let needsFix = false;     // a failed verdict is waiting for a new diff
let escalated = false;    // human escalation recorded

export function attachGateReceipt() {
  if (phase !== "idle") return;
  if (needsFix) return;
  gateOk = true;
}

export function submitReport() {
  if (phase !== "idle") return;
  if (!gateOk) return;
  if (needsFix && diffHash === requestedHash) return;
  if (round >= MAX_ROUNDS) {
    phase = "human";
    escalated = true;
    return;
  }
  round = round + 1;
  requestedHash = diffHash;
  clock = 0;
  deadline = SLA_MINUTES;
  phase = "queued";
}

export function claimReview() {
  if (phase !== "queued") return;
  if (clock > deadline) return;
  phase = "reviewing";
}

export function verdictPass() {
  if (phase !== "reviewing") return;
  phase = "passed";
  gateOk = false;
  needsFix = false;
}

export function verdictFail() {
  if (phase !== "reviewing") return;
  gateOk = false;
  needsFix = true;
  if (round >= MAX_ROUNDS) {
    phase = "human";
    escalated = true;
  } else {
    phase = "idle";
  }
}

export function fixCode() {
  if (!needsFix) return;
  if (diffHash === "d0") diffHash = "d1";
  else if (diffHash === "d1") diffHash = "d2";
  else if (diffHash === "d2") diffHash = "d3";
  else if (diffHash === "d3") diffHash = "d4";
  else return;
  needsFix = false;
}

export function tick() {
  if (phase !== "queued" && phase !== "reviewing") return;
  if (clock > deadline) return;
  clock = clock + 1;
  if (clock > deadline) {
    phase = "human";
    escalated = true;
  }
}

// A duplicate report while a review is in flight is a no-op: it must not
// create a second review_request for the same diff_hash.
export function duplicateSubmit() {
  if (phase !== "queued" && phase !== "reviewing") return;
  if (!gateOk) return;
  if (diffHash !== requestedHash) return;
  // intentionally no state change
}

// --- Safety Invariants ---

export function invRoundBounded(): boolean {
  return round <= 3;
}

export function invNoReviewWithoutGate(): boolean {
  if (phase === "queued" || phase === "reviewing") return gateOk;
  return true;
}

export function invActiveWithinDeadline(): boolean {
  if (phase === "queued" || phase === "reviewing") {
    return clock <= deadline && deadline === 10;
  }
  return true;
}

export function invNoFourthReview(): boolean {
  if (phase === "queued" || phase === "reviewing") return round <= 3;
  return true;
}

export function invReviewMatchesCurrentDiff(): boolean {
  if (phase === "queued" || phase === "reviewing") {
    return requestedHash === diffHash;
  }
  return true;
}

export function invEscalationIsHuman(): boolean {
  return escalated === (phase === "human");
}

export function invFailNeverBecomesPassed(): boolean {
  if (phase === "passed") return !needsFix && round >= 1 && round <= 3;
  return true;
}

export function invEscalationOnlyAfterThreeRoundsOrTimeout(): boolean {
  if (phase === "human" && needsFix) return round === MAX_ROUNDS;
  return true;
}
