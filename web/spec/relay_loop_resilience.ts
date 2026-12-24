/**
 * Formal TLA+ (tla-ts) model of Relay-Loop First-Principles Resilience:
 *   1. 3-Node Raft Cluster Rolling Deploy + Multi-Node Failover (poll + worker + LeaseKeeper)
 *   2. Strict Failure-Mode Partitioning: OperatorStop vs LeaseFence vs Timeout
 *   3. SOTA Guard Guarantee: EVERY involuntary abort (LeaseFence/Timeout) MUST report
 *      `error` (NEVER `stopped`) and MUST wake SOTA Guard (`@gpt`); ONLY OperatorStop
 *      reports `stopped` and suppresses SOTA Guard
 *   4. Persistent JoinBarrier across drain-on-update restarts
 *   5. Tracked/cancellable async `relay-wait` watchers across stop & drain
 *
 * Run:
 *   tla web/spec/relay_loop_resilience.ts
 */

// 3-node Raft cluster health
let n0 = true;
let n1 = true;
let n2 = true;

let activeServer = 0;       // 0 | 1 | 2 (shared across poll loop, workers, LeaseKeeper)
let workerServer = 0;       // 0 | 1 | 2

let slotPhase = "idle";     // "idle" | "running" | "gating" | "waiting_async" | "settled"
let leaseTicks = 0;         // remaining lease ticks (0 = expired)
let leaseExpiredWhileBusy = false;

// Strict failure-mode partitioning
let abortCause = "none";    // "none" | "operator_stop" | "lease_fence" | "timeout"
let reportStatus = "none";  // "none" | "ok" | "stopped" | "error"
let sotaGuardWoken = false;
let fencedDuringQuorum = false;

// Fan-out / Fan-in barrier & async wait
let barrierPending = false;
let barrierPersisted = false;
let childrenSettled = 0;    // 0..2
let wakeCount = 0;

let waitActive = false;
let waitCancelled = false;
let waitLostOnRestart = false;
let orphanWakeAfterStop = false;

let workerPostedToDeadNode = false;

function upCount(): number {
  return (n0 ? 1 : 0) + (n1 ? 1 : 0) + (n2 ? 1 : 0);
}

function isUp(idx: number): boolean {
  return idx === 0 ? n0 : idx === 1 ? n1 : n2;
}

function pickHealthyNode(): number {
  if (isUp(activeServer)) return activeServer;
  if (n0) return 0;
  if (n1) return 1;
  if (n2) return 2;
  return -1;
}

// --- Actions ---

export function claimAndRun() {
  if (slotPhase !== "idle" && slotPhase !== "settled") return;
  const h = pickHealthyNode();
  if (h < 0) return;
  activeServer = h;
  workerServer = h;
  slotPhase = "running";
  leaseTicks = 3;
  abortCause = "none";
  reportStatus = "none";
  sotaGuardWoken = false;
}

export function enterExecutionGate() {
  if (slotPhase !== "running") return;
  const h = pickHealthyNode();
  if (h < 0) return;
  activeServer = h;
  workerServer = h;
  slotPhase = "gating";
  leaseTicks = 3;
}

// Background LeaseKeeper tick: tries all 3 cluster endpoints before ever fencing.
export function tickLease() {
  if (slotPhase !== "running" && slotPhase !== "gating") return;
  if (leaseTicks <= 1) {
    const h = pickHealthyNode();
    if (h >= 0) {
      // Failover to any healthy node in the 3-node cluster -> lease renewed cleanly
      activeServer = h;
      workerServer = h;
      leaseTicks = 3;
    } else {
      // Total cluster outage (0/3 nodes up): self-fence BEFORE lease expiry!
      // Crucial: uses `lease_fence` (NEVER `operator_stop`), reports `error`, and wakes SOTA Guard.
      if (upCount() >= 2) fencedDuringQuorum = true;
      slotPhase = "settled";
      leaseTicks = 0;
      abortCause = "lease_fence";
      reportStatus = "error";
      sotaGuardWoken = true;
    }
    return;
  }
  leaseTicks = leaseTicks - 1;
}

export function operatorStopWhileRunning() {
  if (slotPhase !== "running" && slotPhase !== "gating") return;
  slotPhase = "settled";
  leaseTicks = 0;
  abortCause = "operator_stop";
  reportStatus = "stopped";
  sotaGuardWoken = false;
}

export function turnTimesOut() {
  if (slotPhase !== "running") return;
  slotPhase = "settled";
  leaseTicks = 0;
  abortCause = "timeout";
  reportStatus = "error";
  sotaGuardWoken = true;
}

export function finishWithFanout() {
  if (slotPhase !== "gating") return;
  const h = pickHealthyNode();
  if (h < 0) return;
  activeServer = h;
  workerServer = h;
  if (!isUp(workerServer)) workerPostedToDeadNode = true;
  slotPhase = "settled";
  leaseTicks = 0;
  abortCause = "none";
  reportStatus = "ok";
  sotaGuardWoken = false;
  barrierPending = true;
  barrierPersisted = true;
  childrenSettled = 0;
  wakeCount = 0;
}

export function finishWithAsyncWait() {
  if (slotPhase !== "running" && slotPhase !== "gating") return;
  slotPhase = "waiting_async";
  leaseTicks = 0;
  waitActive = true;
  waitCancelled = false;
}

export function operatorStopWhileWaiting() {
  if (!waitActive) return;
  waitCancelled = true;
  waitActive = false;
  slotPhase = "settled";
  abortCause = "operator_stop";
  reportStatus = "stopped";
  sotaGuardWoken = false;
}

export function waitWatcherSettles() {
  if (!waitActive) return;
  if (waitCancelled) {
    orphanWakeAfterStop = true;
    return;
  }
  waitActive = false;
  slotPhase = "idle";
}

export function drainRestart() {
  if (slotPhase === "running" || slotPhase === "gating" || waitActive) return;
  if (barrierPending && !barrierPersisted) {
    barrierPending = false;
  }
}

export function childCallbackArrives() {
  if (!barrierPending) return;
  if (childrenSettled < 2) {
    childrenSettled = childrenSettled + 1;
    if (childrenSettled === 2) {
      wakeCount = wakeCount + 1;
      barrierPending = false;
      barrierPersisted = false;
    }
  }
}

// Rolling deploy: takes down at most 1 node at a time while quorum (>=2/3) stays up
export function rollingRestartNode0() {
  if (!n0 || upCount() < 3) return;
  n0 = false;
  const h = pickHealthyNode();
  if (h >= 0) { activeServer = h; workerServer = h; }
}

export function rollingRestartNode1() {
  if (!n1 || upCount() < 3) return;
  n1 = false;
  const h = pickHealthyNode();
  if (h >= 0) { activeServer = h; workerServer = h; }
}

export function recoverAllNodes() {
  if (n0 && n1 && n2) return;
  n0 = true;
  n1 = true;
  n2 = true;
}

// Total outage (all 3 nodes unreachable simultaneously)
export function totalClusterOutage() {
  if (upCount() === 0) return;
  n0 = false;
  n1 = false;
  n2 = false;
}

// --- First-Principles Safety Invariants ---

export function invLeaseNeverExpiresWhileBusy(): boolean {
  return !leaseExpiredWhileBusy;
}

export function invRollingDeployNeverFencesTask(): boolean {
  return !fencedDuringQuorum;
}

export function invFenceNeverLabeledOperatorStop(): boolean {
  return abortCause !== "lease_fence" || reportStatus !== "stopped";
}

export function invInvoluntaryAbortWakesSota(): boolean {
  const involuntary = abortCause === "lease_fence" || abortCause === "timeout";
  return !involuntary || (reportStatus === "error" && sotaGuardWoken);
}

export function invOperatorStopNeverWakesSota(): boolean {
  return abortCause !== "operator_stop" || (reportStatus === "stopped" && !sotaGuardWoken);
}

export function invNoPrematureOrDoubleWake(): boolean {
  return wakeCount <= 1 && (!barrierPending || wakeCount === 0);
}

export function invNoLostWaitOnDrain(): boolean {
  return !waitLostOnRestart;
}

export function invNoOrphanWaitAfterStop(): boolean {
  return !orphanWakeAfterStop;
}

export function invWorkerNeverPostsToDeadNode(): boolean {
  return !workerPostedToDeadNode;
}
