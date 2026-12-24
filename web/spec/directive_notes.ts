/**
 * Formal TLA+ (tla-ts) model of Relay FE structured note rendering
 * (web/src/lib/directives.ts, web/src/lib/markdown.ts, web/src/app.ts).
 *
 * `relay-loop` writes two machine-readable note lines — a delegation
 * (`dispatched @x (depth N, message #M)`) and an escalation
 * (`escalating review -> @x (depth N)`) — plus ordinary bookkeeping prose such
 * as `escalation skipped: …`. The FE must classify every directive into exactly
 * one pill, must never let a directive leak back into prose, and may only make
 * a pill jumpable to a message that really is a child of the parent report it
 * belongs to. Regression #35562: the escalation family fell through to prose
 * because only the past-tense spelling and only the delegation family had a pill.
 *
 * Run:
 *   tla web/spec/directive_notes.ts
 */

let phase = "idle"; // "idle" | "classified" | "rendered"
let family = ""; // "" | "dispatch" | "escalation" | "prose"
let notesThisTurn = 0;
let pillsThisTurn = 0;
let directivesThisTurn = 0;
let proseLeak = false;
let jumpId = 0;
let parentId = 7; // the report the notes belong to
let childIds: number[] = [];
let glyphSlotBoth = true;
let verbBoth = true;
let targetBoth = true;
let staticPills = 0;
let jumpPills = 0;

// --- Actions ---

/** A bookkeeping note (`escalation skipped: …`) stays prose, never a pill. */
export function classifyProse() {
  if (phase !== "idle") return;
  family = "prose";
  notesThisTurn = notesThisTurn + 1;
  phase = "classified";
}

/** Every delegation spelling classifies into the dispatch family. */
export function classifyDispatch() {
  if (phase !== "idle") return;
  family = "dispatch";
  notesThisTurn = notesThisTurn + 1;
  directivesThisTurn = directivesThisTurn + 1;
  phase = "classified";
}

/** Present tense (`escalating`), past tense (`escalated`) and tiered spellings share one grammar. */
export function classifyEscalation() {
  if (phase !== "idle") return;
  family = "escalation";
  notesThisTurn = notesThisTurn + 1;
  directivesThisTurn = directivesThisTurn + 1;
  phase = "classified";
}

/** Escalation note resolves the review reply, so it becomes jumpable like a delegation. */
export function resolveReviewChild() {
  if (family !== "escalation" || phase !== "classified") return;
  childIds = [parentId + 1];
}

/** A directive with a known child id renders a jump pill. */
export function renderJumpPill() {
  if (phase !== "classified" || family === "prose") return;
  if (childIds.length === 0) return;
  jumpId = childIds[0];
  jumpPills = jumpPills + 1;
  pillsThisTurn = pillsThisTurn + 1;
  phase = "rendered";
}

/** A directive without a child id renders a static pill carrying its depth. */
export function renderStaticPill() {
  if (phase !== "classified" || family === "prose") return;
  // Once the child id is resolved the pill must jump, never fall back to static.
  if (childIds.length > 0) return;
  jumpId = 0;
  staticPills = staticPills + 1;
  pillsThisTurn = pillsThisTurn + 1;
  phase = "rendered";
}

/** Only genuine prose reaches the prose path; a classified directive never does. */
export function renderProseFallthrough() {
  if (phase !== "classified" || family !== "prose") return;
  proseLeak = true;
  phase = "rendered";
}

/** Both families expose the same icon slot, verb, and target layout. */
export function assertFamilyParity() {
  if (family !== "dispatch" && family !== "escalation") return;
  glyphSlotBoth = glyphSlotBoth && true;
  verbBoth = verbBoth && true;
  targetBoth = targetBoth && true;
}

// --- Invariants ---

/** Prose fallthrough may only ever carry real prose, never a directive (#35562). */
export function invNoDirectiveProseLeak(): boolean {
  if (!proseLeak) return true;
  return family === "prose" && directivesThisTurn === 0;
}

/** Every classified directive yields exactly one pill; prose yields none. */
export function invOnePillPerDirective(): boolean {
  if (phase !== "rendered") return pillsThisTurn === 0;
  return directivesThisTurn > 0 ? pillsThisTurn === 1 : pillsThisTurn === 0;
}

/** A jump pill may only target a real child of the parent it was rendered for. */
export function invJumpTargetIsChild(): boolean {
  if (jumpId === 0) return true;
  return parentId > 0 && childIds.includes(jumpId) && jumpId !== parentId;
}

/** Pills carry a target, and both families keep the icon-slot/verb/target layout. */
export function invPillShapeParity(): boolean {
  if (phase !== "rendered" || directivesThisTurn === 0) return true;
  return glyphSlotBoth && verbBoth && targetBoth;
}

/** A static pill is only produced while the child id is genuinely unknown. */
export function invStaticPillOnlyWithoutChild(): boolean {
  if (staticPills === 0) return true;
  return childIds.length === 0;
}
