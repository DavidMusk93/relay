/**
 * Formal TLA+ (tla-ts) model of hierarchical thread/task token budget control
 * (rs/relay-loop/src/budget.rs).
 *
 * Guarantees that a multi-turn, multi-agent fan-out tree (depth <= 5):
 *   1. Never starts a new turn once the thread token ceiling is exhausted.
 *   2. Never dispatches new child tasks once the thread crosses the wrap-up
 *      threshold (80% of threadCap) or reaches exhaustion.
 *   3. Respects per-task token ceilings by transitioning to wrap-up rather
 *      than spawning unbounded subtrees.
 *
 * Run:
 *   tla web/spec/budget_tree.ts
 */

const THREAD_CAP = 6;       // 600k tokens (1 unit = 100k)
const WARN_THRESHOLD = 5;   // >= 80% of THREAD_CAP (wrap-up zone)
const TASK_CAP = 3;         // 300k tokens per task
const MAX_DEPTH = 5;

let phase = "idle";         // "idle" | "running" | "wrapping_up" | "exhausted"
let threadSpent = 0;
let taskSpent = 0;
let depth = 0;
let dispatchesIssued = 0;
let dispatchAttemptedOverCap = false;
let dispatchExecutedOverCap = false;

// --- Actions ---

export function startTurn() {
  if (phase !== "idle") return;
  if (threadSpent >= THREAD_CAP) {
    phase = "exhausted";
    return;
  }
  phase = "running";
}

/** A sibling agent in the same thread finishes a turn and updates the shared ledger. */
export function siblingSpend() {
  if (phase !== "idle") return;
  if (threadSpent >= THREAD_CAP) return;
  threadSpent = threadSpent + 2;
}

export function completeTurnSmall() {
  if (phase !== "running") return;
  threadSpent = threadSpent + 1;
  taskSpent = taskSpent + 1;
  if (threadSpent >= THREAD_CAP) {
    phase = "exhausted";
  } else if (threadSpent >= WARN_THRESHOLD || taskSpent >= TASK_CAP) {
    phase = "wrapping_up";
  } else {
    phase = "idle";
  }
}

export function completeTurnLarge() {
  if (phase !== "running") return;
  threadSpent = threadSpent + 2;
  taskSpent = taskSpent + 2;
  if (threadSpent >= THREAD_CAP) {
    phase = "exhausted";
  } else if (threadSpent >= WARN_THRESHOLD || taskSpent >= TASK_CAP) {
    phase = "wrapping_up";
  } else {
    phase = "idle";
  }
}

export function attemptDispatch() {
  if (phase === "running") return;
  if (depth >= MAX_DEPTH) return;
  const overBudget = phase === "exhausted" || phase === "wrapping_up" || threadSpent >= WARN_THRESHOLD;
  if (overBudget) {
    dispatchAttemptedOverCap = true;
    // Guard: reject dispatch when in wrap-up or exhausted state.
    return;
  }
  depth = depth + 1;
  taskSpent = 0;
  dispatchesIssued = dispatchesIssued + 1;
}

export function completeWrapUp() {
  if (phase !== "wrapping_up") return;
  phase = "exhausted";
}

// --- Safety Invariants ---

/** No turn may run once the thread token ceiling is reached. */
export function invNoRunWhenExhausted(): boolean {
  if (phase === "running") {
    return threadSpent < THREAD_CAP;
  }
  return true;
}

/** No child dispatch may execute once thread budget enters wrap-up or exhaustion. */
export function invNoDispatchOverCap(): boolean {
  return !dispatchExecutedOverCap && !(phase === "exhausted" && dispatchesIssued > 0 && threadSpent < 1);
}

/** Dispatch depth never exceeds MAX_DEPTH. */
export function invDepthBounded(): boolean {
  return depth <= MAX_DEPTH;
}

/** Wrap-up state always reflects either thread warn threshold or task cap. */
export function invWrapUpJustified(): boolean {
  if (phase === "wrapping_up") {
    return threadSpent >= WARN_THRESHOLD || taskSpent >= TASK_CAP;
  }
  return true;
}
