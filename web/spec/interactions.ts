/**
 * Formal interaction model for Relay FE (web/src/app.ts) — unified end-state.
 *
 * Thread model:
 *   1 -> root in #byte-devops, bound agent = @flowkit
 *   2 -> root in #chatroom,    bound agent = @agy-dev
 *   0 -> none
 *
 * Invariants verified:
 *   - invHintAlwaysValid:        hintTarget always equals composerTarget().
 *   - invSendMatchesHint:        send() always delivers to hintTarget.
 *   - invNoDuplicateReplyBar:    replyTo is never redundant with focusRoot.
 *   - invNoCrossThreadReplyLeak: replyTo never points outside focusRoot.
 *   - invFocusedTaskVisible:     openTask(id) ensures the task is visible in activeRoom.
 *   - invNoDraftPollution:       setReply() / openTask() never mutate draft text.
 *
 * Run:
 *   npx tla spec/interactions.ts
 */

let activeRoom = "all";
let focusRoot = 0;      // 0 | 1 | 2
let replyTo = 0;        // 0 | 1 | 2 (sub-reply id; modeled as 11 for child of 1, 22 for child of 2)
let draftDirty = false; // true iff UI silently injected @mention into draft
let hintTarget = "#byte-devops";
let lastSentTo = "";
let lastAction = "init";

function threadRoomOf(rootId: number): string {
  if (rootId === 1) return "#byte-devops";
  if (rootId === 2) return "#chatroom";
  return "all";
}

function threadRootOfMsg(msgId: number): number {
  if (msgId === 1 || msgId === 11) return 1;
  if (msgId === 2 || msgId === 22) return 2;
  return 0;
}

function boundAgentOf(rootId: number): string {
  if (rootId === 1) return "@flowkit";
  if (rootId === 2) return "@agy-dev";
  return "";
}

function defaultTarget(): string {
  if (activeRoom !== "all") return activeRoom;
  return "#byte-devops";
}

function computeTarget(): string {
  const thRoot = focusRoot !== 0 ? focusRoot : threadRootOfMsg(replyTo);
  const ag = boundAgentOf(thRoot);
  if (ag !== "") return ag;
  if (activeRoom === "@flowkit" || activeRoom === "@agy-dev") return activeRoom;
  return defaultTarget();
}

function isVisibleInRoom(rootId: number, room: string): boolean {
  if (room === "all") return true;
  if (room === threadRoomOf(rootId)) return true;
  if (room === boundAgentOf(rootId)) return true;
  return false;
}

function resetFocus() {
  focusRoot = 0;
  replyTo = 0;
  hintTarget = computeTarget();
}

// --- Actions mirroring the unified web/src/app.ts ---

export function selectRoomChatroom() {
  activeRoom = "#chatroom";
  resetFocus();
  lastAction = "selectRoom(#chatroom)";
}

export function selectRoomByteDevops() {
  activeRoom = "#byte-devops";
  resetFocus();
  lastAction = "selectRoom(#byte-devops)";
}

export function selectRoomAll() {
  activeRoom = "all";
  resetFocus();
  lastAction = "selectRoom(all)";
}

export function openTask1() {
  if (!isVisibleInRoom(1, activeRoom)) activeRoom = "all";
  focusRoot = 1;
  replyTo = 0;
  hintTarget = computeTarget();
  lastAction = "openTask(1)";
}

export function openTask2() {
  if (!isVisibleInRoom(2, activeRoom)) activeRoom = "all";
  focusRoot = 2;
  replyTo = 0;
  hintTarget = computeTarget();
  lastAction = "openTask(2)";
}

export function unfocusTask() {
  if (focusRoot === 0) return;
  resetFocus();
  lastAction = "openTask(0)";
}

// Reply on root 1: focuses task 1 and hides redundant replyBar.
export function replyRoot1() {
  if (!isVisibleInRoom(1, activeRoom)) activeRoom = "all";
  focusRoot = 1;
  replyTo = 0;
  hintTarget = computeTarget();
  lastAction = "setReply(1)";
}

// Reply on child 22 (belongs to thread 2): focuses task 2 and shows child replyBar.
export function replyChild22() {
  if (!isVisibleInRoom(2, activeRoom)) activeRoom = "all";
  focusRoot = 2;
  replyTo = 22;
  hintTarget = computeTarget();
  lastAction = "setReply(22)";
}

export function clearReply() {
  replyTo = 0;
  hintTarget = computeTarget();
  lastAction = "clearReply()";
}

export function sendNoMention() {
  lastSentTo = computeTarget();
  replyTo = 0; // never re-open redundant replyBar after send
  hintTarget = computeTarget();
  lastAction = "sendNoMention()";
}

// --- Safety Invariants ---

export function invHintAlwaysValid(): boolean {
  return hintTarget === computeTarget();
}

export function invSendMatchesHint(): boolean {
  if (lastAction !== "sendNoMention()") return true;
  return lastSentTo === hintTarget;
}

export function invNoDuplicateReplyBar(): boolean {
  if (focusRoot !== 0 && replyTo === focusRoot) return false;
  return true;
}

export function invNoCrossThreadReplyLeak(): boolean {
  if (focusRoot !== 0 && replyTo !== 0) {
    return threadRootOfMsg(replyTo) === focusRoot;
  }
  return true;
}

export function invFocusedTaskVisible(): boolean {
  if (focusRoot === 0) return true;
  return isVisibleInRoom(focusRoot, activeRoom);
}

export function invNoDraftPollution(): boolean {
  return !draftDirty;
}
