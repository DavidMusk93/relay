/**
 * Formal TLA+ (tla-ts) model of desktop-notification DELIVERY versus operator
 * presence and tab suspension (`operatorPresent` and the age gate in
 * `web/src/lib/notify.ts` + `runNotifyCriticalSection` in `web/src/app.ts`).
 *
 * The operator-visible defect (#85876) was a real delivery report
 * (sharded Kache index, 2.89x/3.37x durable put throughput) whose desktop
 * notification was lost. Two silent drops in the old policy explain a loss
 * without any trace in the UI:
 *
 *   1. presence was `!document.hidden`. A desktop browser window on a second
 *      monitor, or behind another application, still reports the tab as
 *      `visibilityState=visible`; the planner treated that as "operator is
 *      watching" and consumed the report silently. Only a visible AND focused
 *      tab is actual presence.
 *   2. `NOTIFY_MAX_AGE_MS` was 5 minutes. If the machine slept or the tab was
 *      suspended, the report was already older than 5 minutes at the first
 *      poll after wake, and the planner advanced the watermark past it
 *      without delivering.
 *
 * The policy this model checks: an established browser (watermark >= 0) must
 * either deliver every report above its watermark when the operator is not
 * present (hidden OR unfocused), regardless of how old the report is, or
 * consume it silently only when the operator is present (visible AND focused).
 * Cold start still consumes history without a burst.
 *
 * Model scope: one arriving report, one poll, presence states and a multi-hour
 * suspension while the tab was hidden/unfocused.
 *
 * Run:
 *   tla web/spec/notify_delivery_gate.ts
 */

const SUSPEND_MS = 3 * 60 * 60 * 1000;
const OLD_MAX_AGE_MS = 5 * 60 * 1000;

// --- tab and report state ---
let hidden = true;
let focused = false;
let highWater = 9; // established browser: reports <= 9 are already consumed
let hasReport = false;
let reportId = 10;
let reportAgeMs = 0;
let coldStart = false;

// --- outcomes ---
let delivered = false;
let silentConsumed = false;
let evidence = false;

// --- poll snapshot (for post-poll invariants) ---
let polled = false;
let presentAtPoll = true;
let reportAtPoll = false;
let ageAtPoll = 0;
let coldAtPoll = false;

// --- outcomes are checked directly by the invariants below ---

/** Mirrors `operatorPresent(hidden, hasFocus)` in `web/src/lib/notify.ts`. */
function operatorPresent(): boolean {
  return !hidden && focused;
}

/** A report arrives while the tab is hidden or behind another window. */
export function reportArrives() {
  if (hasReport) return;
  hasReport = true;
  reportAgeMs = 0;
  delivered = false;
  silentConsumed = false;
}

/** The machine sleeps / the background tab is suspended for three hours. */
export function suspendForHours() {
  if (!hasReport) return;
  if (delivered || silentConsumed) return;
  reportAgeMs = SUSPEND_MS;
}

/** The Relay tab is one of several visible windows but has no keyboard focus. */
export function visibleUnfocused() {
  hidden = false;
  focused = false;
}

/** The operator is actually looking at the Relay tab right now. */
export function visibleFocused() {
  hidden = false;
  focused = true;
}

/** The operator switched to another tab or another app. */
export function background() {
  hidden = true;
  focused = false;
}

export function freshBrowser() {
  if (hasReport || delivered) return;
  if (highWater !== 9) return;
  highWater = -1;
  coldStart = true;
}

/**
 * One `/api/state` poll. Mirrors the fixed planner: presence is the actual
 * `operatorPresent` predicate, an established watermark delivers, and there is
 * no age expiry between the watermark and the report.
 */
export function poll() {
  if (!hasReport) return;
  if (delivered || silentConsumed) return;
  polled = true;
  presentAtPoll = operatorPresent();
  reportAtPoll = true;
  ageAtPoll = reportAgeMs;
  coldAtPoll = coldStart;
  if (highWater < 0) {
    // Cold start: initialise the watermark, deliver nothing.
    highWater = reportId;
    silentConsumed = true;
    coldStart = false;
    return;
  }
  if (presentAtPoll) {
    // Operator is literally looking at the Relay tab: the feed is the signal.
    silentConsumed = true;
    highWater = reportId;
    return;
  }
  // Absent (hidden or visible-but-unfocused): deliver regardless of age.
  delivered = true;
  evidence = true;
  highWater = reportId;
}

// --- safety invariants ---

/** Absent operator + report at poll time must never end in a silent consume. */
export function invAbsentOperatorNeverSilentlyDropped(): boolean {
  const witness = polled && reportAtPoll && !presentAtPoll && !coldAtPoll && !delivered;
  return !witness;
}

/** A suspended tab's report is still delivered when the operator is away. */
export function invSuspendedReportDelivered(): boolean {
  const witness = polled && reportAtPoll && !presentAtPoll && !coldAtPoll && ageAtPoll > OLD_MAX_AGE_MS && !delivered;
  return !witness;
}

/** A visible-but-unfocused window is absence, not presence. */
export function invVisibleUnfocusedIsAbsent(): boolean {
  // operatorPresent() must be false unless the tab is visible AND focused.
  return !(operatorPresent() && (hidden || !focused));
}

/** The operator watching the Relay tab never gets a redundant desktop popup. */
export function invPresentOperatorNotInterrupted(): boolean {
  const witness = polled && presentAtPoll && delivered;
  return !witness;
}

/** First poll of a fresh browser never bursts historical reports. */
export function invColdStartSilent(): boolean {
  const witness = coldAtPoll && delivered;
  return !witness;
}

/** Watermark advances monotonically past the delivered/consumed report. */
export function invWatermarkMonotonic(): boolean {
  const witness = polled && highWater < reportId;
  return !witness;
}

/** No delivery without an arrived report, and every delivery left evidence. */
export function invDeliveryWitnessed(): boolean {
  return !(delivered && (!hasReport || !evidence));
}
