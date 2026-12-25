/**
 * Formal TLA+ (tla-ts) model of Relay's role-scoped dispatch policy
 * (rs/relay-loop/src/main.rs: check_dispatch, role_cannot_dispatch).
 *
 * Current live design keeps depth-5 executor delegation (fan-out / callback /
 * L1-L2 escalation) and locks the two special roles in code:
 *   - `executor` (default): delegates tasks up to max_dispatch_depth (5) and
 *     may invite the dedicated reviewer one escalation hop deeper (cap 6);
 *   - `reviewer` (@opencode): never dispatches;
 *   - `self_iterator` (@opendesign): never dispatches.
 *
 * A hard global depth of 1 would break delegation callbacks and the fan-out
 * join barrier, so the one-layer idea is applied to the review topology
 * (role lock + reviewer never dispatches) rather than to every task hop.
 *
 * Counters are capped so TLC's state space stays finite and small.
 *
 * Run:
 *   tla spec/dispatch_depth.ts
 */

const MAX_DEPTH = 5;
const ESCALATION_CAP = MAX_DEPTH + 1;
const MAX_DISPATCH = 3;
const REVIEWER_MAY_DISPATCH = false;
const SELF_ITERATOR_MAY_DISPATCH = false;

let actor = "human";   // "human" | "executor" | "reviewer" | "selfiterator" | "peer"
let kind = "task";     // "task" | "review" | "self_iteration"
let depth = 0;         // 0..ESCALATION_CAP
let dispatches = 0;    // executor handoffs, <= MAX_DISPATCH
let reviewerDispatches = 0;
let selfIteratorDispatches = 0;

export function postExecutorRoot() {
  if (actor !== "human") return;
  actor = "executor";
  kind = "task";
  depth = 0;
}

export function postReviewerRoot() {
  if (actor !== "human") return;
  actor = "reviewer";
  kind = "review";
  depth = 0;
}

export function postSelfIteratorRoot() {
  if (actor !== "human") return;
  actor = "selfiterator";
  kind = "self_iteration";
  depth = 0;
}

export function executorDelegate() {
  if (actor !== "executor" || kind !== "task") return;
  if (depth >= MAX_DEPTH) return;
  if (dispatches >= MAX_DISPATCH) return;
  actor = "peer";
  kind = "task";
  depth = depth + 1;
  dispatches = dispatches + 1;
}

export function executorDispatchReview() {
  if (actor !== "executor" || kind !== "task") return;
  if (depth >= ESCALATION_CAP) return;
  if (dispatches >= MAX_DISPATCH) return;
  actor = "reviewer";
  kind = "review";
  depth = depth + 1;
  dispatches = dispatches + 1;
}

// The dedicated reviewer only returns a verdict; a dispatch attempt is a no-op
// (flipping the policy constant trips invReviewerNeverDispatches).
export function reviewerDispatch() {
  if (actor !== "reviewer") return;
  if (!REVIEWER_MAY_DISPATCH) return;
  if (depth >= ESCALATION_CAP) return;
  actor = "peer";
  kind = "task";
  depth = depth + 1;
  reviewerDispatches = reviewerDispatches + 1;
}

// @opendesign self-iterates inside its own turns; it never dispatches.
export function selfIteratorDispatch() {
  if (actor !== "selfiterator") return;
  if (!SELF_ITERATOR_MAY_DISPATCH) return;
  if (depth >= ESCALATION_CAP) return;
  actor = "peer";
  kind = "task";
  depth = depth + 1;
  selfIteratorDispatches = selfIteratorDispatches + 1;
}

export function finishTurn() {
  if (actor === "human") return;
  actor = "human";
  kind = "task";
  depth = 0;
}

// --- Safety Invariants ---

export function invDepthNeverExceedsEscalationCap(): boolean {
  return depth <= ESCALATION_CAP;
}

export function invDelegationStaysWithinMaxDepth(): boolean {
  if (kind === "task") return depth <= MAX_DEPTH;
  return true;
}

export function invReviewerNeverDispatches(): boolean {
  return reviewerDispatches === 0;
}

export function invSelfIteratorNeverDispatches(): boolean {
  return selfIteratorDispatches === 0;
}

export function invHumanAlwaysAtRoot(): boolean {
  if (actor === "human") return depth === 0;
  return true;
}

export function invSelfIteratorRootAtZero(): boolean {
  if (kind === "self_iteration") return depth === 0;
  return true;
}
