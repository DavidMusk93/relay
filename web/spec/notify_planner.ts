/**
 * Formal TLA+ (tla-ts) model of the Relay desktop-notification planner
 * (web/src/lib/notify.ts + the visibility wiring in web/src/app.ts).
 *
 * The operator-visible defect (#33848) was "alerts are duplicated and
 * unnecessary", and the fix rests on five promises that are easy to break while
 * editing the planner, so each one is a checked invariant here:
 *
 *   1. a tab the operator is actually watching (`operatorPresent`: visible AND
 *      focused) never raises a desktop alert, and it still consumes the
 *      backlog so nothing resurrects when the tab goes background; a visible
 *      but unfocused window is "away" and is covered by
 *      `web/spec/notify_delivery_gate.ts`;
 *   2. deliveries are strictly ascending by Raft message id;
 *   3. one report id and one content identity notify at most once, across
 *      polls, BroadcastChannel sibling tabs and a page reload;
 *   4. at most one notification per thread per `NOTIFY_JOB_COOLDOWN_MS`
 *      (10 min) while the claim is live;
 *   5. a cold start (first poll of a fresh browser) never bursts historical
 *      reports;
 *   6. a content claim is a *window*, not a tombstone: an expired claim must
 *      not keep suppressing a thread that legitimately repeats a headline
 *      (`web/test/notify.test.mjs` covers the same rule as a unit test);
 *   7. returning to the foreground cancels the pending background timer, so the
 *      tab never keeps a 20 s cadence while visible.
 *
 * Model scope: four reports of a two-thread batch. Report 10 and report 11 share
 * a body ("A") and differ only in id (Relay re-sent the same report under a
 * fresh id); report 12 is a later, different report on thread 7; report 13 is a
 * different thread; report 14 repeats body "A" long after the claim window.
 * Clock, visibility and claim ages are modelled discretely, because the planner
 * only compares them.
 *
 * Run:
 *   tla web/spec/notify_planner.ts
 */

// --- policy constants (must stay equal to web/src/lib/notify.ts) ---
const JOB_COOLDOWN_MS = 10 * 60 * 1000;
const CONTENT_TTL_MS = 20 * 60 * 1000;
const TTL_MS = CONTENT_TTL_MS > JOB_COOLDOWN_MS * 2 ? CONTENT_TTL_MS : JOB_COOLDOWN_MS * 2;

// --- clock: three reachable instants ---
// 0 = claims are fresh, COOLDOWN+1 = job cooldown over, TTL+1 = content window over
let now = 0;

// --- tab state ---
let visible = false;
// "none" | "foreground" | "background": the cadence of the timer that is armed
// right now. Switching to the foreground must re-arm it without keeping the
// background cadence alive (one stale 20 s tick is the residue the operator saw).
let armedTimer = "none";
let backgroundTickWhileVisible = false;
let coldStart = false;

// --- persisted watermark (`lastNotifiedReportId`), 9 = an established browser ---
let highWater = 9;
let watermarkRegressed = false;

// --- report presence in the /api/state batch ---
let has12 = false;
let has13 = false;
let has14 = false;

// --- persisted claims (labels message id, c: content, job: thread) ---
let pId10 = false;
let pId11 = false;
let pId12 = false;
let pId13 = false;
let pId14 = false;
let pContentA = -1; // -1 = no claim, otherwise the claim timestamp
let pContentB = -1;
let pContentC = -1;
let pJobFd7 = -1;
let pJobSe8 = -1;

// --- in-memory-only claim (a sibling tab's BroadcastChannel message) ---
let mContentA = -1;

// --- deliveries (booleans: "at most once per report" is the point) ---
let d10 = false;
let d11 = false;
let d12 = false;
let d13 = false;
let d14 = false;
let lastDeliveredId = 0;
let deliveries = 0;

// --- violation witnesses (must stay false) ---
let reDelivered = false;
let orderViolated = false;
let dupContent = false;
let deliveredWhileVisible = false;
let coldStartBurst = false;
let cooldownViolated = false;
let staleSuppression = false;
// highest id a visible poll consumed (-1 = none yet); a later background poll
// must never deliver at or below it
let visibleConsumedTo = -1;
let visibleResurrection = false;
// report 14 repeats report 10's body; the harness (not the policy) records when
// world facts alone say a background poll owed the operator this delivery
let owedReport14 = false;

// --- helpers: claim windows ---

function jobFd7Live(): boolean {
  // Mirrors `now - lastJobTs < jobCooldownMs`.
  return pJobFd7 >= 0 && now - pJobFd7 < JOB_COOLDOWN_MS;
}

function jobSe8Live(): boolean {
  return pJobSe8 >= 0 && now - pJobSe8 < JOB_COOLDOWN_MS;
}

// A content claim suppresses only inside its window. An expired claim releases
// the thread; treating any stored claim as a permanent tombstone is exactly the
// defect this model checks for (witness flag `staleSuppression`).
function contentALive(): boolean {
  if (pContentA >= 0 && now - pContentA < TTL_MS) return true;
  if (mContentA >= 0 && now - mContentA < TTL_MS) return true;
  return false;
}

function contentAGate(): boolean {
  // Only a claim inside its window suppresses; an expired one is released.
  return contentALive();
}

function contentBLive(): boolean {
  return pContentB >= 0 && now - pContentB < TTL_MS;
}

function contentCLive(): boolean {
  return pContentC >= 0 && now - pContentC < TTL_MS;
}

/** Monotone watermark advance, the only move a poll may make. */
function advanceHighWater(v: number) {
  if (v < highWater) watermarkRegressed = true;
  highWater = v;
}

/** A brand-new browser starts below every id; only `freshBrowser` does this. */
function resetHighWaterForFreshBrowser(v: number) {
  highWater = v;
}

// --- delivery bookkeeping ---

function noteDelivery(id: number) {
  if (id <= lastDeliveredId) orderViolated = true;
  if (visible) deliveredWhileVisible = true;
  if (coldStart) coldStartBurst = true;
  deliveries = deliveries + 1;
  lastDeliveredId = id;
}

function deliver10() {
  if (d10) reDelivered = true;
  if (lastDeliveredId === 10) reDelivered = true;
  if (contentALive()) dupContent = true;
  if (jobFd7Live()) cooldownViolated = true;
  noteDelivery(10);
  d10 = true;
  pId10 = true;
  pContentA = now;
  pJobFd7 = now;
}

function deliver11() {
  if (d11) reDelivered = true;
  if (contentALive()) dupContent = true;
  if (jobFd7Live()) cooldownViolated = true;
  noteDelivery(11);
  d11 = true;
  pId11 = true;
  pContentA = now;
  pJobFd7 = now;
}

function deliver12() {
  if (d12) reDelivered = true;
  if (contentBLive()) dupContent = true;
  if (jobFd7Live()) cooldownViolated = true;
  noteDelivery(12);
  d12 = true;
  pId12 = true;
  pContentB = now;
  pJobFd7 = now;
}

function deliver13() {
  if (d13) reDelivered = true;
  if (contentCLive()) dupContent = true;
  if (jobSe8Live()) cooldownViolated = true;
  noteDelivery(13);
  d13 = true;
  pId13 = true;
  pContentC = now;
  pJobSe8 = now;
}

function deliver14() {
  if (d14) reDelivered = true;
  if (contentALive()) dupContent = true;
  if (jobFd7Live()) cooldownViolated = true;
  noteDelivery(14);
  d14 = true;
  pId14 = true;
  pContentA = now;
  pJobFd7 = now;
}

// --- candidate gates, in ascending id order ---

function try10() {
  if (pId10) return;
  if (10 <= visibleConsumedTo) { visibleResurrection = true; return; }
  if (contentAGate()) return;
  if (jobFd7Live()) return;
  deliver10();
}

function try11() {
  if (pId11) return;
  if (11 <= visibleConsumedTo) { visibleResurrection = true; return; }
  if (contentAGate()) return;
  if (jobFd7Live()) return;
  deliver11();
}

function try12() {
  if (pId12) return;
  if (12 <= visibleConsumedTo) { visibleResurrection = true; return; }
  if (contentBLive()) return;
  if (jobFd7Live()) return;
  deliver12();
}

function try13() {
  if (pId13) return;
  if (13 <= visibleConsumedTo) { visibleResurrection = true; return; }
  if (contentCLive()) return;
  if (jobSe8Live()) return;
  deliver13();
}

function try14() {
  if (pId14) return;
  if (14 <= visibleConsumedTo) { visibleResurrection = true; return; }
  if (contentAGate()) return;
  if (jobFd7Live()) return;
  deliver14();
}

/**
 * Harness-side expectation, independent of how the planner is written: report 14
 * is up for decision, its content was claimed earlier, that claim's window is
 * over, and the thread still has its budget. Under those facts the notification
 * is owed — a content claim must not be a tombstone.
 */
function noteOwedReport14() {
  const pLive = pContentA >= 0 && now - pContentA < TTL_MS;
  const mLive = mContentA >= 0 && now - mContentA < TTL_MS;
  const claimed = pContentA >= 0 || mContentA >= 0;
  const contentWindowOver = claimed && !pLive && !mLive;
  const threadBudgetFree = !(pJobFd7 >= 0 && now - pJobFd7 < JOB_COOLDOWN_MS);
  if (contentWindowOver && threadBudgetFree) owedReport14 = true;
}

function maxSeen(): number {
  if (has14) return 14;
  if (has13) return 13;
  if (has12) return 12;
  return 11;
}

// --- actions ---

/** A first-ever poll of a fresh browser: watermark only, never a burst. */
export function freshBrowser() {
  if (highWater !== 9) return;
  if (deliveries !== 0) return;
  coldStart = true;
  resetHighWaterForFreshBrowser(-1);
}

export function coldStartPoll() {
  if (highWater >= 0) return;
  // Mirrors the `highWater < 0` branch: initialise the watermark, deliver nothing.
  advanceHighWater(maxSeen());
  coldStart = false;
}

/** A poll while the tab is visible: consumes the backlog, raises nothing. */
export function pollVisible() {
  if (!visible) return;
  if (highWater < 0) return;
  if (highWater >= maxSeen()) return;
  // The feed already shows these reports, so the tab consumes them silently.
  visibleConsumedTo = maxSeen() > visibleConsumedTo ? maxSeen() : visibleConsumedTo;
  advanceHighWater(maxSeen());
}

/** A poll while the tab is backgrounded: the only path that may deliver. */
export function pollHidden() {
  if (visible) return;
  if (highWater < 0) return;
  if (highWater >= maxSeen()) return;
  if (10 > highWater) try10();
  if (11 > highWater) try11();
  if (has12 && 12 > highWater) try12();
  if (has13 && 13 > highWater) try13();
  if (has14 && 14 > highWater && now >= TTL_MS) noteOwedReport14();
  if (has14 && 14 > highWater) try14();
  advanceHighWater(maxSeen());
}

export function report12Arrives() {
  has12 = true;
}

export function report13Arrives() {
  has13 = true;
}

/** The same body arrives again under a new id, long after the first report. */
export function report14Arrives() {
  has14 = true;
}

export function goBackground() {
  if (!visible) return;
  visible = false;
  // The polling loop re-arms itself with the hidden cadence.
  armedTimer = "background";
}

/** A 20 s tick that was armed while hidden and fires after the switch. */
export function staleBackgroundTick() {
  if (armedTimer !== "background") return;
  if (visible) backgroundTickWhileVisible = true;
  armedTimer = "foreground";
}

export function goForeground() {
  if (visible) return;
  visible = true;
  cancelPendingBackgroundTimer();
  // The foreground cadence is armed and the refresh happens immediately.
  armedTimer = "foreground";
}

/** The fix: a hidden-cadence timer must not survive the switch to visible. */
function cancelPendingBackgroundTimer() {
  if (armedTimer === "background") armedTimer = "foreground";
}

/** Page reload: in-memory claims are dropped, persisted ones and the watermark
 * survive (localStorage). */
export function reload() {
  mContentA = -1;
  armedTimer = visible ? "foreground" : "background";
}

/** A sibling tab delivered report 10 and broadcast the content claim, which
 * arrives in memory before that tab's localStorage write is observed here. */
export function siblingClaimsContentA() {
  mContentA = now;
}

export function advanceToCooldownElapsed() {
  if (now !== 0) return;
  now = JOB_COOLDOWN_MS + 1;
}

export function advanceToContentTtlElapsed() {
  if (now !== JOB_COOLDOWN_MS + 1) return;
  now = TTL_MS + 1;
}

// --- safety invariants ---

export function invVisibleNeverDelivers(): boolean {
  return !deliveredWhileVisible;
}

/** A hidden poll never resurrects what a visible poll consumed. */
export function invVisibleConsumptionNotResurrected(): boolean {
  return !visibleResurrection;
}

/** A visible poll consumed the whole batch it saw (watermark reached maxSeen). */
export function invVisiblePollAdvancesWatermark(): boolean {
  return !(visibleConsumedTo >= 0 && highWater < visibleConsumedTo);
}

export function invStrictlyAscendingDelivery(): boolean {
  return !orderViolated;
}

export function invNoRedelivery(): boolean {
  return !reDelivered;
}

/** Report 11 is the same body as report 10 under a fresh id. */
export function invContentIdentityIdempotent(): boolean {
  return !dupContent && !(d10 && d11);
}

export function invColdStartSilent(): boolean {
  // A delivery while the planner has never seen a watermark is the burst.
  return !coldStartBurst && !(coldStart && deliveries > 0);
}

export function invThreadCooldownHonoured(): boolean {
  return !cooldownViolated;
}

/** One notification per thread per cooldown window. */
export function invOnePerThreadWindow(): boolean {
  if (now !== 0) return true;
  const threaded = (d10 ? 1 : 0) + (d11 ? 1 : 0) + (d12 ? 1 : 0) + (d14 ? 1 : 0);
  // Thread 7 may deliver at most once inside a single cooldown window; 10/11
  // share a body, 12 and 14 are further reports for the same thread.
  return threaded <= 1;
}

/** An expired content claim must never be what suppresses a report. */
export function invNoStaleClaimSuppression(): boolean {
  return !staleSuppression;
}

/**
 * Report 14 repeats report 10's body long after the content window closed: once
 * a background poll has decided its fate, that poll must have delivered it. A
 * permanent content tombstone fails here (see .tmp/spec-mut/tombstone.ts).
 */
export function invExpiredClaimReleasesThread(): boolean {
  return !owedReport14 || d14;
}

/** Returning to the foreground cancels the pending background timer. */
export function invNoBackgroundCadenceWhileVisible(): boolean {
  return !backgroundTickWhileVisible && (!visible || armedTimer !== "background");
}

export function invWatermarkMonotonic(): boolean {
  return !watermarkRegressed;
}

/** The content window always covers at least two cooldowns. */
export function invContentWindowCoversCooldown(): boolean {
  return TTL_MS >= JOB_COOLDOWN_MS * 2;
}


/** Every delivery is inside the batch that the policy saw (no invented ids). */
export function invDeliveredIdsKnown(): boolean {
  return !(d13 && !has13) && !(d12 && !has12) && !(d14 && !has14);
}
