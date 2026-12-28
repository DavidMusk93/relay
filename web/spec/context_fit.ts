/**
 * Formal TLA+ (tla-ts) model of execution-layer context admission for an
 * agent:slot (rs/relay-loop/src/context.rs).
 *
 * Enforces the asymmetric cost principle ("fresh context is cheap; wrong
 * context is very expensive"):
 *   1. Review tasks are always stateless (fresh).
 *   2. Hard incompatibilities (different workdir/repo, different specialized
 *      topic bucket, expired TTL, or failed prior turn) unconditionally veto
 *      context reuse.
 *   3. Otherwise, the lightweight context-fit scorer permits reuse ONLY when
 *      score >= REUSE_THRESHOLD (80/100); lower scores default to fresh.
 *
 * Run:
 *   tla web/spec/context_fit.ts
 */

const REUSE_THRESHOLD = 80;

let decision = "none";       // "none" | "reuse" | "fresh"
let taskKind = "task";       // "task" | "review"
let sameWorkdir = true;
let sameBucket = true;
let ttlValid = true;
let priorOk = true;
let fitScore = 0;            // 0..100

function admit() {
  if (taskKind === "review") {
    decision = "fresh";
    return;
  }
  if (!sameWorkdir || !sameBucket || !ttlValid || !priorOk) {
    decision = "fresh";
    return;
  }
  if (fitScore >= REUSE_THRESHOLD) {
    decision = "reuse";
  } else {
    decision = "fresh";
  }
}

export function arriveReview() {
  taskKind = "review";
  sameWorkdir = true;
  sameBucket = true;
  ttlValid = true;
  priorOk = true;
  fitScore = 95;
  admit();
}

export function arriveTopicMismatch() {
  taskKind = "task";
  sameWorkdir = true;
  sameBucket = false;
  ttlValid = true;
  priorOk = true;
  fitScore = 90;
  admit();
}

export function arriveWorkdirMismatch() {
  taskKind = "task";
  sameWorkdir = false;
  sameBucket = true;
  ttlValid = true;
  priorOk = true;
  fitScore = 90;
  admit();
}

export function arriveExpiredTtl() {
  taskKind = "task";
  sameWorkdir = true;
  sameBucket = true;
  ttlValid = false;
  priorOk = true;
  fitScore = 90;
  admit();
}

export function arriveAfterFailure() {
  taskKind = "task";
  sameWorkdir = true;
  sameBucket = true;
  ttlValid = true;
  priorOk = false;
  fitScore = 90;
  admit();
}

export function arriveLowScore() {
  taskKind = "task";
  sameWorkdir = true;
  sameBucket = true;
  ttlValid = true;
  priorOk = true;
  fitScore = 65;
  admit();
}

export function arriveHighFit() {
  taskKind = "task";
  sameWorkdir = true;
  sameBucket = true;
  ttlValid = true;
  priorOk = true;
  fitScore = 88;
  admit();
}

// --- Safety Invariants ---

/** Review tasks never reuse prior session context. */
export function invReviewAlwaysFresh(): boolean {
  if (taskKind === "review" && decision !== "none") {
    return decision === "fresh";
  }
  return true;
}

/** Incompatible workdir, topic bucket, TTL, or failed prior turn never reuses context. */
export function invNoPollutedReuse(): boolean {
  if (decision === "reuse") {
    return sameWorkdir && sameBucket && ttlValid && priorOk;
  }
  return true;
}

/** Reuse requires meeting the asymmetric high-confidence threshold. */
export function invAsymmetricThreshold(): boolean {
  if (decision === "reuse") {
    return fitScore >= REUSE_THRESHOLD;
  }
  return true;
}
