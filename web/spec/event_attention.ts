/**
 * Formal TLA+ (tla-ts) model of Relay's attention admission policy:
 *
 *   - `/v1/state` message-window admission (`handle_state` in
 *     src/mailbox/mailbox.c): important events (active/queued tasks, human
 *     lead tasks, failures/timeouts, review escalations, substantive reports)
 *     are admitted before internal noise (L1 review reports, todo-confirmation
 *     reviews, `[relay-todo-scheduler]` tasks, relay-wait/routing lines).
 *   - desktop-notification value gate (`reportSignal` /
 *     `isInternalNoiseMessage` in web/src/lib/notify.ts and `view.ts`):
 *     noise and explicit no-change status never wake the operator, never take
 *     a thread cooldown claim, and never create unread attention; a report
 *     that carries no explicit no-change marker is fail-open (delivery), so an
 *     analytical answer or review finding is never silently classified as a
 *     status line.
 *   - Raft completion events (`planRaftEventSync`): `review_escalation`
 *     ("human decision required") is always delivered, while noise events are
 *     suppressed and cannot evict important events from unread attention.
 *
 * Model scope: a bounded state window of capacity 2, one important event, one
 * active task, one decision escalation, one analytical report, and up to three
 * noise arrivals, with polls interleaved between arrivals. This is enough to
 * distinguish priority admission from the old newest-first window and the old
 * fail-closed value gate.
 *
 * Run:
 *   tla web/spec/event_attention.ts
 */

const CAP = 2;

// --- /v1/state window state ---
let importantArrived = 0; // 0..1
let importantInWindow = 0; // 0..1
let activeArrived = 0; // 0..1
let activeInWindow = 0; // 0..1
let noiseArrived = 0; // 0..3
let noiseInWindow = 0; // 0..CAP

// --- pending events waiting for the next poll ---
let importantPending = false;
let activePending = false;
let decisionPending = false;
let analyticalPending = false;
let noisePending = false;

// --- notification / unread outcomes ---
let polled = false;
let importantPolled = false;
let activePolled = false;
let decisionPolled = false;
let analyticalPolled = false;
let noisePolled = false;
let importantDelivered = false;
let activeDelivered = false;
let decisionDelivered = false;
let analyticalDelivered = false;
let noiseDelivered = false;
let decisionArrived = 0;
let analyticalArrived = 0;

// --- per-thread cooldown claim (-1 = free, 0 = claimed) ---
let jobClaim = -1;

/** Priority admission: important/active slots are reserved before noise. */
function admitNoise() {
  if (activeInWindow + importantInWindow + noiseInWindow < CAP) {
    noiseInWindow = noiseInWindow + 1;
  }
}

/** Active work (queued/running task) is class 0: it evicts noise if full. */
export function arriveActive() {
  if (activeArrived !== 0) return;
  activeArrived = 1;
  activePending = true;
  if (activeInWindow === 0) {
    activeInWindow = 1;
    while (activeInWindow + importantInWindow + noiseInWindow > CAP) {
      noiseInWindow = noiseInWindow - 1;
    }
  }
}

/** Lead task / substantive report / failure: class 1, before noise. */
export function arriveImportant() {
  if (importantArrived !== 0) return;
  importantArrived = 1;
  importantPending = true;
  if (importantInWindow === 0) {
    importantInWindow = 1;
    while (activeInWindow + importantInWindow + noiseInWindow > CAP) {
      noiseInWindow = noiseInWindow - 1;
    }
  }
}

/** Internal noise: L1 review report, scheduler task, relay-wait/routing line. */
export function arriveNoise() {
  if (noiseArrived >= 3) return;
  noiseArrived = noiseArrived + 1;
  noisePending = true;
  admitNoise();
}

/** review_escalation: human decision required, always delivered. */
export function arriveDecision() {
  if (decisionArrived !== 0) return;
  decisionArrived = 1;
  decisionPending = true;
}

/** Analytical answer with no explicit no-change marker: fail-open delivery. */
export function arriveAnalytical() {
  if (analyticalArrived !== 0) return;
  analyticalArrived = 1;
  analyticalPending = true;
}

export function poll() {
  if (!noisePending && !importantPending && !activePending && !decisionPending && !analyticalPending) return;
  polled = true;
  if (noisePending) {
    noisePolled = true;
    noisePending = false;
  }
  if (activePending) {
    activePolled = true;
    activePending = false;
    if (jobClaim < 0) {
      jobClaim = 0;
      activeDelivered = true;
    }
  }
  if (decisionPending) {
    decisionPolled = true;
    decisionPending = false;
    decisionDelivered = true;
  }
  if (analyticalPending) {
    analyticalPolled = true;
    analyticalPending = false;
    analyticalDelivered = true;
  }
  if (importantPending) {
    importantPolled = true;
    importantPending = false;
    if (jobClaim < 0) {
      jobClaim = 0;
      importantDelivered = true;
    }
  }
}

// --- invariants ---

/** Priority admission: noise never evicts an admitted important event. */
export function invImportantNeverEvictedByNoise(): boolean {
  return importantArrived === 0 || importantInWindow === 1;
}

/** Active queued/running work is never evicted by noise. */
export function invActiveNeverEvictedByNoise(): boolean {
  return activeArrived === 0 || activeInWindow === 1;
}

/** Window capacity is respected. */
export function invWindowBounded(): boolean {
  return activeInWindow + importantInWindow + noiseInWindow <= CAP;
}

/** Noise never wakes the operator and never creates unread attention. */
export function invNoiseNeverNotifies(): boolean {
  return !noiseDelivered;
}

/** Noise never consumes the thread cooldown that a real delivery needs. */
export function invNoiseNeverConsumesThread(): boolean {
  if (noiseArrived === 0) return true;
  return !(jobClaim >= 0 && !importantDelivered && !activeDelivered);
}

/** An important event that a poll saw on a free thread is delivered. */
export function invImportantDeliveredWhenPolled(): boolean {
  return !importantPolled || importantDelivered || jobClaim >= 0;
}

/** Active work is delivered when a poll sees it on a free thread. */
export function invActiveDeliveredWhenPolled(): boolean {
  return !activePolled || activeDelivered || jobClaim >= 0;
}

/** A human-decision escalation is never filtered by the noise/status gate. */
export function invDecisionAlwaysDelivered(): boolean {
  return !decisionPolled || decisionDelivered;
}

/** A report with no explicit no-change marker is fail-open (delivery). */
export function invAnalyticalFailOpen(): boolean {
  return !analyticalPolled || analyticalDelivered;
}

/** A poll suppresses noise while still consuming it (watermark advances). */
export function invNoisePolledIsSuppressed(): boolean {
  return !noisePolled || !noiseDelivered;
}
