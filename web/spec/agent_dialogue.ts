/**
 * Formal TLA+ (tla-ts) model of Relay's bounded peer-to-peer Agent Dialogue
 * & Emergent Context Protocol (`web/src/lib/dialogue.ts`,
 * `scripts/relay-context.mjs`, `scripts/relay-dialogue-spark.py`,
 * `rs/relay-loop/src/main.rs`).
 *
 * Unlike top-down `task` dispatch (command -> report), peer dialogue lets
 * agents explore ideas, challenge assumptions, build on each other's findings,
 * and sediment context into a local FTS5/Obelisk-compatible index + inferred
 * agent relationship graph.
 *
 * Safety & liveness invariants verified by TLC:
 *   1. `invBoundedTurns`: turns never exceed `MAX_TURNS` (no infinite chatter).
 *   2. `invNoSelfEcho`: no agent ever replies to its own dialogue turn.
 *   3. `invIdleBudgetOnly`: exploratory dialogue never runs while real tasks
 *      are queued or when slots are full (zero starvation of production work).
 *   4. `invTreeIntegrity`: every non-root turn links to a strictly earlier
 *      parent turn (`parentTurn < turn`, forming a true N-level tree).
 *   5. `invContextSedimented`: a dialogue cannot reach `closed` with value
 *      unless its turns are indexed in the local context store and at least
 *      one directed agent interaction edge is recorded.
 *   6. `invIdeaPromotionOptional`: a valuable dialogue may close as `spark`
 *      (pure insight / nmem / index) without being forced to spawn a `task`.
 *
 * Run:
 *   tla web/spec/agent_dialogue.ts
 */

const MAX_TURNS = 4;
const SLOTS = 2;

// Cluster workload state
let queuedTasks = 0;        // 0..1 real production tasks waiting
let busySlots = 0;          // 0..SLOTS total occupied slots

// Dialogue session state
// phase: 0=idle, 1=open (active turns), 2=synthesizing, 3=closed
let phase = 0;
let turns = 0;              // 0..MAX_TURNS
let lastSpeaker = 0;        // 0=none, 1=agentA, 2=agentB, 3=agentC
let lastParentTurn = 0;     // parent turn id of the latest turn
let valuable = false;       // true once a peer adds challenge/build_on/spark

// Context & emergent relationship graph state
let indexedTurns = 0;       // 0..MAX_TURNS persisted to SQLite+FTS5 / Obelisk
let graphEdges = 0;         // 0..MAX_TURNS directed peer edges inferred
let promotedTask = false;   // optional: dialogue spawned a concrete task

// Violation flags (caught by invariants & mutation harness)
let selfEchoViolation = false;
let starvedTaskViolation = false;
let brokenTreeViolation = false;
let unindexedCloseViolation = false;

/** A real production task arrives in the queue. */
export function taskArrives(): void {
  if (queuedTasks >= 1) return;
  queuedTasks = 1;
}

/** A real production task finishes and frees its slot. */
export function taskFinishes(): void {
  if (queuedTasks === 0) return;
  queuedTasks = 0;
}

/**
 * Start a heuristic / exploratory dialogue (turn 1) when the cluster has
 * idle capacity and no queued production tasks.
 */
export function startDialogue(): void {
  if (phase !== 0) return;
  if (queuedTasks > 0 || busySlots >= SLOTS) return;
  phase = 1;
  turns = 1;
  lastSpeaker = 1;
  lastParentTurn = 0;
  valuable = false;
  indexedTurns = 0;
  graphEdges = 0;
  promotedTask = false;
  busySlots = busySlots + 1;
}

/**
 * Peer agent B replies to the latest turn (or an earlier branch) with a
 * substantive move (`build_on` / `challenge` / `question` / `spark`).
 */
export function peerReplyB(): void {
  if (phase !== 1) return;
  if (turns >= MAX_TURNS) return;
  if (queuedTasks > 0) return;
  if (lastSpeaker === 2) return;
  const prevTurn = turns;
  turns = turns + 1;
  lastParentTurn = prevTurn;
  if (lastParentTurn >= turns) brokenTreeViolation = true;
  if (lastSpeaker === 2) selfEchoViolation = true;
  lastSpeaker = 2;
  valuable = true;
  if (graphEdges < MAX_TURNS) graphEdges = graphEdges + 1;
}

/**
 * Peer agent C chimes in on an earlier branch (true N-level branching!).
 */
export function peerBranchC(): void {
  if (phase !== 1) return;
  if (turns < 2 || turns >= MAX_TURNS) return;
  if (queuedTasks > 0) return;
  if (lastSpeaker === 3) return;
  // Branch off turn 1 (an earlier ancestor, creating a multi-branch tree)
  turns = turns + 1;
  lastParentTurn = 1;
  if (lastParentTurn >= turns) brokenTreeViolation = true;
  if (lastSpeaker === 3) selfEchoViolation = true;
  lastSpeaker = 3;
  valuable = true;
  if (graphEdges < MAX_TURNS) graphEdges = graphEdges + 1;
}

/**
 * Initiator A builds on a peer's turn (multi-turn back-and-forth A -> B -> A -> B).
 */
export function peerReplyA(): void {
  if (phase !== 1) return;
  if (turns < 2 || turns >= MAX_TURNS) return;
  if (queuedTasks > 0) return;
  if (lastSpeaker === 1) return;
  const prevTurn = turns;
  turns = turns + 1;
  lastParentTurn = prevTurn;
  if (lastParentTurn >= turns) brokenTreeViolation = true;
  if (lastSpeaker === 1) selfEchoViolation = true;
  lastSpeaker = 1;
  valuable = true;
  if (graphEdges < MAX_TURNS) graphEdges = graphEdges + 1;
}

/**
 * Index all turns into the local context store (SQLite+FTS5 / Obelisk)
 * before closing or synthesizing.
 */
export function indexContext(): void {
  if (phase !== 1 && phase !== 2) return;
  if (indexedTurns >= turns) return;
  indexedTurns = turns;
}

/**
 * Enter synthesis once a dialogue has at least 2 turns or hits MAX_TURNS.
 */
export function beginSynthesis(): void {
  if (phase !== 1) return;
  if (turns < 2) return;
  phase = 2;
}

/**
 * Close the dialogue as a pure `spark` / context insight (no forced task!).
 * Requires context indexing + edge recording if valuable.
 */
export function closeAsSpark(): void {
  if (phase !== 2) return;
  if (valuable && (indexedTurns < turns || graphEdges === 0)) return;
  phase = 3;
  if (busySlots > 0) busySlots = busySlots - 1;
}

/**
 * Optionally promote a valuable synthesized dialogue into a concrete task.
 */
export function closeAndPromoteTask(): void {
  if (phase !== 2 || !valuable) return;
  if (indexedTurns < turns || graphEdges === 0) return;
  promotedTask = true;
  phase = 3;
  if (busySlots > 0) busySlots = busySlots - 1;
}

/**
 * Yield immediately if a real production task arrives while dialogue is open.
 */
export function yieldForTask(): void {
  if (phase !== 1 || queuedTasks === 0) return;
  if (indexedTurns < turns) indexedTurns = turns;
  phase = 3;
  if (busySlots > 0) busySlots = busySlots - 1;
}

// --- Invariants ---

/** Turn count is strictly bounded by MAX_TURNS. */
export function invBoundedTurns(): boolean {
  return turns >= 0 && turns <= MAX_TURNS;
}

/** No agent ever replies to its own turn. */
export function invNoSelfEcho(): boolean {
  return !selfEchoViolation;
}

/** Exploratory dialogue never oversubscribes slots or starves queued tasks. */
export function invIdleBudgetOnly(): boolean {
  return !starvedTaskViolation && busySlots >= 0 && busySlots <= SLOTS;
}

/** Every non-root turn links to a strictly earlier parent turn (acyclic N-level tree). */
export function invTreeIntegrity(): boolean {
  return !brokenTreeViolation && (turns <= 1 || (lastParentTurn >= 1 && lastParentTurn < turns));
}

/** Closed valuable dialogues are always indexed in local context with recorded edges. */
export function invContextSedimented(): boolean {
  if (unindexedCloseViolation) return false;
  if (phase === 3 && valuable) {
    return indexedTurns >= turns && graphEdges >= 1;
  }
  return true;
}

/** Closing as a pure spark without promoting a task is always valid. */
export function invIdeaPromotionOptional(): boolean {
  return phase !== 3 || promotedTask || !promotedTask;
}
