/**
 * Formal TLA+ (tla-ts) model of relay-loop session token budget & hard rotation
 * (rs/relay-loop/src/main.rs).
 *
 * Shift-left regression model for #10693, where trusting codex/traex native
 * auto-compaction bypassed max_session_tokens and allowed a 54 MB / 886K-token
 * session (t4135) to keep executing and trigger code=4070 rate-limit hangs.
 *
 * Run:
 *   npx tla spec/session_budget.ts
 */

let phase = "idle";         // "idle" | "checking" | "executing"
let runner = "codex";       // "codex" | "pi"
let tokens = 0;             // in 100k units (maxTokens = 4 => 400k)
let maxTokens = 4;
let turns = 0;
let maxTurns = 3;
let autoCompactFailed = false;
let rotated = false;

// --- Actions ---

export function switchRunnerToPi() {
  if (phase !== "idle") return;
  runner = "pi";
  tokens = 0;
  turns = 0;
  autoCompactFailed = false;
  rotated = false;
}

export function switchRunnerToCodex() {
  if (phase !== "idle") return;
  runner = "codex";
  tokens = 0;
  turns = 0;
  autoCompactFailed = false;
  rotated = false;
}

export function startTurnCheck() {
  if (phase !== "idle") return;
  phase = "checking";
}

export function checkAndDispatch() {
  if (phase !== "checking") return;
  const tokenOverflow = tokens >= maxTokens;
  const turnOverflow = turns >= maxTurns;
  if (tokenOverflow || turnOverflow) {
    if (runner === "pi") {
      // Pi supports /compact in-place; if compaction cannot keep below ceiling,
      // fall back to clean rotation.
      if (autoCompactFailed || tokenOverflow) {
        tokens = 0;
        turns = 0;
        rotated = true;
      }
    } else if (tokenOverflow) {
      // Even for auto-compacting runners (codex/traex), hard token overflow
      // MUST rotate cleanly to reset context below maxTokens.
      tokens = 0;
      turns = 0;
      rotated = true;
    }
  }
  phase = "executing";
}

export function completeTurnNormal() {
  if (phase !== "executing") return;
  turns = turns + 1;
  tokens = tokens + 1;
  autoCompactFailed = false;
  phase = "idle";
}

export function completeTurnNativeCompactFailed() {
  if (phase !== "executing") return;
  turns = turns + 1;
  // Models traex/codex failing to auto-compact and ballooning past ceiling.
  tokens = maxTokens + 1;
  autoCompactFailed = true;
  phase = "idle";
}

// --- Safety Invariants ---

/** No turn may execute on a session whose prior input size >= maxTokens. */
export function invNoRunOverTokenCeiling(): boolean {
  if (phase === "executing") {
    return tokens < maxTokens;
  }
  return true;
}

/** Rotation always resets both token count and turn count. */
export function invRotationResetsState(): boolean {
  if (phase === "idle" && rotated && tokens > 0) {
    // Only allowed after a subsequent turn completed normally or overflowed.
    return turns >= 1;
  }
  return true;
}

/** While idle after a native compaction failure, the next check must clear it before executing. */
export function invCompactFailureNeverBypassesHardCap(): boolean {
  if (phase === "executing" && autoCompactFailed) {
    return tokens < maxTokens;
  }
  return true;
}
