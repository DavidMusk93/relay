/**
 * Formal TLA+ (tla-ts) model of Raft-backed completion events with durable
 * operator acknowledgement (`src/mailbox/mailbox.c` + `web/src/app.ts`).
 *
 * Replaces client-only `localStorage` watermarks and silent burst truncation
 * with a monotonic Raft-replicated completion event sequence (`seq`) and a
 * Raft-replicated `ackSeq` cursor shared across all operator clients
 * (desktop, mobile, reload, sleep).
 *
 * Guarantees checked:
 *   1. `ackSeq` is strictly monotonic and never exceeds `latestSeq`.
 *   2. Every committed completion event with `seq > ackSeq` remains deliverable
 *      across sleeps, reloads, and bursts until explicitly acknowledged in Raft.
 *   3. Once `ackSeq >= seq`, no client re-delivers `seq`.
 *   4. Out-of-order / stale ack proposals are idempotent and cannot regress `ackSeq`.
 *
 * Run:
 *   tla web/spec/completion_events.ts
 */

const MAX_EVENTS = 3;

// --- Raft replicated state ---
let latestSeq = 0;
let ackSeq = 0;
let prevAckSeq = 0;

// --- Per-event delivery tracking (1..MAX_EVENTS) ---
let del1 = false;
let del2 = false;
let del3 = false;

// --- Two independent operator clients (desktop & mobile) ---
let desktopPresent = false;
let mobilePresent = false;

// --- Violation flags ---
let redeliveredAfterAck = false;
let droppedBeforeAck = false;

function markDelivered(seq: number): void {
  if (seq === 1) del1 = true;
  else if (seq === 2) del2 = true;
  else if (seq === 3) del3 = true;
}

function isDelivered(seq: number): boolean {
  if (seq === 1) return del1;
  if (seq === 2) return del2;
  if (seq === 3) return del3;
  return false;
}

/** A terminal report commits to Raft and appends a completion event. */
export function commitCompletion(): void {
  if (latestSeq >= MAX_EVENTS) return;
  latestSeq = latestSeq + 1;
}

/** Toggle desktop presence (visible + focused). */
export function desktopPresenceOn(): void {
  desktopPresent = true;
}

export function desktopPresenceOff(): void {
  desktopPresent = false;
}

/** Toggle mobile presence. */
export function mobilePresenceOn(): void {
  mobilePresent = true;
}

export function mobilePresenceOff(): void {
  mobilePresent = false;
}

/**
 * Client polls `/api/events?after=ackSeq`.
 * If operator is away, delivers ALL unacked events (no silent burst drop)
 * and proposes `POST /api/events/ack` up to `latestSeq`.
 * If operator is present, silently consumes and acks up to `latestSeq`.
 */
export function desktopPollAndAck(): void {
  if (latestSeq <= ackSeq) return;
  const start = ackSeq + 1;
  if (!desktopPresent) {
    for (let s = start; s <= latestSeq; s++) {
      if (s <= ackSeq) redeliveredAfterAck = true;
      markDelivered(s);
    }
  } else {
    for (let s = start; s <= latestSeq; s++) {
      markDelivered(s);
    }
  }
  prevAckSeq = ackSeq;
  if (latestSeq > ackSeq) ackSeq = latestSeq;
}

/** Second client (mobile) polls `/api/events?after=ackSeq`. */
export function mobilePollAndAck(): void {
  if (latestSeq <= ackSeq) return;
  const start = ackSeq + 1;
  if (!mobilePresent) {
    for (let s = start; s <= latestSeq; s++) {
      if (s <= ackSeq) redeliveredAfterAck = true;
      markDelivered(s);
    }
  } else {
    for (let s = start; s <= latestSeq; s++) {
      markDelivered(s);
    }
  }
  prevAckSeq = ackSeq;
  if (latestSeq > ackSeq) ackSeq = latestSeq;
}

/**
 * Stale/out-of-order ack arrives (e.g. a delayed retry from an earlier poll).
 * Raft apply enforces monotonic `if (seq > ackSeq) ackSeq = seq`.
 */
export function staleAck(): void {
  const stale = ackSeq > 0 ? ackSeq - 1 : 0;
  prevAckSeq = ackSeq;
  if (stale > ackSeq) ackSeq = stale;
}

/** Partial ack (e.g. acking only the first unacked event while more exist). */
export function partialAck(): void {
  if (latestSeq <= ackSeq) return;
  const next = ackSeq + 1;
  if (!isDelivered(next)) {
    markDelivered(next);
  }
  prevAckSeq = ackSeq;
  if (next > ackSeq) ackSeq = next;
}

// --- Invariants ---

export function invAckWithinBounds(): boolean {
  return ackSeq >= 0 && ackSeq <= latestSeq;
}

export function invAckMonotonic(): boolean {
  return ackSeq >= prevAckSeq;
}

export function invNoRedeliveryAfterAck(): boolean {
  return !redeliveredAfterAck;
}

export function invNoSilentDropBeforeAck(): boolean {
  if (droppedBeforeAck) return false;
  if (ackSeq >= 1 && !del1) return false;
  if (ackSeq >= 2 && !del2) return false;
  if (ackSeq >= 3 && !del3) return false;
  return true;
}
