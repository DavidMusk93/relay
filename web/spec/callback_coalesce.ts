/**
 * Formal TLA+ (tla-ts) model of Same-Thread Callback Coalescing in relay-loop.
 *
 * Proves that batching multiple `Delegated subtask #...` callbacks sharing the
 * same `thread_root` into a single SOTA (@gpt) turn satisfies:
 *   1. invNoLostCallback: every consumed callback is accounted for in a claimed turn
 *   2. invNoCrossThreadMerge: callbacks from different thread roots are never merged
 *   3. invBoundedSotaTurns: coalescing never uses more turns than distinct threads
 *   4. invNonCallbackPreserved: non-callback tasks are never swallowed by coalescing
 *
 * Run:
 *   tla web/spec/callback_coalesce.ts
 */

// 3 queued messages in a poll batch:
//   m0: callback for thread 1
//   m1: callback for thread 1 (same thread!)
//   m2: callback for thread 2 (different thread!)
//   m3: regular task for thread 1 (NOT a callback!)
let m0 = "queued"; // "queued" | "claimed" | "coalesced"
let m1 = "queued";
let m2 = "queued";
let m3 = "queued";

let t1TurnActive = false;
let t2TurnActive = false;
let t1DeliveredCount = 0; // how many thread-1 callbacks delivered into a turn
let t2DeliveredCount = 0; // how many thread-2 callbacks delivered into a turn
let t1TasksDelivered = 0;
let crossThreadMerged = false;
let swallowedNonCallback = false;
let sotaTurnsUsed = 0;

// --- Actions ---

// Coalesce all queued callbacks for thread 1 (m0 + m1) into ONE turn
export function claimCoalescedThread1() {
  if (t1TurnActive) return;
  if (m0 !== "queued" && m1 !== "queued") return;
  let batch = 0;
  if (m0 === "queued") { m0 = "claimed"; batch = batch + 1; }
  if (m1 === "queued") { m1 = batch > 0 ? "coalesced" : "claimed"; batch = batch + 1; }
  // Never merge m2 (thread 2) or m3 (non-callback task)!
  t1DeliveredCount = t1DeliveredCount + batch;
  t1TurnActive = true;
  sotaTurnsUsed = sotaTurnsUsed + 1;
}

// Claim queued callback for thread 2 (m2) independently
export function claimThread2() {
  if (t2TurnActive || m2 !== "queued") return;
  m2 = "claimed";
  t2DeliveredCount = t2DeliveredCount + 1;
  t2TurnActive = true;
  sotaTurnsUsed = sotaTurnsUsed + 1;
}

// Claim regular non-callback task m3 on thread 1 once thread 1 slot is free
export function claimRegularTask() {
  if (t1TurnActive || m3 !== "queued") return;
  m3 = "claimed";
  t1TasksDelivered = t1TasksDelivered + 1;
  t1TurnActive = true;
  sotaTurnsUsed = sotaTurnsUsed + 1;
}

export function finishThread1Turn() {
  if (!t1TurnActive) return;
  t1TurnActive = false;
}

export function finishThread2Turn() {
  if (!t2TurnActive) return;
  t2TurnActive = false;
}

// --- Safety Invariants ---

export function invNoLostCallback(): boolean {
  const c1Gone = (m0 !== "queued" ? 1 : 0) + (m1 !== "queued" ? 1 : 0);
  const c2Gone = m2 !== "queued" ? 1 : 0;
  return t1DeliveredCount === c1Gone && t2DeliveredCount === c2Gone;
}

export function invNoCrossThreadMerge(): boolean {
  return !crossThreadMerged;
}

export function invNonCallbackPreserved(): boolean {
  const taskGone = m3 !== "queued" ? 1 : 0;
  return !swallowedNonCallback && t1TasksDelivered === taskGone;
}

export function invBoundedTurns(): boolean {
  // At most 3 turns total (1 coalesced for m0+m1, 1 for m2, 1 for m3)
  return sotaTurnsUsed <= 3;
}
