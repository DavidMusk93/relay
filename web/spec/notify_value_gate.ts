/**
 * Formal TLA+ (tla-ts) model of the Relay desktop-notification VALUE gate
 * (`reportSignal` / `isRoutingLine` in web/src/lib/notify.ts and the planner
 * wiring in web/src/app.ts).
 *
 * Why the gate exists: the operator complained (2026-12-24, mailbox #39185)
 * that a wake-up carried "no value and no progress". A delegated subtask
 * callback (`@gw Delegated subtask #22361 finished (report #38288, status=ok)
 * by fd. Continue from report #38288.`) is machine routing, and a report that
 * only re-states the current state ("no new code change", "this round pushed
 * nothing", "0/2 subtasks settled") is a status line, not news. Both reached
 * the operator's attention surface.
 *
 * The policy this model checks: a background poll delivers a report only when
 * the report carries a *delta* (something shipped) or a *failure* (something
 * broke or stopped). A status report and a routing line are consumed silently.
 *
 * The three traps that make a naive filter worse than no filter, each an
 * invariant below:
 *
 *   1. a suppressed report must not become a tombstone for its thread
 *      (`invStatusDoesNotConsumeThreadWindow`), otherwise the next genuine
 *      delivery on that thread is swallowed by a cooldown it never used;
 *   2. a suppressed report must still advance the watermark
 *      (`invSuppressedNeverResurrects`), otherwise a later poll delivers it
 *      anyway and the gate is useless;
 *   3. the gate must never absorb a failure or a routing message that is
 *      mis-shaped like a report (`invFailureAlwaysDelivered`,
 *      `invRoutingNeverDelivered`).
 *
 * Model scope: four reports of two threads plus one routing message, one
 * clock tick (thread cooldown elapsed), and arriving-in-one-batch vs
 * arriving-in-separate-polls interleavings.
 *
 * Run:
 *   tla web/spec/notify_value_gate.ts
 */

// --- policy constants (must stay equal to web/src/lib/notify.ts) ---
const JOB_COOLDOWN_MS = 10 * 60 * 1000;

// --- clock: 0 = thread window still live, COOLDOWN+1 = window over ---
let now = 0;

// --- tab state ---
let visible = false;

// --- batch contents (which reports the current /api/state batch carries) ---
// id 21: thread 30, status  ("no new code change")
// id 22: thread 30, delivery ("pushed <sha>")
// id 23: thread 31, failure  (status=stopped)
// id 24: thread 30, status, later id than 22
// id 25: thread 32, a routing line that is shaped like a report
let has21 = true;
let has22 = false;
let has23 = false;
let has24 = false;
let has25 = true;

// --- watermark: an established browser already consumed up to id 20 ---
let highWater = 20;
let watermarkRegressed = false;

// --- claims (only a delivery may take a claim) ---
let pJob30 = -1;
let pJob31 = -1;
let pJob32 = -1;
let pId21 = false;
let pId22 = false;
let pId23 = false;
let pId24 = false;
let pId25 = false;

// --- deliveries ---
let d21 = false;
let d22 = false;
let d23 = false;
let d24 = false;
let d25 = false;
let lastDeliveredId = 0;
let orderViolated = false;

// --- violation witnesses (must stay false) ---
let statusClaimedJob = false;
let deliveredWhileVisible = false;
let deliveredBelowWatermark = false;
let polled22 = false;
let polled23 = false;
let polled = false;

/** Mirrors `now - lastJobTs < jobCooldownMs`. */
function jobLive(claim: number): boolean {
  return claim >= 0 && now - claim < JOB_COOLDOWN_MS;
}

function advanceHighWater(v: number) {
  if (v < highWater) watermarkRegressed = true;
  highWater = v;
}

function noteDelivery(id: number) {
  if (id <= lastDeliveredId) orderViolated = true;
  // Delivering at or below the watermark is exactly the resurrection bug: the
  // poll had already declared that report consumed.
  if (id <= highWater) deliveredBelowWatermark = true;
  if (visible) deliveredWhileVisible = true;
  lastDeliveredId = id;
}

// --- gates: mirrors the planner loop, ascending id ---

/** id 21, thread 30, signal = status: consumed, never delivered, never claims. */
function try21() {
  if (pId21) return;
  if (21 <= highWater) return;
  // Consumed silently: no delivery, and no claim on the thread's window.
  pId21 = true;
}

/** id 22, thread 30, signal = delivery: the only path that claims and delivers. */
function try22() {
  if (pId22) return;
  if (22 <= highWater) return;
  polled22 = true;
  if (jobLive(pJob30)) return;
  noteDelivery(22);
  d22 = true;
  pId22 = true;
  pJob30 = now;
}

/** id 23, thread 31, signal = failure: always delivered (never gated). */
function try23() {
  if (pId23) return;
  if (23 <= highWater) return;
  polled23 = true;
  if (jobLive(pJob31)) return;
  noteDelivery(23);
  d23 = true;
  pId23 = true;
  pJob31 = now;
}

/** id 24, thread 30, signal = status: consumed silently. */
function try24() {
  if (pId24) return;
  if (24 <= highWater) return;
  // Consumed silently, even when the thread window is live from a real report.
  pId24 = true;
}

/** id 25, thread 32, signal = routing: consumed silently even if report-shaped. */
function try25() {
  if (pId25) return;
  if (25 <= highWater) return;
  pId25 = true;
}

function maxSeen(): number {
  if (has25) return 25;
  if (has24) return 24;
  if (has23) return 23;
  if (has22) return 22;
  return 21;
}

// --- actions ---

/** A later report for thread 30 arrives (thread cooldown already spent by 22). */
export function deliveryReportArrives() {
  has22 = true;
}

/** A failure report on another thread arrives in the same batch. */
export function failureReportArrives() {
  has23 = true;
}

/** A status report with a higher id than the delivery report arrives. */
export function lateStatusReportArrives() {
  has24 = true;
}

/** A visible poll consumes the backlog without claiming or delivering. */
export function pollVisible() {
  if (!visible) return;
  advanceHighWater(maxSeen());
}

/** A background poll: the only path that may deliver. */
export function pollHidden() {
  if (visible) return;
  if (highWater < 0) return;
  polled = true;
  if (has21 && 21 > highWater) try21();
  if (has22 && 22 > highWater) try22();
  if (has23 && 23 > highWater) try23();
  if (has24 && 24 > highWater) try24();
  if (has25 && 25 > highWater) try25();
  advanceHighWater(maxSeen());
}

export function goBackground() {
  if (!visible) return;
  visible = false;
}

export function goForeground() {
  if (visible) return;
  visible = true;
}

export function advanceToCooldownElapsed() {
  if (now !== 0) return;
  now = JOB_COOLDOWN_MS + 1;
}

// --- invariants ---

/** A status report is never a wake-up, in either poll or clock state. */
export function invStatusNeverDelivered(): boolean {
  return !d21 && !d24;
}

/**
 * Only a delivery takes a thread's cooldown window. If a status report claimed
 * it, the next genuine delivery would be swallowed for ten minutes.
 */
export function invStatusDoesNotConsumeThreadWindow(): boolean {
  return !statusClaimedJob && (!(pJob30 >= 0) || d22);
}

/** A suppressed report is consumed, never replayed from below the watermark. */
export function invSuppressedNeverResurrects(): boolean {
  return !deliveredBelowWatermark;
}

/** The gate only filters status; a delivery on a free thread window goes out. */
export function invDeliveryReachesOperator(): boolean {
  return !polled22 || d22 || jobLive(pJob30);
}

/** A failure report is never filtered by the value gate. */
export function invFailureAlwaysDelivered(): boolean {
  return !polled23 || d23 || jobLive(pJob31);
}

/** Agent-to-agent routing never wakes the operator. */
export function invRoutingNeverDelivered(): boolean {
  return !d25;
}

export function invVisibleNeverDelivers(): boolean {
  return !deliveredWhileVisible;
}

export function invStrictlyAscendingDelivery(): boolean {
  return !orderViolated;
}

export function invWatermarkMonotonic(): boolean {
  return !watermarkRegressed;
}

/** The value gate runs before the claims, so a routing line takes no claim. */
export function invRoutingTakesNoClaim(): boolean {
  return !(pId25 && pJob32 >= 0);
}

/** A poll never delivers a status report and never loses a delta/failure. */
export function invPollResultIsDeltaOnly(): boolean {
  if (!polled) return true;
  return !(d21 || d24 || d25);
}
