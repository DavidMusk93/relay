/**
 * Formal TLA+ (tla-ts) model of relay-loop retry, cooldown, and terminal
 * report_json() status classification (rs/relay-loop/src/main.rs).
 *
 * Run:
 *   npx tla spec/loop_retry.ts
 */

let phase = "running";     // "running" | "backoff" | "reported"
let succeeded = false;
let cancelled = false;
let timedOut = false;
let rateLimited = false;
let hasOutput = false;
let retries = 0;
let maxRetries = 2;
let sharedCooldown = false;
let reportStatus = "";     // "" | "ok" | "error" | "stopped" | "timeout"

function computeReportStatus(): string {
  if (cancelled) return "stopped";
  if (timedOut) return "timeout";
  if (!succeeded && hasOutput) return "error";
  if (hasOutput || succeeded) return "ok";
  return "error";
}

function finalizeReport() {
  reportStatus = computeReportStatus();
  phase = "reported";
}

// --- Actions ---

export function finishSuccessWithOutput() {
  if (phase !== "running") return;
  succeeded = true;
  cancelled = false;
  timedOut = false;
  rateLimited = false;
  hasOutput = true;
  finalizeReport();
}

export function finishRateLimitPartial() {
  if (phase !== "running") return;
  succeeded = false;
  cancelled = false;
  timedOut = false;
  rateLimited = true;
  hasOutput = true;
  if (retries < maxRetries) {
    retries = retries + 1;
    sharedCooldown = true;
    phase = "backoff";
  } else {
    finalizeReport();
  }
}

export function finishRateLimitEmpty() {
  if (phase !== "running") return;
  succeeded = false;
  cancelled = false;
  timedOut = false;
  rateLimited = true;
  hasOutput = false;
  if (retries < maxRetries) {
    retries = retries + 1;
    sharedCooldown = true;
    phase = "backoff";
  } else {
    finalizeReport();
  }
}

export function finishNonRetryableFailurePartial() {
  if (phase !== "running") return;
  succeeded = false;
  cancelled = false;
  timedOut = false;
  rateLimited = false;
  hasOutput = true;
  finalizeReport();
}

export function finishTimeoutPartial() {
  if (phase !== "running") return;
  succeeded = false;
  cancelled = false;
  timedOut = true;
  rateLimited = false;
  hasOutput = true;
  finalizeReport();
}

export function finishSilenceKillWithRateLimit() {
  if (phase !== "running") return;
  succeeded = false;
  cancelled = false;
  timedOut = true;
  rateLimited = true;
  hasOutput = true;
  if (retries < maxRetries) {
    retries = retries + 1;
    sharedCooldown = true;
    phase = "backoff";
  } else {
    finalizeReport();
  }
}

export function cancelDuringRunOrBackoff() {
  if (phase !== "running" && phase !== "backoff") return;
  succeeded = false;
  cancelled = true;
  timedOut = false;
  sharedCooldown = false;
  finalizeReport();
}

export function resumeAfterBackoff() {
  if (phase !== "backoff") return;
  sharedCooldown = false;
  phase = "running";
}

// --- Safety Invariants ---

/** A failed run (even with partial output) MUST never report status="ok". */
export function invFailedRunNeverReportsOk(): boolean {
  if (phase === "reported" && !succeeded && !cancelled && !timedOut) {
    return reportStatus === "error";
  }
  return true;
}

/** Operator cancellation always reports "stopped". */
export function invCancelledReportsStopped(): boolean {
  if (phase === "reported" && cancelled) {
    return reportStatus === "stopped";
  }
  return true;
}

/** Turn timeout always reports "timeout". */
export function invTimeoutReportsTimeout(): boolean {
  if (phase === "reported" && timedOut) {
    return reportStatus === "timeout";
  }
  return true;
}

/** A succeeded run reports "ok". */
export function invSucceededReportsOk(): boolean {
  if (phase === "reported" && succeeded) {
    return reportStatus === "ok";
  }
  return true;
}

/** A rate-limited run (even after silence kill) must never terminate before exhausting maxRetries. */
export function invRateLimitRetriesBeforeFailing(): boolean {
  if (phase === "reported" && rateLimited && !cancelled) {
    return retries === maxRetries;
  }
  return true;
}

/** Retry count never exceeds maxRetries. */
export function invRetryBounded(): boolean {
  return retries <= maxRetries;
}
