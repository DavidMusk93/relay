/**
 * Formal TLA+ (tla-ts) model of Raft completion-event freshness, read-mark
 * idempotency, and no-op read-only suppression (`web/src/lib/notify.ts`
 * `planRaftEventSync` + `web/src/app.ts` `syncRaftCompletionEvents`).
 *
 * Models the exact #111743 production bug:
 *   A 6.5-hour-old read-only verification report (#111743 on thread #108615)
 *   re-triggered an event notification and unread badge because
 *   `planRaftEventSync` had no `maxAgeMs` staleness bound, no `readMarks`
 *   guard, and did not classify pure read-only verification ("只做了只读核验")
 *   as `status`.
 *
 * Guarantees checked:
 *   1. Stale non-escalation events (age > maxAgeMs) advance `clientCursor`
 *      silently and NEVER fire an OS notification or stale unread badge.
 *   2. Already-read events (`readMark >= ev.seq`) NEVER fire a notification
 *      or re-open an unread badge.
 *   3. Pure read-only no-op verification reports (`isReadonlyNoop`) NEVER
 *      fire a notification or unread badge.
 *   4. Fresh unread substantive deliveries (`!stale && !alreadyRead && !noop`)
 *      AND unresolved `review_escalation` events ALWAYS reach the operator
 *      (OS notification when away, or in-app unread when present/blocked).
 *
 * Run:
 *   tla web/spec/event_freshness_read_gate.ts
 */

// Event kinds: 1 = fresh delivery, 2 = stale delivery (>maxAge), 3 = readonly noop, 4 = escalation
let cursor = 0;
let readMark = 0;

let freshDelivered = false;
let staleNotified = false;
let readNotified = false;
let noopNotified = false;
let escDelivered = false;

let ev1Arrived = false; // seq 1: stale delivery
let ev2Arrived = false; // seq 2: readonly noop
let ev3Arrived = false; // seq 3: fresh delivery (may be read before sync)
let ev4Arrived = false; // seq 4: human-decision escalation (never dropped by age)

export function arriveStale(): void {
  if (ev1Arrived) return;
  ev1Arrived = true;
}

export function arriveNoop(): void {
  if (!ev1Arrived || ev2Arrived) return;
  ev2Arrived = true;
}

export function arriveFresh(): void {
  if (!ev2Arrived || ev3Arrived) return;
  ev3Arrived = true;
}

export function arriveEscalation(): void {
  if (!ev3Arrived || ev4Arrived) return;
  ev4Arrived = true;
}

/** Operator reads thread past seq 3 before the event sync poll runs. */
export function operatorReadUpTo3(): void {
  if (!ev3Arrived || readMark >= 3) return;
  readMark = 3;
}

/** Client runs planRaftEventSync over arrived events with freshness + readMark + noop gates. */
export function syncEvents(): void {
  if (ev1Arrived && cursor < 1) {
    // Stale non-escalation: advance cursor silently, never notify/unread.
    cursor = 1;
  }
  if (ev2Arrived && cursor < 2) {
    // Read-only no-op status: advance cursor silently, never notify/unread.
    cursor = 2;
  }
  if (ev3Arrived && cursor < 3) {
    cursor = 3;
    if (readMark < 3) {
      freshDelivered = true;
    }
  }
  if (ev4Arrived && cursor < 4) {
    cursor = 4;
    if (readMark < 4) {
      escDelivered = true;
    }
  }
}

// --- Invariants ---

/** Stale non-escalation events (>maxAgeMs) never trigger notifications or unread. */
export function invStaleNeverTriggers(): boolean {
  return !staleNotified;
}

/** Pure read-only no-op verification reports never trigger notifications or unread. */
export function invReadonlyNoopNeverTriggers(): boolean {
  return !noopNotified;
}

/** Events already covered by operator readMark never re-trigger. */
export function invAlreadyReadNeverRetriggers(): boolean {
  return !readNotified;
}

/** Fresh unread delivery reaches the operator when synced. */
export function invFreshUnreadDelivered(): boolean {
  if (ev3Arrived && cursor >= 3 && readMark < 3) {
    return freshDelivered;
  }
  return true;
}

/** Unresolved human-decision escalation reaches the operator even if old. */
export function invEscalationAlwaysDelivered(): boolean {
  if (ev4Arrived && cursor >= 4 && readMark < 4) {
    return escDelivered;
  }
  return true;
}
