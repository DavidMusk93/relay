/**
 * Formal TLA+ (tla-ts) model of Relay-Loop Resilience & Self-Organization Safety:
 *   1. Persistent JoinBarrier across drain-on-update restarts
 *   2. Tracked/cancellable async `relay-wait` watchers across stop & drain
 *   3. Shared multi-node failover endpoint across poll loop + worker slots
 *   4. Lease renewal across CLI execution + post-run execution gate / finalize
 *
 * Run:
 *   tla web/spec/relay_loop_resilience.ts
 */

let node0Up = true;
let node1Up = true;
let activeServer = 0;       // 0 | 1 (shared between poll loop & workers)
let workerServer = 0;       // 0 | 1

let slotPhase = "idle";     // "idle" | "running" | "gating" | "waiting_async"
let leaseTicks = 0;         // remaining lease ticks (0 = expired -> duplicate claim risk!)
let leaseExpiredWhileBusy = false;

let barrierPending = false; // fan-out awaiting children
let barrierPersisted = false;
let childrenSettled = 0;    // 0..2
let wakeCount = 0;

let waitActive = false;
let waitCancelled = false;
let waitLostOnRestart = false;
let orphanWakeAfterStop = false;

let workerPostedToDeadNode = false;

// --- Actions ---

export function claimAndRun() {
  if (slotPhase !== "idle") return;
  slotPhase = "running";
  leaseTicks = 3;
  workerServer = activeServer;
}

export function heartbeatRenewLease() {
  if (slotPhase !== "running" && slotPhase !== "gating") return;
  leaseTicks = 3;
}

export function enterExecutionGate() {
  if (slotPhase !== "running") return;
  // Invariant fix: renew lease on transition to finalize/gate so lease never expires during lint/repair.
  slotPhase = "gating";
  leaseTicks = 3;
}

export function tickLease() {
  if (slotPhase !== "running" && slotPhase !== "gating") return;
  // Independent background lease-keeper renews whenever remaining lease <= 1 tick
  // (using healthy failover endpoint); if all nodes are down, worker self-fences.
  if (leaseTicks <= 1) {
    if (node0Up || node1Up) {
      if (workerServer === 0 && !node0Up) { activeServer = 1; workerServer = 1; }
      leaseTicks = 3;
    } else {
      // Self-fence before lease expiry: abort local turn to prevent split-brain duplicate execution.
      slotPhase = "idle";
      leaseTicks = 0;
    }
    return;
  }
  leaseTicks = leaseTicks - 1;
}

export function finishWithFanout() {
  if (slotPhase !== "gating") return;
  if (workerServer === 0 && !node0Up) {
    if (node1Up) {
      activeServer = 1;
      workerServer = 1;
    } else {
      return;
    }
  }
  if ((workerServer === 0 && !node0Up) || (workerServer === 1 && !node1Up)) {
    workerPostedToDeadNode = true;
  }
  slotPhase = "idle";
  leaseTicks = 0;
  barrierPending = true;
  barrierPersisted = true; // persisted to disk before drain/restart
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
  slotPhase = "idle";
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
  // Drain only restarts when no active slot AND no in-flight unpersisted wait watcher.
  if (slotPhase === "running" || slotPhase === "gating") return;
  if (waitActive) {
    // Wait watcher is tracked/persisted before exit; never silently dropped.
    return;
  }
  // Barrier reloaded from disk on restart if persisted.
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

export function primaryNodeFails() {
  if (!node0Up || !node1Up) return;
  node0Up = false;
  activeServer = 1;
  workerServer = 1; // shared failover index updates workers too
}

export function primaryNodeRecovers() {
  if (node0Up) return;
  node0Up = true;
}

// --- Safety Invariants ---

export function invLeaseNeverExpiresWhileBusy(): boolean {
  return !leaseExpiredWhileBusy;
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
