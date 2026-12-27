/**
 * Formal TLA+ (tla-ts) model of diverge-then-converge branch-race exploration
 * (rs/relay-loop/src/explore.rs).
 *
 * Guarantees:
 *   1. At most MAX_BRANCHES (3) hypotheses run in parallel, each strictly bounded
 *      by BRANCH_CAP (30K tokens = 3 units).
 *   2. At most one winning branch may ever be promoted.
 *   3. Once decided, every non-winning branch is killed (zero orphan worktrees
 *      or lingering runners).
 *
 * Run:
 *   tla web/spec/branch_race.ts
 */

const MAX_BRANCHES = 3;
const BRANCH_CAP = 3; // 30K tokens per branch (1 unit = 10K)

let phase = "init";     // "init" | "racing" | "decided"
let b1 = "idle";        // "idle" | "running" | "scored" | "promoted" | "killed"
let b2 = "idle";
let b3 = "idle";
let b1Spent = 0;
let b2Spent = 0;
let b3Spent = 0;
let totalSpent = 0;
let promotedCount = 0;

// --- Actions ---

export function spawnTwoBranches() {
  if (phase !== "init") return;
  phase = "racing";
  b1 = "running";
  b2 = "running";
  b3 = "idle";
}

export function spawnThreeBranches() {
  if (phase !== "init") return;
  phase = "racing";
  b1 = "running";
  b2 = "running";
  b3 = "running";
}

export function stepBranch1() {
  if (phase !== "racing" || b1 !== "running") return;
  if (b1Spent >= BRANCH_CAP) {
    b1 = "scored";
    return;
  }
  b1Spent = b1Spent + 1;
  totalSpent = totalSpent + 1;
  if (b1Spent >= BRANCH_CAP) {
    b1 = "scored";
  }
}

export function finishBranch1Early() {
  if (phase !== "racing" || b1 !== "running") return;
  b1 = "scored";
}

export function stepBranch2() {
  if (phase !== "racing" || b2 !== "running") return;
  if (b2Spent >= BRANCH_CAP) {
    b2 = "scored";
    return;
  }
  b2Spent = b2Spent + 1;
  totalSpent = totalSpent + 1;
  if (b2Spent >= BRANCH_CAP) {
    b2 = "scored";
  }
}

export function finishBranch2Early() {
  if (phase !== "racing" || b2 !== "running") return;
  b2 = "scored";
}

export function stepBranch3() {
  if (phase !== "racing" || b3 !== "running") return;
  if (b3Spent >= BRANCH_CAP) {
    b3 = "scored";
    return;
  }
  b3Spent = b3Spent + 1;
  totalSpent = totalSpent + 1;
  if (b3Spent >= BRANCH_CAP) {
    b3 = "scored";
  }
}

export function finishBranch3Early() {
  if (phase !== "racing" || b3 !== "running") return;
  b3 = "scored";
}

function allActiveScored(): boolean {
  const ok1 = b1 === "scored" || b1 === "idle";
  const ok2 = b2 === "scored" || b2 === "idle";
  const ok3 = b3 === "scored" || b3 === "idle";
  return ok1 && ok2 && ok3;
}

export function promoteBranch1() {
  if (phase !== "racing" || !allActiveScored() || b1 !== "scored") return;
  b1 = "promoted";
  if (b2 === "scored") b2 = "killed";
  if (b3 === "scored") b3 = "killed";
  promotedCount = 1;
  phase = "decided";
}

export function promoteBranch2() {
  if (phase !== "racing" || !allActiveScored() || b2 !== "scored") return;
  b2 = "promoted";
  if (b1 === "scored") b1 = "killed";
  if (b3 === "scored") b3 = "killed";
  promotedCount = 1;
  phase = "decided";
}

export function abortRace() {
  if (phase !== "racing") return;
  if (b1 === "running" || b1 === "scored") b1 = "killed";
  if (b2 === "running" || b2 === "scored") b2 = "killed";
  if (b3 === "running" || b3 === "scored") b3 = "killed";
  promotedCount = 0;
  phase = "decided";
}

// --- Safety Invariants ---

/** At most one branch may be promoted as the winner. */
export function invAtMostOnePromoted(): boolean {
  const actual = (b1 === "promoted" ? 1 : 0) + (b2 === "promoted" ? 1 : 0) + (b3 === "promoted" ? 1 : 0);
  return promotedCount <= 1 && actual === promotedCount;
}

/** Once decided, no branch remains running or un-reaped in scored state. */
export function invNoOrphanAfterDecided(): boolean {
  if (phase !== "decided") return true;
  const clean1 = b1 === "idle" || b1 === "promoted" || b1 === "killed";
  const clean2 = b2 === "idle" || b2 === "promoted" || b2 === "killed";
  const clean3 = b3 === "idle" || b3 === "promoted" || b3 === "killed";
  return clean1 && clean2 && clean3;
}

/** Every branch and the aggregate race stay strictly within micro-budget caps. */
export function invBranchMicroBudgetBounded(): boolean {
  return (
    b1Spent <= BRANCH_CAP &&
    b2Spent <= BRANCH_CAP &&
    b3Spent <= BRANCH_CAP &&
    totalSpent <= MAX_BRANCHES * BRANCH_CAP
  );
}
