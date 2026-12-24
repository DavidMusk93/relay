/**
 * Formal TLA+ (tla-ts) model of Relay Auto-Todo Lifecycle & Descendant DAG Closure.
 *
 * Prevents premature "done" (strikethrough) when a follow-up task finishes `ok`
 * merely by dispatching child tasks (e.g. #13121 -> #13237 -> #13235) or while
 * open contract items / incomplete follow-ups remain.
 *
 * Run:
 *   tla web/spec/todo_lifecycle.ts
 */

// Task states: "none" | "queued" | "running" | "ok" | "failed"
let t0 = "none";
let c1 = "none";
let c2 = "none";

// Remaining unclosed contract items reported on latest settled frontier (0..2)
let openContract = 0;
// Whether root report flagged `followup: incomplete` without closing work
let incompleteFlag = false;
// Whether settled leaf report actually contains domain closure evidence
// (e.g. permission approved / E2E passed / seed rollout verified — NOT merely a harness preflight fix!)
let evidenceClosed = false;
// Derived Todo lifecycle: "open" | "queued" | "running" | "failed" | "done"
let todoState = "open";
// Tracks whether a page reload altered the derived state (must stay false)
let reloadMismatch = false;

function deriveTodoState(): string {
  if (t0 === "none") return "open";
  // 1. Any active descendant or root task keeps Todo alive (running > queued)
  if (t0 === "running" || c1 === "running" || c2 === "running") return "running";
  if (t0 === "queued" || c1 === "queued" || c2 === "queued") return "queued";
  // 2. All tasks in tree settled: any unrecovered failure -> failed
  if (t0 === "failed" || c1 === "failed" || c2 === "failed") return "failed";
  // 3. All tasks settled ok, but open contract, incomplete flag, OR missing domain closure evidence -> NOT done!
  if (openContract > 0 || incompleteFlag || !evidenceClosed) return "open";
  // 4. Tree is non-empty, all tasks settled ok, zero open contract, AND domain closure evidence verified -> done
  return "done";
}

function syncDerived() {
  todoState = deriveTodoState();
}

// --- Actions ---

export function dispatchFollowup() {
  if (t0 !== "none" && todoState !== "open" && todoState !== "failed") return;
  t0 = "queued";
  c1 = "none";
  c2 = "none";
  openContract = 0;
  incompleteFlag = false;
  evidenceClosed = false;
  syncDerived();
}

export function t0Start() {
  if (t0 !== "queued") return;
  t0 = "running";
  syncDerived();
}

// Root task finishes `ok`, spawns 1 or 2 child tasks, and reports open contract items
export function t0FinishAndSpawnChildren() {
  if (t0 !== "running") return;
  t0 = "ok";
  c1 = "queued";
  c2 = "queued";
  openContract = 2;
  incompleteFlag = false;
  syncDerived();
}

// Root task finishes `ok` without spawning children, but still reports open contract / incomplete
export function t0FinishIncompleteNoDispatch() {
  if (t0 !== "running") return;
  t0 = "ok";
  openContract = 1;
  incompleteFlag = true;
  syncDerived();
}

// Root task directly closes all work cleanly WITH domain closure evidence
export function t0FinishClosed() {
  if (t0 !== "running") return;
  t0 = "ok";
  openContract = 0;
  incompleteFlag = false;
  evidenceClosed = true;
  syncDerived();
}

// Root task finishes ok (e.g. fixed a harness/preflight script like #12840) WITHOUT closing the domain todo
export function t0FinishWithoutDomainEvidence() {
  if (t0 !== "running") return;
  t0 = "ok";
  openContract = 0;
  incompleteFlag = false;
  evidenceClosed = false;
  syncDerived();
}

export function t0Fail() {
  if (t0 !== "running") return;
  t0 = "failed";
  syncDerived();
}

export function c1Start() {
  if (c1 !== "queued") return;
  c1 = "running";
  syncDerived();
}

export function c1FinishClosed() {
  if (c1 !== "running") return;
  c1 = "ok";
  if (openContract > 0) openContract = openContract - 1;
  if (openContract === 0) evidenceClosed = true;
  syncDerived();
}

export function c1FinishStillOpen() {
  if (c1 !== "running") return;
  c1 = "ok";
  // child finished ok but did NOT close its contract item
  syncDerived();
}

export function c1Fail() {
  if (c1 !== "running") return;
  c1 = "failed";
  syncDerived();
}

export function c2Start() {
  if (c2 !== "queued") return;
  c2 = "running";
  syncDerived();
}

export function c2FinishClosed() {
  if (c2 !== "running") return;
  c2 = "ok";
  if (openContract > 0) openContract = openContract - 1;
  if (openContract === 0) evidenceClosed = true;
  syncDerived();
}

export function c2Fail() {
  if (c2 !== "running") return;
  c2 = "failed";
  syncDerived();
}

export function reloadPage() {
  const before = todoState;
  const after = deriveTodoState();
  if (before !== after) reloadMismatch = true;
  todoState = after;
}

// --- Safety Invariants ---

export function invNeverDoneWhileAnyTaskActive(): boolean {
  const anyActive =
    t0 === "queued" || t0 === "running" ||
    c1 === "queued" || c1 === "running" ||
    c2 === "queued" || c2 === "running";
  return !anyActive || todoState !== "done";
}

export function invRunningDominatesQueued(): boolean {
  const anyRunning = t0 === "running" || c1 === "running" || c2 === "running";
  return !anyRunning || todoState === "running";
}

export function invNeverDoneWithOpenContract(): boolean {
  return (openContract === 0 && !incompleteFlag) || todoState !== "done";
}

export function invNeverDoneOnFailure(): boolean {
  const anyActive =
    t0 === "queued" || t0 === "running" ||
    c1 === "queued" || c1 === "running" ||
    c2 === "queued" || c2 === "running";
  const anyFailed = t0 === "failed" || c1 === "failed" || c2 === "failed";
  return anyActive || !anyFailed || todoState === "failed";
}

export function invDoneRequiresFullClosure(): boolean {
  if (todoState !== "done") return true;
  const t0Ok = t0 === "ok";
  const c1Ok = c1 === "none" || c1 === "ok";
  const c2Ok = c2 === "none" || c2 === "ok";
  return t0Ok && c1Ok && c2Ok && openContract === 0 && !incompleteFlag && evidenceClosed;
}

export function invReloadDeterministic(): boolean {
  return !reloadMismatch;
}
