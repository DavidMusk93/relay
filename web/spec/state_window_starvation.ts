/**
 * Formal TLA+ (tla-ts) model of `/v1/state` window admission under historical
 * failure accumulation (`src/mailbox/mailbox.c` `state_select_window`).
 *
 * Models the exact starvation bug observed on production (#111532 / #112153):
 *   When terminal historical failures (`status: error|timeout|stopped`) and
 *   `review_escalation` messages were placed in Class 0 ahead of Class 1
 *   (`lead` tasks and `status: ok` reports), old failures from days/weeks ago
 *   filled the 256 KiB budget and starved EVERY recent `lead` task and `ok`
 *   report out of `/v1/state`.
 *
 * By-design fix:
 *   - Class 0: ONLY genuinely live active work (`queued`/`running` task or
 *     review for an open non-human agent). Ancient `@lead` queued msgs and
 *     closed-agent reviews are NOT pinned in Class 0.
 *   - Class 1: ALL operator-facing signal (recent `lead` tasks, `ok` reports,
 *     failure reports, `review_escalation`) together in strict newest-first
 *     order, so an old failure can NEVER evict a newer task or `ok` report.
 *   - Class 2: Internal noise (L1 review, todo-scheduler, relay-wait,
 *     shutdown) admitted only in leftover budget.
 *
 * Run:
 *   tla web/spec/state_window_starvation.ts
 */

const CAP = 3;

// Historical old events (arrived earlier, lower Raft id)
let oldFailures = 0;       // 0..3 old terminal failure/escalation messages
let oldClosedActive = 0;   // 0..1 ancient closed-agent running review / @lead msg

// Recent operator-facing events (arrived later, higher Raft id)
let liveActive = 0;        // 0..1 live running task on an open agent
let recentTask = 0;        // 0..1 recent completed lead task (#111532)
let recentOkReport = 0;    // 0..1 recent status:ok report (#112153)
let recentNoise = 0;       // 0..2 recent L1 review / scheduler noise

// Window admission result (recomputed deterministically from log state)
let winLiveActive = 0;
let winRecentTask = 0;
let winRecentOk = 0;
let winOldFailures = 0;
let winOldClosed = 0;
let winNoise = 0;

function recomputeWindow(): void {
  let rem = CAP;
  winLiveActive = 0;
  winRecentTask = 0;
  winRecentOk = 0;
  winOldFailures = 0;
  winOldClosed = 0;
  winNoise = 0;

  // Class 0: ONLY genuinely live active work for open non-human agents.
  if (liveActive === 1 && rem > 0) {
    winLiveActive = 1;
    rem = rem - 1;
  }

  // Class 1: ALL operator-facing signal strictly newest-first:
  // recent ok report -> recent lead task -> old failures -> old closed/human msgs.
  if (recentOkReport === 1 && rem > 0) {
    winRecentOk = 1;
    rem = rem - 1;
  }
  if (recentTask === 1 && rem > 0) {
    winRecentTask = 1;
    rem = rem - 1;
  }
  for (let i = 0; i < oldFailures && rem > 0; i++) {
    winOldFailures = winOldFailures + 1;
    rem = rem - 1;
  }
  if (oldClosedActive === 1 && rem > 0) {
    winOldClosed = 1;
    rem = rem - 1;
  }

  // Class 2: internal noise only in leftover room.
  for (let i = 0; i < recentNoise && rem > 0; i++) {
    winNoise = winNoise + 1;
    rem = rem - 1;
  }
}

export function addOldFailure(): void {
  if (oldFailures >= 3) return;
  oldFailures = oldFailures + 1;
  recomputeWindow();
}

export function addOldClosedActive(): void {
  if (oldClosedActive >= 1) return;
  oldClosedActive = 1;
  recomputeWindow();
}

export function addLiveActive(): void {
  if (liveActive >= 1) return;
  liveActive = 1;
  recomputeWindow();
}

export function addRecentTask(): void {
  if (recentTask >= 1) return;
  recentTask = 1;
  recomputeWindow();
}

export function addRecentOkReport(): void {
  if (recentOkReport >= 1) return;
  recentOkReport = 1;
  recomputeWindow();
}

export function addRecentNoise(): void {
  if (recentNoise >= 2) return;
  recentNoise = recentNoise + 1;
  recomputeWindow();
}

// --- Invariants ---

/** Window size never exceeds capacity. */
export function invWindowBounded(): boolean {
  return winLiveActive + winRecentTask + winRecentOk + winOldFailures + winOldClosed + winNoise <= CAP;
}

/** Live active work is always admitted. */
export function invLiveActiveAlwaysAdmitted(): boolean {
  return liveActive === 0 || winLiveActive === 1;
}

/** Recent lead task (#111532) is NEVER starved by old historical failures or noise. */
export function invRecentTaskNeverStarvedByOldFailures(): boolean {
  return recentTask === 0 || winRecentTask === 1;
}

/** Recent status:ok report (#112153) is NEVER starved by old historical failures or noise. */
export function invRecentOkReportNeverStarvedByOldFailures(): boolean {
  return recentOkReport === 0 || winRecentOk === 1;
}

/** Noise never displaces any Class 0 or Class 1 event. */
export function invNoiseNeverDisplacesSignal(): boolean {
  if (winNoise === 0) return true;
  return winLiveActive === liveActive
    && winRecentTask === recentTask
    && winRecentOk === recentOkReport
    && winOldFailures === oldFailures
    && winOldClosed === oldClosedActive;
}
