import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  foregroundResume,
  nextPollDelay,
  POLL_VISIBLE_MS,
  POLL_HIDDEN_MS,
  POLL_BACKOFF_MAX_MS,
} from '../dist/lib/poll.js';

const APP_SRC = readFileSync(new URL('../src/app.ts', import.meta.url), 'utf8');

/** The `visibilitychange` handler, from its registration to the closing `});`. */
function visibilityHandlerSource() {
  const start = APP_SRC.indexOf("document.addEventListener('visibilitychange'");
  assert.notEqual(start, -1, 'app.ts must register a visibilitychange handler');
  const end = APP_SRC.indexOf('\n  });', start);
  assert.notEqual(end, -1, 'visibilitychange handler must be terminated');
  return APP_SRC.slice(start, end);
}

test('returning to the foreground cancels the pending background timer', () => {
  // Regression: a hidden tab armed a 20 s timer; coming back kept it (`!timer`
  // was false), so one stale background tick survived and ran concurrently with
  // the immediate refresh.
  const resume = foregroundResume(true, true);
  assert.equal(resume.cancelPending, true, 'a pending 20 s timer must be dropped');
  assert.equal(resume.delayMs, POLL_VISIBLE_MS, 'cadence returns to the foreground cadence');
  assert.equal(resume.reschedule, true);
  assert.equal(resume.immediateLoad, true, 'the foreground refresh is immediate');
});

test('a foreground switch with no pending timer asks for no cancel', () => {
  const resume = foregroundResume(true, false);
  assert.equal(resume.cancelPending, false);
  assert.equal(resume.reschedule, true);
});

test('an unauthenticated tab neither reschedules nor loads on foreground', () => {
  const resume = foregroundResume(false, true);
  assert.equal(resume.cancelPending, true, 'a stale timer is still dropped');
  assert.equal(resume.reschedule, false);
  assert.equal(resume.immediateLoad, false);
});

test('cadence follows visibility and backs off on failure up to the ceiling', () => {
  assert.equal(nextPollDelay(false, false, POLL_VISIBLE_MS), POLL_VISIBLE_MS);
  assert.equal(nextPollDelay(true, false, POLL_HIDDEN_MS), POLL_HIDDEN_MS);
  assert.equal(nextPollDelay(false, true, 1500), 3000, 'first failure doubles');
  assert.equal(nextPollDelay(false, true, 8000), POLL_BACKOFF_MAX_MS, 'backoff stops at the ceiling');
  assert.equal(nextPollDelay(true, true, POLL_VISIBLE_MS), 3000, 'backoff ignores visibility');
});

test('the visibilitychange wiring cancels the timer before rescheduling and refreshes once', () => {
  const handler = visibilityHandlerSource();
  const cancelAt = handler.indexOf('clearTimeout(timer)');
  const scheduleAt = handler.indexOf('scheduleNext()');
  const loadAt = handler.indexOf('void load()');
  assert.notEqual(cancelAt, -1, 'the handler must clear the pending timer');
  assert.ok(cancelAt < scheduleAt, 'clearTimeout must run before scheduleNext');
  assert.notEqual(scheduleAt, -1, 'the handler must re-arm the foreground cadence');
  assert.notEqual(loadAt, -1, 'the handler must refresh immediately');
  assert.ok(!/if \(authenticated && !timer\) scheduleNext\(\)/.test(handler),
    'the old `!timer` guard is the bug: it kept the hidden-cadence timer alive');
});
