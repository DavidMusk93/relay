/**
 * Formal TLA+ (tla-ts) model of Relay BE Self-Organizing Fan-Out / Fan-In Barrier
 * (rs/relay-loop/src/main.rs).
 *
 * When a coordinator agent dispatches K parallel subtasks (@se, @fd, ...),
 * child completions arrive asynchronously as delegate_caller callbacks.
 * The barrier accumulates child results and wakes the coordinator ONCE when
 * all K children settle (or when the bounded join timeout fires), preventing
 * premature partial wakeups and double-wake storms.
 *
 * Run:
 *   npx tla spec/fanout_join.ts
 */

let phase = "idle"; // "idle" | "waiting" | "joined" | "timed_out"
let dispatched = 0; // K in {1, 2, 3}
let settled = 0;
let lateIgnored = 0;
let joinWakeCount = 0;
let prematureWake = false;

// --- Actions ---

export function dispatchOne() {
  if (phase !== "idle") return;
  dispatched = 1;
  settled = 0;
  joinWakeCount = 0;
  phase = "waiting";
}

export function dispatchTwo() {
  if (phase !== "idle") return;
  dispatched = 2;
  settled = 0;
  joinWakeCount = 0;
  phase = "waiting";
}

export function dispatchThree() {
  if (phase !== "idle") return;
  dispatched = 3;
  settled = 0;
  joinWakeCount = 0;
  phase = "waiting";
}

export function childCallbackArrives() {
  if (phase !== "waiting") return;
  if (settled >= dispatched) return;
  settled = settled + 1;
  if (settled === dispatched) {
    joinWakeCount = joinWakeCount + 1;
    phase = "joined";
  }
}

export function joinTimeoutFires() {
  if (phase !== "waiting") return;
  if (settled >= dispatched) return;
  // Bounded timeout guarantees liveness even if a child dies silently.
  joinWakeCount = joinWakeCount + 1;
  phase = "timed_out";
}

export function lateCallbackIgnored() {
  if (phase !== "joined" && phase !== "timed_out") return;
  // Late callbacks after barrier release must NOT trigger a second join wake.
  if (settled + lateIgnored < dispatched) {
    lateIgnored = lateIgnored + 1;
  }
}

export function startNextRound() {
  if (phase !== "joined" && phase !== "timed_out") return;
  phase = "idle";
  dispatched = 0;
  settled = 0;
  lateIgnored = 0;
  joinWakeCount = 0;
}

// --- Safety Invariants ---

/** Coordinator never wakes while waiting with unsettled children before timeout. */
export function invNoPrematureWake(): boolean {
  if (phase === "waiting") return joinWakeCount === 0 && !prematureWake;
  return !prematureWake;
}

/** Barrier wakes the coordinator at most once per fan-out round. */
export function invAtMostOnceWake(): boolean {
  return joinWakeCount <= 1;
}

/** Settled + late ignored count never exceeds dispatched count. */
export function invSettledBounded(): boolean {
  return settled >= 0 && lateIgnored >= 0 && (settled + lateIgnored) <= dispatched;
}

/** Joined state implies all dispatched children settled and exactly one wake fired. */
export function invJoinedMeansAllSettled(): boolean {
  if (phase === "joined") {
    return dispatched > 0 && settled === dispatched && joinWakeCount === 1;
  }
  return true;
}

/** Timed-out release fires exactly one wake with partial progress preserved. */
export function invTimeoutWakesOnce(): boolean {
  if (phase === "timed_out") {
    return joinWakeCount === 1 && settled < dispatched;
  }
  return true;
}
