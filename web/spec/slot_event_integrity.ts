/**
 * Formal TLA+ (tla-ts) model of Relay's slot conservation and completion-event
 * delivery integrity (`src/mailbox/mailbox.c`, `rs/relay-loop/src/main.rs`,
 * `web/src/lib/view.ts`, `web/src/lib/notify.ts`, `web/src/app.ts`).
 *
 * Models two coupled liveness/safety invariants:
 *   A. Slot conservation:
 *      - `pending` counts only genuinely claimable tasks (`queued` or
 *        lease-expired), never actively running leased tasks, so the UI never
 *        shows "queued N" next to idle slots and `todo-scheduler` never
 *        double-subtracts running slots (`idle = slots - running - pending`).
 *      - Expired leases (`state == running && lease_until_ms < now`) release
 *        their FE working slot instead of holding a ghost busy slot.
 *      - A worker panic inside `process_task` unwinds through `SlotGuard` and
 *        `catch_unwind`, returning `workerActive` to match live running tasks.
 *   B. Zero silent event loss:
 *      - Advancing `clientCursor` past a committed completion event requires
 *        either OS notification delivery OR in-app unread surfacing
 *        (`plan.unreadRootIds`).
 *      - A transient `new Notification()` throw halts `clientCursor` before
 *        the failed event so it is retried instead of permanently skipped.
 *
 * Run:
 *   tla web/spec/slot_event_integrity.ts
 */

const SLOTS = 2;

// Task states: 0 = idle, 1 = queued, 2 = running, 3 = expired, 4 = done
let t1 = 0;
let t2 = 0;
let workerActive = 0;
let workerPanicked = false;

// Derived accounting (explicitly tracked so mutations can break it)
let pendingCount = 0;
let workingSlots = 0;
let schedulerIdle = SLOTS;

// Completion events (seq 1..2)
let latestSeq = 0;
let clientCursor = 0;
let osDel1 = false;
let osDel2 = false;
let inApp1 = false;
let inApp2 = false;
let failed1 = false;
let failed2 = false;
let read1 = false;
let read2 = false;

function recomputeSlotViews(): void {
  let pend = 0;
  let work = 0;
  if (t1 === 1 || t1 === 3) pend = pend + 1;
  if (t2 === 1 || t2 === 3) pend = pend + 1;
  if (t1 === 2) work = work + 1;
  if (t2 === 2) work = work + 1;
  pendingCount = pend;
  workingSlots = work;
  const rem = SLOTS - workingSlots - pendingCount;
  schedulerIdle = rem > 0 ? rem : 0;
}

/** Enqueue a new task into an agent's mailbox queue. */
export function enqueueT1(): void {
  if (t1 !== 0) return;
  t1 = 1;
  recomputeSlotViews();
}

export function enqueueT2(): void {
  if (t2 !== 0) return;
  t2 = 1;
  recomputeSlotViews();
}

/** Worker claims a queued or lease-expired task into a free slot. */
export function claimT1(): void {
  if (t1 !== 1 && t1 !== 3) return;
  if (workerActive >= SLOTS) return;
  t1 = 2;
  workerActive = workerActive + 1;
  recomputeSlotViews();
}

export function claimT2(): void {
  if (t2 !== 1 && t2 !== 3) return;
  if (workerActive >= SLOTS) return;
  t2 = 2;
  workerActive = workerActive + 1;
  recomputeSlotViews();
}

/** Worker releases a claimed task back to queued. */
export function releaseT1(): void {
  if (t1 !== 2) return;
  t1 = 1;
  if (workerActive > 0) workerActive = workerActive - 1;
  recomputeSlotViews();
}

/** Running task lease expires (worker crashed/partitioned). */
export function expireLeaseT1(): void {
  if (t1 !== 2) return;
  t1 = 3;
  if (workerActive > 0) workerActive = workerActive - 1;
  recomputeSlotViews();
}

/** Worker panics inside process_task; SlotGuard releases the slot on unwind. */
export function panicWorkerT1(): void {
  if (t1 !== 2 || workerPanicked) return;
  workerPanicked = true;
  t1 = 3;
  if (workerActive > 0) workerActive = workerActive - 1;
  recomputeSlotViews();
}

/** Running task completes normally and emits a Raft completion event. */
export function finishT1(): void {
  if (t1 !== 2) return;
  t1 = 4;
  if (workerActive > 0) workerActive = workerActive - 1;
  if (latestSeq < 2) latestSeq = latestSeq + 1;
  recomputeSlotViews();
}

export function finishT2(): void {
  if (t2 !== 2) return;
  t2 = 4;
  if (workerActive > 0) workerActive = workerActive - 1;
  if (latestSeq < 2) latestSeq = latestSeq + 1;
  recomputeSlotViews();
}

/** Sync next completion event via OS notification (succeeds). */
export function syncNotifyOk(): void {
  if (latestSeq <= clientCursor) return;
  const next = clientCursor + 1;
  if (next === 1) { osDel1 = true; failed1 = false; }
  else if (next === 2) { osDel2 = true; failed2 = false; }
  clientCursor = next;
}

/** Sync next completion event when OS notifications are blocked or tab is visible:
 *  surface in-app unread indicator (`unreadRootIds`) before advancing cursor. */
export function syncBlockedOrVisible(): void {
  if (latestSeq <= clientCursor) return;
  const next = clientCursor + 1;
  if (next === 1) { inApp1 = true; failed1 = false; }
  else if (next === 2) { inApp2 = true; failed2 = false; }
  clientCursor = next;
}

/** Transient `new Notification()` throw: record in-app fallback and do NOT
 *  advance `clientCursor` past the failed event. */
export function syncNotifyThrow(): void {
  if (latestSeq <= clientCursor) return;
  const next = clientCursor + 1;
  if (next === 1 && !failed1) {
    failed1 = true;
    inApp1 = true;
  } else if (next === 2 && !failed2) {
    failed2 = true;
    inApp2 = true;
  }
}

/** Operator explicitly marks an in-app unread event as read. */
export function operatorRead1(): void {
  if (!inApp1 || read1) return;
  read1 = true;
}

// --- Invariants ---

/** Actively running tasks are never double-counted as pending/queued. */
export function invNoGhostPendingWhileRunning(): boolean {
  const realQueued = (t1 === 1 || t1 === 3 ? 1 : 0) + (t2 === 1 || t2 === 3 ? 1 : 0);
  return pendingCount === realQueued;
}

/** Expired-lease tasks never occupy a working slot. */
export function invNoGhostSlotOnExpiredLease(): boolean {
  const realRunning = (t1 === 2 ? 1 : 0) + (t2 === 2 ? 1 : 0);
  return workingSlots === realRunning;
}

/** Worker panics or releases never leak a slot from `workerActive`. */
export function invNoSlotLeakOnPanic(): boolean {
  return workerActive === workingSlots && workerActive >= 0 && workerActive <= SLOTS;
}

/** When under capacity with no queued tasks, idle slots equal SLOTS - workingSlots. */
export function invIdleSlotsNotDoubleSubtracted(): boolean {
  if (pendingCount === 0 && workingSlots < SLOTS) {
    return schedulerIdle === SLOTS - workingSlots;
  }
  return schedulerIdle >= 0 && schedulerIdle <= SLOTS;
}

/** Cursor never exceeds committed completion events. */
export function invCursorWithinBounds(): boolean {
  return clientCursor >= 0 && clientCursor <= latestSeq;
}

/** No event past `clientCursor` is ever silently lost (must be OS-delivered or in-app surfaced). */
export function invNoSilentEventLoss(): boolean {
  if (clientCursor >= 1 && !osDel1 && !inApp1) return false;
  if (clientCursor >= 2 && !osDel2 && !inApp2) return false;
  return true;
}

/** A transient Notification throw never advances `clientCursor` past the failed event. */
export function invCursorNeverSkipsFailedDelivery(): boolean {
  if (failed1 && clientCursor >= 1) return false;
  if (failed2 && clientCursor >= 2) return false;
  return true;
}
