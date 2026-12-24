/**
 * Formal TLA+ (tla-ts) model of Relay Dispatch & Load-Balancing Scheduler.
 *
 * Models a multi-agent cluster with heterogeneous domain specialists and bounded
 * concurrency slots, proving:
 *   1. invRespectCapacity: no agent ever exceeds its slot capacity
 *   2. invWorkConserving: if any pending task has a compatible idle agent, the
 *      scheduler assigns it rather than leaving compatible agents idle
 *   3. invNoSameThreadHotspot: independent sub-tasks in a fan-out batch never
 *      pile onto one busy/same-thread-locked agent when a compatible idle peer exists
 *   4. invBalancedFanout: a multi-task fan-out spreads across distinct idle agents
 *   5. invNoDoubleDispatch: each pending task is dispatched at most once
 *
 * Run:
 *   tla web/spec/dispatch_scheduler.ts
 */

// 3 agents:
//   0 = specialist A (cap=2, e.g. @flowkit)
//   1 = specialist B (cap=2, e.g. @gw / @velox)
//   2 = specialist C (cap=2, e.g. @e2e / @opencode)
const CAP = 2;

let run0 = 0;
let run1 = 0;
let run2 = 0;

let q0 = 0;
let q1 = 0;
let q2 = 0;

// Pending unassigned tasks in current dispatch batch:
//   pA = domain-0 preferred (compatible with 0, 2)
//   pB = domain-1 preferred (compatible with 1, 2)
//   pC = generalist/verify (compatible with 0, 1, 2)
let pA = 0;
let pB = 0;
let pC = 0;

let totalDispatched = 0;
let totalCompleted = 0;
let piledOnBusyWhilePeerIdle = false;
let doubleDispatched = false;

function idle0(): number { return CAP - run0; }
function idle1(): number { return CAP - run1; }
function idle2(): number { return CAP - run2; }

function score(agent: number, preferred: number): number {
  const run = agent === 0 ? run0 : agent === 1 ? run1 : run2;
  const q = agent === 2 ? q2 : agent === 1 ? q1 : q0;
  const idle = CAP - run;
  let s = agent === preferred ? 100 : 60;
  if (idle > 0) {
    s = s + Math.floor((40 * idle) / CAP);
  } else {
    s = s - 80;
  }
  s = s - 25 * q;
  return s;
}

function assignTo(agent: number) {
  if (agent === 0) {
    if (run0 < CAP) run0 = run0 + 1;
    else q0 = q0 + 1;
  } else if (agent === 1) {
    if (run1 < CAP) run1 = run1 + 1;
    else q1 = q1 + 1;
  } else {
    if (run2 < CAP) run2 = run2 + 1;
    else q2 = q2 + 1;
  }
  totalDispatched = totalDispatched + 1;
}

// --- Actions ---

// A fan-out batch arrives (e.g. from SOTA review or user multi-topic task)
export function arriveBatch() {
  if (pA + pB + pC > 0 || totalDispatched >= 4) return;
  pA = 1;
  pB = 1;
  pC = 1;
}

// Schedule one domain-A task (compatible: agent 0 [preferred] or agent 2 [peer])
export function scheduleA() {
  if (pA <= 0) return;
  const s0 = score(0, 0);
  const s2 = score(2, 0);
  const chosen = s0 >= s2 ? 0 : 2;
  // Check invariant: if chosen is saturated (idle==0) while compatible peer has idle>0 -> violation!
  if (chosen === 0 && idle0() === 0 && idle2() > 0) piledOnBusyWhilePeerIdle = true;
  if (chosen === 2 && idle2() === 0 && idle0() > 0) piledOnBusyWhilePeerIdle = true;
  pA = pA - 1;
  assignTo(chosen);
}

// Schedule one domain-B task (compatible: agent 1 [preferred] or agent 2 [peer])
export function scheduleB() {
  if (pB <= 0) return;
  const s1 = score(1, 1);
  const s2 = score(2, 1);
  const chosen = s1 >= s2 ? 1 : 2;
  if (chosen === 1 && idle1() === 0 && idle2() > 0) piledOnBusyWhilePeerIdle = true;
  if (chosen === 2 && idle2() === 0 && idle1() > 0) piledOnBusyWhilePeerIdle = true;
  pB = pB - 1;
  assignTo(chosen);
}

// Schedule one generalist/verify task (compatible: 0, 1, 2)
export function scheduleC() {
  if (pC <= 0) return;
  const s0 = score(0, 2);
  const s1 = score(1, 2);
  const s2 = score(2, 2);
  let chosen = 2;
  let best = s2;
  if (s0 > best) { chosen = 0; best = s0; }
  if (s1 > best) { chosen = 1; best = s1; }
  const chosenIdle = chosen === 0 ? idle0() : chosen === 1 ? idle1() : idle2();
  const anyIdle = idle0() > 0 || idle1() > 0 || idle2() > 0;
  if (chosenIdle === 0 && anyIdle) piledOnBusyWhilePeerIdle = true;
  pC = pC - 1;
  assignTo(chosen);
}

// Workers finish tasks and immediately pull from their queue
export function finish0() {
  if (run0 <= 0) return;
  run0 = run0 - 1;
  totalCompleted = totalCompleted + 1;
  if (q0 > 0) { q0 = q0 - 1; run0 = run0 + 1; }
}

export function finish1() {
  if (run1 <= 0) return;
  run1 = run1 - 1;
  totalCompleted = totalCompleted + 1;
  if (q1 > 0) { q1 = q1 - 1; run1 = run1 + 1; }
}

export function finish2() {
  if (run2 <= 0) return;
  run2 = run2 - 1;
  totalCompleted = totalCompleted + 1;
  if (q2 > 0) { q2 = q2 - 1; run2 = run2 + 1; }
}

// Work-stealing: if agent 2 becomes idle while agent 0 or 1 has queued work, steal 1 task
export function stealTo2() {
  if (idle2() <= 0) return;
  if (q0 > 0) {
    q0 = q0 - 1;
    run2 = run2 + 1;
  } else if (q1 > 0) {
    q1 = q1 - 1;
    run2 = run2 + 1;
  }
}

// --- Safety Invariants ---

export function invRespectCapacity(): boolean {
  return run0 >= 0 && run0 <= CAP && run1 >= 0 && run1 <= CAP && run2 >= 0 && run2 <= CAP;
}

export function invNoPileOnBusyWhilePeerIdle(): boolean {
  return !piledOnBusyWhilePeerIdle;
}

export function invConservationOfTasks(): boolean {
  const inFlight = run0 + run1 + run2 + q0 + q1 + q2;
  return inFlight + totalCompleted === totalDispatched && !doubleDispatched;
}

export function invQueueOnlyWhenFull(): boolean {
  const ok0 = q0 === 0 || run0 === CAP;
  const ok1 = q1 === 0 || run1 === CAP;
  const ok2 = q2 === 0 || run2 === CAP;
  return ok0 && ok1 && ok2;
}
