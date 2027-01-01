/**
 * Formal TLA+ (tla-ts) model of Relay's Operator Clarity, Centralized
 * Approvals Queue, Contract-Item Todo Deduplication, and Session Context
 * Health (`web/src/lib/todo.ts`, `web/src/lib/operator-view.ts`,
 * `web/src/app.ts`).
 *
 * Models the invariants that fix the operator-reported FE & runtime defects:
 *   1. `invNoDuplicateContractTodos`: multiple sub-task threads referencing
 *      the same open contract item (e.g. `deploy-and-3h-retest`) collapse onto
 *      a single canonical Todo card (`activeContractTodos <= 1`).
 *   2. `invApprovalsCentralized`: every pending `relay-approve` or
 *      `review_escalation` stays in the centralized Approvals queue until
 *      explicitly decided (`openApprovals === approvalsInQueue`).
 *   3. `invNoSilentLossOnBlockedPush`: when OS desktop notifications are
 *      blocked, completions and approvals still surface in-app (`inAppBadge >= 1`)
 *      instead of advancing the cursor silently.
 *   4. `invContextHealthBounded`: every active session maps deterministically
 *      to a valid health tier (`0=none, 1=healthy, 2=warm, 3=heavy, 4=cold`).
 *   5. `invNoSilentApprovalResolution`: a pending approval clears only on an
 *      explicit matching human decision — never from a normal operator comment
 *      in the same root, an ambiguous direct-reply comment, a truncated-parent
 *      legacy decision, or a substring match against a sibling item name.
 *
 * Scope note: this model abstracts decisions to provenance booleans and
 * overlapping item labels (`seed` vs `seed-swap`). Exact item matching,
 * duplicate-label block discrimination, tag/blocker parsing, and parenthetical
 * prose rejection are enforced at the parser level by
 * `web/test/operator-view.test.mjs`.
 *
 * Run:
 *   tla web/spec/operator_clarity_approvals.ts
 */

// Contract-item Todo deduplication state (single logical contract item seen across 2 threads)
let threadAOpenContract = false;
let threadBOpenContract = false;
let activeContractTodos = 0;     // MUST stay <= 1 via contract-item dedup

// Centralized Approvals Queue state
let openApprovals = 0;           // 0..2 pending relay-approve / review_escalation items
let approvalsInQueue = 0;        // 0..2 surfaced in centralized Approvals list

// Push delivery & in-app visibility
let osPushBlocked = true;        // true when browser permission != granted or alertsOff
let completionsArrived = 0;      // 0..2
let inAppVisibleCount = 0;       // 0..4 (approvals + in-app completion alerts)

// Session context health state
// healthTier: 0=none, 1=healthy, 2=warm, 3=heavy, 4=cold
let sessionTurns = 0;            // 0..30
let healthTier = 0;

/** Thread A emits an open contract item (e.g. deploy-and-3h-retest). */
export function emitContractThreadA(): void {
  if (threadAOpenContract) return;
  threadAOpenContract = true;
  if (!threadBOpenContract) {
    activeContractTodos = activeContractTodos + 1;
  }
}

/** Thread B emits the SAME open contract item; dedup MUST NOT mint a 2nd Todo. */
export function emitContractThreadB(): void {
  if (threadBOpenContract) return;
  threadBOpenContract = true;
  if (!threadAOpenContract) {
    activeContractTodos = activeContractTodos + 1;
  }
}

/** Contract item closes across both threads. */
export function closeContractItem(): void {
  if (!threadAOpenContract && !threadBOpenContract) return;
  threadAOpenContract = false;
  threadBOpenContract = false;
  activeContractTodos = 0;
}

/** Agent emits a relay-approve or review_escalation requiring human decision. */
export function emitApprovalRequest(): void {
  if (approvalsRequested || openApprovals >= 2) return;
  openApprovals = openApprovals + 1;
  approvalsInQueue = approvalsInQueue + 1;
  inAppVisibleCount = inAppVisibleCount + 1;
}

/** Operator approves or rejects an item directly from the centralized Approvals list. */
export function decideApproval(): void {
  if (openApprovals === 0) return;
  openApprovals = openApprovals - 1;
  if (approvalsInQueue > 0) approvalsInQueue = approvalsInQueue - 1;
  if (inAppVisibleCount > 0) inAppVisibleCount = inAppVisibleCount - 1;
  if (approvalsRequested) {
    if (approvalSeedState === 0) {
      approvalSeedState = 1;
      seedDecidedExact = true;
    } else if (approvalSeedSwapState === 0) {
      approvalSeedSwapState = 1;
      swapDecidedExact = true;
    }
  }
}

/** A task completion event arrives while OS push is blocked; must surface in-app. */
export function completionArrivesBlocked(): void {
  if (!osPushBlocked || completionsArrived >= 2) return;
  completionsArrived = completionsArrived + 1;
  inAppVisibleCount = inAppVisibleCount + 1;
}

/** Operator toggles OS push permission on/off. */
export function toggleOsPush(): void {
  osPushBlocked = !osPushBlocked;
}

/** Session advances turns and updates its deterministic health tier. */
export function advanceSessionHealth(): void {
  if (sessionTurns >= 25) return;
  sessionTurns = sessionTurns + 5;
  if (sessionTurns <= 5) healthTier = 1;       // healthy
  else if (sessionTurns <= 15) healthTier = 2; // warm
  else healthTier = 3;                         // heavy
}

/** Session resets cleanly to cold/fresh context. */
export function resetSessionCold(): void {
  if (sessionTurns === 0) return;
  sessionTurns = 0;
  healthTier = 4; // cold / fresh reset
}

// Approval resolution soundness state: two pending approvals in one root with
// overlapping item names ("seed" and "seed-swap"), mirroring the root-wide
// auto-resolution and substring-matching defects. Per-approval state:
//   0 = pending, 1 = closed; closure is valid only when its exact-decision
//   provenance flag (seedDecidedExact / swapDecidedExact) is set by an
//   explicit matching decision, never by a comment/ambiguous/legacy path.
let approvalsRequested = false;
let approvalSeedState = 0;
let approvalSeedSwapState = 0;
let seedDecidedExact = false;
let swapDecidedExact = false;
let operatorCommentPosted = false;
let directReplyCommentPosted = false;
let truncatedParentDecisionPosted = false;

/** Agent requests two approvals with overlapping item names in one root. */
export function requestOverlappingApprovals(): void {
  if (approvalsRequested || openApprovals > 0) return;
  approvalsRequested = true;
  approvalSeedState = 0;
  approvalSeedSwapState = 0;
  seedDecidedExact = false;
  swapDecidedExact = false;
  openApprovals = openApprovals + 2;
  approvalsInQueue = approvalsInQueue + 2;
  inAppVisibleCount = inAppVisibleCount + 2;
}

/** Operator posts a normal comment in the same root; must not clear any gate. */
export function postOperatorComment(): void {
  if (!approvalsRequested || operatorCommentPosted) return;
  operatorCommentPosted = true;
}

/**
 * Operator posts a non-decision direct reply containing approve/reject prose
 * (question, future/conditional, or directive mention); must not clear gates.
 */
export function postDirectReplyComment(): void {
  if (!approvalsRequested || directReplyCommentPosted) return;
  directReplyCommentPosted = true;
}

/**
 * Operator posts a legacy root-level decision when two sibling approvals share
 * an item name under a truncated parent; ambiguity must clear neither gate.
 */
export function postTruncatedParentLegacyDecision(): void {
  if (!approvalsRequested || truncatedParentDecisionPosted) return;
  truncatedParentDecisionPosted = true;
}

/** Explicit decision for item "seed" must clear only "seed", not "seed-swap". */
export function decideSeedExact(): void {
  if (!approvalsRequested || approvalSeedState !== 0) return;
  approvalSeedState = 1;
  seedDecidedExact = true;
  if (openApprovals > 0) openApprovals = openApprovals - 1;
  if (approvalsInQueue > 0) approvalsInQueue = approvalsInQueue - 1;
  if (inAppVisibleCount > 0) inAppVisibleCount = inAppVisibleCount - 1;
}

/** Explicit decision for item "seed-swap". */
export function decideSeedSwapExact(): void {
  if (!approvalsRequested || approvalSeedSwapState !== 0) return;
  approvalSeedSwapState = 1;
  swapDecidedExact = true;
  if (openApprovals > 0) openApprovals = openApprovals - 1;
  if (approvalsInQueue > 0) approvalsInQueue = approvalsInQueue - 1;
  if (inAppVisibleCount > 0) inAppVisibleCount = inAppVisibleCount - 1;
}

/** Explicit matching direct reply for "seed" must clear only "seed". */
export function decideSeedByDirectReplyExact(): void {
  if (!approvalsRequested || approvalSeedState !== 0) return;
  approvalSeedState = 1;
  seedDecidedExact = true;
  if (openApprovals > 0) openApprovals = openApprovals - 1;
  if (approvalsInQueue > 0) approvalsInQueue = approvalsInQueue - 1;
  if (inAppVisibleCount > 0) inAppVisibleCount = inAppVisibleCount - 1;
}

// --- Invariants ---

/** Duplicate open contract items across sub-task threads never mint >1 Todo. */
export function invNoDuplicateContractTodos(): boolean {
  return activeContractTodos >= 0 && activeContractTodos <= 1;
}

/** Every open approval is surfaced in the centralized Approvals queue. */
export function invApprovalsCentralized(): boolean {
  return approvalsInQueue === openApprovals;
}

/** Blocked OS pushes never silently drop completions or approvals from in-app view. */
export function invNoSilentLossOnBlockedPush(): boolean {
  if (openApprovals > 0 || (osPushBlocked && completionsArrived > 0)) {
    return inAppVisibleCount >= 1;
  }
  return true;
}

/** Session context health tier is always well-defined. */
export function invContextHealthBounded(): boolean {
  if (sessionTurns === 0) return healthTier === 0 || healthTier === 4;
  return healthTier >= 1 && healthTier <= 3;
}

/** Every requested approval is pending (0) or closed only by an explicit matching decision (1). */
export function invNoSilentApprovalResolution(): boolean {
  if (!approvalsRequested) return true;
  if (approvalSeedState === 1 && !seedDecidedExact) return false;
  if (approvalSeedSwapState === 1 && !swapDecidedExact) return false;
  return (approvalSeedState === 0 || approvalSeedState === 1)
    && (approvalSeedSwapState === 0 || approvalSeedSwapState === 1);
}

/** Queue counters match the number of explicitly decided overlapping approvals. */
export function invPendingApprovalStatesQueued(): boolean {
  if (!approvalsRequested) return true;
  const decided = (seedDecidedExact ? 1 : 0) + (swapDecidedExact ? 1 : 0);
  return openApprovals === 2 - decided && approvalsInQueue === 2 - decided;
}
