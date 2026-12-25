/**
 * Formal TLA+ (tla-ts) model of Relay's attention gate (L0 / L1 / L2).
 *
 * Contract under test:
 *   - L0 events (duplicate heartbeats, silent bounce-back, gate retry) never
 *     create unread items and never raise an L2 interruption;
 *   - L1 events (new progress, briefs) update the stream but do not interrupt;
 *   - L2 interruptions are reserved for human-relevant events only: a passing
 *     deliverable, a decision request, or an SLA escalation;
 *   - at most 3 L2 items are visible at once (a fourth saturates);
 *   - unread items never outnumber meaningful events.
 *
 * State is deliberately small and bounded so TLC terminates quickly; this is
 * a protocol model, not a counter stress test.
 *
 * Run:
 *   tla spec/attention.ts
 */

const MAX_L2 = 3;
const MAX_MEANINGFUL = 5;
const MAX_HUMAN_NEEDS = 6;

let lastLevel = "none";   // "none" | "L0" | "L1" | "L2"
let unread = 0;           // meaningful unread items, <= MAX_MEANINGFUL
let meaningful = 0;       // cumulative L1/L2 events, <= MAX_MEANINGFUL
let humanNeeds = 0;       // cumulative human-relevant events, <= MAX_HUMAN_NEEDS
let l2Visible = 0;        // currently visible L2 items, 0..MAX_L2
let interrupts = 0;       // L2 interruptions actually delivered, <= MAX_HUMAN_NEEDS

function raiseL2() {
  if (meaningful >= MAX_MEANINGFUL) return;
  if (humanNeeds >= MAX_HUMAN_NEEDS) return;
  humanNeeds = humanNeeds + 1;
  meaningful = meaningful + 1;
  unread = unread + 1;
  if (l2Visible < MAX_L2) {
    l2Visible = l2Visible + 1;
    interrupts = interrupts + 1;
  }
}

export function heartbeatDuplicate() {
  // L0: a superseded progress tail is not news.
  lastLevel = "L0";
}

export function silentBounce() {
  // L0: failed review returns to the executor without troubling the human.
  lastLevel = "L0";
}

export function gateRetry() {
  // L0: deterministic machine-gate retry.
  lastLevel = "L0";
}

export function progressUpdate() {
  // L1: visible in the task card / desktop stream, never an interruption.
  if (meaningful >= MAX_MEANINGFUL) return;
  lastLevel = "L1";
  meaningful = meaningful + 1;
  unread = unread + 1;
}

export function deliverablePassed() {
  lastLevel = "L2";
  raiseL2();
}

export function decisionRequested() {
  lastLevel = "L2";
  raiseL2();
}

export function slaEscalated() {
  lastLevel = "L2";
  raiseL2();
}

export function dismissL2() {
  if (l2Visible === 0) return;
  l2Visible = l2Visible - 1;
}

// --- Safety Invariants ---

export function invVisibleL2Bounded(): boolean {
  return l2Visible <= MAX_L2;
}

export function invL2OnlyFromHumanNeed(): boolean {
  return l2Visible <= humanNeeds;
}

export function invInterruptsOnlyFromHumanNeed(): boolean {
  return interrupts <= humanNeeds;
}

export function invUnreadOnlyFromMeaningful(): boolean {
  return unread <= meaningful;
}

export function invMeaningfulBounded(): boolean {
  return meaningful <= MAX_MEANINGFUL && humanNeeds <= MAX_HUMAN_NEEDS;
}
