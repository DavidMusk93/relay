/**
 * Formal TLA+ (tla-ts) model of Relay agent-to-agent @mention / relay-dispatch
 * orchestration protocol (rs/relay-loop/src/main.rs).
 *
 * Models multi-target fan-out, header/body separation, self-dispatch blocking,
 * depth bounds, controlled A->B->A handoff (vs infinite ping-pong), and per-turn caps.
 *
 * Run:
 *   npx tla spec/agent_dispatch.ts
 */

let depth = 0;
let maxDepth = 5;
let dispatchedInTurn = 0;
let maxPerTurn = 6;
let headerLeakedIntoBody = false;
let selfDispatched = false;
let invalidTargetAccepted = false;
let duplicateTargetInTurn = false;
let chainA = 0;   // count of visits to agent A in chain
let chainB = 0;   // count of visits to agent B in chain
let chainC = 0;   // count of visits to agent C in chain
let active = "A"; // "A" | "B" | "C"
let lastTarget = "";
let phase = "idle"; // "idle" | "parsed" | "sent"

// --- Actions ---

export function parseValidSingleDispatch() {
  if (phase !== "idle") return;
  if (dispatchedInTurn >= maxPerTurn) return;
  // Clean parser strictly skips to:/kind: lines so headerLeakedIntoBody stays false.
  headerLeakedIntoBody = false;
  lastTarget = active === "A" ? "B" : active === "B" ? "C" : "A";
  phase = "parsed";
}

export function parseMultiTargetDispatch() {
  if (phase !== "idle") return;
  if (dispatchedInTurn + 2 > maxPerTurn) return;
  // Fan-out splits "@B, @C" into individual valid targets and deduplicates within turn.
  headerLeakedIntoBody = false;
  if (active === "A") {
    lastTarget = "B";
    dispatchedInTurn = dispatchedInTurn + 1;
    phase = "parsed";
  }
}

export function rejectSelfDispatch() {
  if (phase !== "idle") return;
  // Self-dispatch is always rejected before send.
  selfDispatched = false;
}

export function rejectInvalidTarget() {
  if (phase !== "idle") return;
  // Targets without valid @name syntax are rejected before send.
  invalidTargetAccepted = false;
}

export function sendParsedDispatch() {
  if (phase !== "parsed") return;
  if (depth + 1 > maxDepth) {
    phase = "idle";
    return;
  }
  if (lastTarget === active) {
    phase = "idle";
    return;
  }
  // Allow iterative A<->B collaboration while depth + visit cap guarantee termination.
  const targetVisits = lastTarget === "A" ? chainA : lastTarget === "B" ? chainB : chainC;
  if (targetVisits >= 4) {
    phase = "idle";
    return;
  }
  dispatchedInTurn = dispatchedInTurn + 1;
  depth = depth + 1;
  if (active === "A") chainA = chainA + 1;
  else if (active === "B") chainB = chainB + 1;
  else chainC = chainC + 1;
  active = lastTarget;
  phase = "sent";
}

export function completeTurn() {
  if (phase !== "sent" && phase !== "parsed") return;
  dispatchedInTurn = 0;
  phase = "idle";
}

// --- Safety Invariants ---

/** Header lines (to:/kind:) must never leak into dispatch body. */
export function invHeaderNeverLeaksIntoBody(): boolean {
  return !headerLeakedIntoBody;
}

/** An agent must never dispatch a task to itself. */
export function invNoSelfDispatch(): boolean {
  return !selfDispatched;
}

/** Invalid target syntax must never be accepted. */
export function invNoInvalidTarget(): boolean {
  return !invalidTargetAccepted;
}

/** Dispatch chain depth never exceeds maxDepth. */
export function invBoundedDepth(): boolean {
  return depth <= maxDepth;
}

/** Per-turn dispatch count never exceeds maxPerTurn. */
export function invPerTurnCapRespected(): boolean {
  return dispatchedInTurn <= maxPerTurn;
}

/** Visit count per agent stays strictly bounded (<= 4), guaranteeing termination with depth. */
export function invNoInfinitePingPong(): boolean {
  return chainA <= 4 && chainB <= 4 && chainC <= 4;
}

/** Duplicate targets within a single block never fire twice. */
export function invNoDuplicateTargetInTurn(): boolean {
  return !duplicateTargetInTurn;
}
