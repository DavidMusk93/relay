/**
 * Formal interaction model for Relay FE (web/src/app.ts) verified with tla-ts.
 *
 * Thread model:
 *   1 -> root in #byte-devops, bound agent = @flowkit
 *   2 -> root in #chatroom,    bound agent = @agy-dev
 *   0 -> none
 *
 * Rooms:
 *   "all" | "#chatroom" | "#byte-devops" | "@flowkit" | "@agy-dev"
 *
 * Run:
 *   npx tla spec/interactions.ts
 */

let activeRoom = "#chatroom";
let focusRoot = 0;      // 0 | 1 | 2
let replyTo = 0;        // 0 | 1 | 2 (which thread the reply bar points to)
let hintTarget = "#chatroom";
let lastSentTo = "";
let lastSentThread = 0;
let lastAction = "init";

function boundAgentOf(rootId: number): string {
  if (rootId === 1) return "@flowkit";
  if (rootId === 2) return "@agy-dev";
  return "";
}

function defaultTarget(): string {
  if (activeRoom !== "all") return activeRoom;
  return "#byte-devops"; // groups[0]
}

function computeHint(): string {
  if (focusRoot !== 0) {
    const ag = boundAgentOf(focusRoot);
    return ag !== "" ? ag : defaultTarget();
  }
  return defaultTarget();
}

function resetFocus() {
  focusRoot = 0;
  replyTo = 0;
}

// --- Actions mirroring the FIXED web/src/app.ts ---

export function selectRoomChatroom() {
  activeRoom = "#chatroom";
  resetFocus();
  hintTarget = computeHint();
  lastAction = "selectRoom(#chatroom)";
}

export function selectRoomByteDevops() {
  activeRoom = "#byte-devops";
  resetFocus();
  hintTarget = computeHint();
  lastAction = "selectRoom(#byte-devops)";
}

export function selectRoomAll() {
  activeRoom = "all";
  resetFocus();
  hintTarget = computeHint();
  lastAction = "selectRoom(all)";
}

export function focusTask1() {
  focusRoot = 1;
  replyTo = 1;
  hintTarget = computeHint();
  lastAction = "focusTask(1)";
}

export function focusTask2() {
  focusRoot = 2;
  replyTo = 2;
  hintTarget = computeHint();
  lastAction = "focusTask(2)";
}

export function unfocusTask() {
  if (focusRoot === 0) return;
  resetFocus();
  hintTarget = computeHint();
  lastAction = "focusTask(0)";
}

// setReply on a message in thread 2 synchronizes focusRoot if needed so
// cross-thread reply leaks cannot happen.
export function setReply2() {
  replyTo = 2;
  if (focusRoot !== 0 && focusRoot !== 2) {
    focusRoot = 2;
    hintTarget = computeHint();
  }
  lastAction = "setReply(2)";
}

export function clearReply() {
  replyTo = 0;
  lastAction = "clearReply()";
}

// send() with no explicit @mention
export function sendNoMention() {
  const bound = focusRoot !== 0 ? boundAgentOf(focusRoot) : "";
  if (bound !== "") {
    lastSentTo = bound;
  } else if (activeRoom === "@flowkit" || activeRoom === "@agy-dev") {
    lastSentTo = activeRoom;
  } else {
    lastSentTo = defaultTarget();
  }
  lastSentThread = replyTo !== 0 ? replyTo : focusRoot;
  if (focusRoot !== 0) {
    replyTo = focusRoot;
  } else {
    replyTo = 0;
  }
  lastAction = "sendNoMention()";
}

// --- Safety Invariants ---

export function invHintSyncedWhenUnfocused(): boolean {
  if (focusRoot === 0) {
    return hintTarget === defaultTarget();
  }
  return true;
}

export function invSendMatchesHint(): boolean {
  if (lastAction !== "sendNoMention()") return true;
  return lastSentTo === hintTarget;
}

export function invNoCrossThreadReplyLeak(): boolean {
  if (focusRoot !== 0 && replyTo !== 0) {
    return replyTo === focusRoot;
  }
  return true;
}

export function invNoStaleReplyAfterUnfocus(): boolean {
  if (lastAction === "focusTask(0)") {
    return replyTo === 0;
  }
  return true;
}

export function invHintAlwaysValid(): boolean {
  return hintTarget === computeHint();
}
