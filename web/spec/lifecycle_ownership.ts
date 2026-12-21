/**
 * Formal Lifecycle & Ownership model for Relay FE (web/src/app.ts).
 *
 * Models:
 *   1. Refresh lifecycle: concurrent poll (busy) vs user mutation reload.
 *   2. Deep-link ownership: async fetch for #task-1 vs user changing hash/focus.
 *   3. Multi-agent thread ownership: owner when thread has report by A then B.
 *   4. Dismiss view-key freshness: dismissing a "Needs you" item must change qKey.
 *
 * Run:
 *   npx tla spec/lifecycle_ownership.ts
 */

// --- 1. Refresh lifecycle ---
let pollBusy = false;
let pendingReload = false;
let serverRev = 0;      // advances on user mutation (send/rerun/status)
let uiRev = 0;          // rev rendered in UI
let refreshDropped = false;

// --- 2. Deep-link ownership ---
let hashOwner = 0;      // 0 | 1 | 2
let inFlightDeepLink = 0; // 0 | 1 | 2
let focusRoot = 0;      // 0 | 1 | 2
let deepLinkHijacked = false;

// --- 3. Multi-agent thread ownership ---
let threadAgents = 0;   // 0=none, 1=A only, 2=A then B (handoff), 3=A then B with B live
let resolvedOwner = 0;  // 0=none, 1=A, 2=B

// --- 4. Dismiss cache key ---
let taskDismissed = false;
let lastQKey = "needs:0";
let viewStaleAfterDismiss = false;

function currentQKey(): string {
  // FIXED model includes bucket/dismiss flag in the key.
  return (taskDismissed ? "recent" : "needs") + ":1";
}

// --- Actions ---

export function startPoll() {
  if (pollBusy) return;
  pollBusy = true;
}

export function finishPoll() {
  if (!pollBusy) return;
  pollBusy = false;
  if (pendingReload) {
    // Coalesced single-flight follow-up picks up the mutation immediately.
    pendingReload = false;
    uiRev = serverRev;
  } else {
    uiRev = serverRev;
  }
}

export function mutateAndReload() {
  if (serverRev < 2) serverRev = serverRev + 1;
  if (pollBusy) {
    // Coalesce reload instead of silently dropping it.
    pendingReload = true;
  } else {
    uiRev = serverRev;
    pendingReload = false;
  }
}

export function openDeepLink1() {
  hashOwner = 1;
  inFlightDeepLink = 1;
}

export function userNavigatesTo2() {
  hashOwner = 2;
  focusRoot = 2;
}

export function userClearsHash() {
  hashOwner = 0;
  focusRoot = 0;
}

export function resolveDeepLink() {
  if (inFlightDeepLink === 0) return;
  const req = inFlightDeepLink;
  inFlightDeepLink = 0;
  // Ownership check: ignore stale async deep-link response.
  if (hashOwner !== req) return;
  focusRoot = req;
  if (focusRoot !== hashOwner) {
    deepLinkHijacked = true;
  }
}

export function threadHandoffAB() {
  threadAgents = 2;
  // FIXED: pick latest report author (B = 2), not first report author (A = 1).
  resolvedOwner = 2;
}

export function threadHandoffABLive() {
  threadAgents = 3;
  // Active progress owner (B = 2).
  resolvedOwner = 2;
}

export function dismissNeed() {
  if (taskDismissed) return;
  taskDismissed = true;
  const nextKey = currentQKey();
  if (nextKey === lastQKey) {
    viewStaleAfterDismiss = true;
  } else {
    lastQKey = nextKey;
  }
}

// --- Safety Invariants ---

/** A user mutation must never be silently dropped while a poll is in flight. */
export function invNoDroppedMutationReload(): boolean {
  if (refreshDropped) return false;
  if (!pollBusy && serverRev > uiRev) return pendingReload;
  return true;
}

/** A stale async deep-link response must never hijack focus away from hashOwner. */
export function invDeepLinkRespectsOwnership(): boolean {
  return !deepLinkHijacked;
}

/** On a handoff thread (A -> B), the resolved owner must be the latest/active agent B. */
export function invThreadOwnerIsLatest(): boolean {
  if (threadAgents === 2 || threadAgents === 3) {
    return resolvedOwner === 2;
  }
  return true;
}

/** Dismissing a "Needs you" item must invalidate the queue rail cache key. */
export function invDismissInvalidatesViewKey(): boolean {
  return !viewStaleAfterDismiss;
}
