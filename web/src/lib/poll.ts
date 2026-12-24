/**
 * Poll cadence for the `/api/state` loop.
 *
 * Pure on purpose: the visibility transition is the part that broke (a hidden
 * tab armed a 20 s timer, the operator came back, and that stale timer survived
 * the switch — the tab then kept the background cadence for one full tick and
 * refreshed twice concurrently). Keeping the decision here makes it unit
 * testable without a DOM.
 */

/** Foreground cadence: the feed is being watched, so poll often. */
export const POLL_VISIBLE_MS = 1500;

/** Background cadence: the only consumer of a hidden poll is the alert pipeline,
 * so 20 s keeps desktop notifications timely at >10x fewer requests. */
export const POLL_HIDDEN_MS = 20000;

/** Failure backoff ceiling, so a broken control plane is not hammered. */
export const POLL_BACKOFF_MAX_MS = 10000;

export type ForegroundResume = {
  /** A pending timer was armed for the background cadence and must be dropped. */
  cancelPending: boolean;
  /** Cadence to arm the next poll with. */
  delayMs: number;
  /** Whether a new poll should be scheduled at all. */
  reschedule: boolean;
  /** Whether the switch back should refresh immediately instead of waiting. */
  immediateLoad: boolean;
};

/**
 * Decide what to do when the tab becomes visible again.
 *
 * A pending timer is always cancelled first: keeping it would (a) preserve the
 * background cadence for one more tick and (b) run `load()` concurrently with
 * the immediate refresh, so a slow poll could apply a stale `/state` after the
 * fresh one.
 */
export function foregroundResume(authenticated: boolean, hasPendingTimer: boolean): ForegroundResume {
  return {
    cancelPending: hasPendingTimer,
    delayMs: POLL_VISIBLE_MS,
    reschedule: !!authenticated,
    immediateLoad: !!authenticated,
  };
}

/** Cadence for the next poll: failing requests back off, otherwise the cadence
 * follows tab visibility. */
export function nextPollDelay(hidden: boolean, failing: boolean, previous: number): number {
  if (failing) {
    const prev = Number(previous) > 0 ? Number(previous) : POLL_VISIBLE_MS;
    return Math.min(prev * 2, POLL_BACKOFF_MAX_MS);
  }
  return hidden ? POLL_HIDDEN_MS : POLL_VISIBLE_MS;
}
