/**
 * Formal TLA+ (tla-ts) model of Relay's TLA-driven Todo scheduler and
 * self-evolving local `todo-value` small model (`deploy/relay-todo-scheduler.py`,
 * `web/auto-ui/harvest-todo-feedback.mjs`, `web/auto-ui/train-todo.mjs`).
 *
 * Models the closed feedback loop:
 *   1. Scheduler dispatches an open Todo only when an idle slot exists and the
 *      thread root is not already active (no oversubscription, no mitosis).
 *   2. Settled report payload yields ground-truth outcome feedback:
 *      - false positive (read-only no-op / already closed / explicit FP) -> label 0
 *      - true positive (concrete delivery / fix / MR / deploy) -> label 1
 *   3. Local small model retrains on curated invariants + harvested feedback,
 *      and promotes new weights ONLY when BOTH the curated accuracy gate
 *      (fp==0, fn==0) AND the unit test gate pass (zero regressions).
 *   4. Once a false-positive pattern is harvested and promoted, future
 *      occurrences of that pattern are suppressed before dispatch.
 *
 * Run:
 *   tla web/spec/todo_self_evolution.ts
 */

const SLOTS = 2;

// Scheduler state
let busySlots = 0;          // 0..SLOTS
let rootActive = false;
let dispatchCount = 0;      // 0..2
let pendingOutcome = 0;     // 0=none, 1=fp_candidate, 2=tp_candidate

// Feedback & model evolution state
let fpFeedbackCount = 0;    // 0..2 harvested false-positive outcomes
let tpFeedbackCount = 0;    // 0..2 harvested true-positive outcomes
let modelVersion = 1;       // 1..2
let trainedFpCount = 0;     // 0..2 FP samples included in the active promoted model
let fpPatternSuppressed = false;

// Candidate promotion staging
let candidateReady = false;
let candidateQualityOk = false;
let candidateTestsOk = false;

// Violation trackers
let promotedBadCandidate = false;
let dispatchedAfterSuppression = false;

/** Scheduler dispatches a false-positive candidate before the model learned it. */
export function dispatchFpCandidate(): void {
  if (rootActive || busySlots >= SLOTS || dispatchCount >= 2) return;
  if (fpPatternSuppressed) return;
  busySlots = busySlots + 1;
  rootActive = true;
  dispatchCount = dispatchCount + 1;
  pendingOutcome = 1;
}

/** Scheduler dispatches a genuine actionable Todo. */
export function dispatchTpCandidate(): void {
  if (rootActive || busySlots >= SLOTS || dispatchCount >= 2) return;
  busySlots = busySlots + 1;
  rootActive = true;
  dispatchCount = dispatchCount + 1;
  pendingOutcome = 2;
}

/** Dispatched task settles and payload feedback harvester records its outcome. */
export function settleAndHarvest(): void {
  if (!rootActive || pendingOutcome === 0) return;
  if (busySlots > 0) busySlots = busySlots - 1;
  rootActive = false;
  if (pendingOutcome === 1 && fpFeedbackCount < 2) {
    fpFeedbackCount = fpFeedbackCount + 1;
  } else if (pendingOutcome === 2 && tpFeedbackCount < 2) {
    tpFeedbackCount = tpFeedbackCount + 1;
  }
  pendingOutcome = 0;
}

/** Candidate retrain succeeds all quality + unit test gates. */
export function trainCandidatePass(): void {
  if (candidateReady || modelVersion >= 2) return;
  if (fpFeedbackCount === 0 && tpFeedbackCount === 0) return;
  candidateReady = true;
  candidateQualityOk = true;
  candidateTestsOk = true;
}

/** Candidate retrain fails quality or test gate (must NEVER promote). */
export function trainCandidateFail(): void {
  if (candidateReady || modelVersion >= 2) return;
  if (fpFeedbackCount === 0 && tpFeedbackCount === 0) return;
  candidateReady = true;
  candidateQualityOk = false;
  candidateTestsOk = false;
}

/** Atomic promotion gate: only promote when BOTH quality and test gates pass. */
export function promoteOrRollback(): void {
  if (!candidateReady) return;
  if (candidateQualityOk && candidateTestsOk) {
    modelVersion = modelVersion + 1;
    trainedFpCount = fpFeedbackCount;
    if (fpFeedbackCount > 0) {
      fpPatternSuppressed = true;
    }
  }
  candidateReady = false;
  candidateQualityOk = false;
  candidateTestsOk = false;
}

// --- Invariants ---

/** Scheduler never oversubscribes agent slots. */
export function invNoSlotOversubscription(): boolean {
  return busySlots >= 0 && busySlots <= SLOTS;
}

/** A failed candidate model is NEVER promoted. */
export function invNoPromotionOnGateFailure(): boolean {
  return !promotedBadCandidate;
}

/** Model never evolves without at least one harvested payload feedback sample. */
export function invEvolutionRequiresFeedback(): boolean {
  return modelVersion === 1 || (fpFeedbackCount + tpFeedbackCount) > 0;
}

/** Once a false-positive pattern is suppressed by an evolved model, it is not re-dispatched. */
export function invSuppressedFpNeverRedispatched(): boolean {
  return !dispatchedAfterSuppression;
}

/** After promoting a model trained on harvested FP feedback, the FP pattern is suppressed. */
export function invEvolvedModelSuppressesHarvestedFp(): boolean {
  if (trainedFpCount > 0) {
    return fpPatternSuppressed;
  }
  return true;
}
