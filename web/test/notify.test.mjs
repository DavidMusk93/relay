import test from 'node:test';
import assert from 'node:assert/strict';
import {
  planOrderedNotifications,
  notificationContentKey,
  notificationTag,
  NOTIFY_JOB_COOLDOWN_MS,
  NOTIFY_CONTENT_TTL_MS,
  contentClaimTtlMs,
  contentClaimLive,
  prunePersistedClaims,
} from '../dist/lib/notify.js';

const NOW = 1_798_100_000_000;
const MIN = 60_000;

function baseOpts(overrides = {}) {
  return {
    highWater: 100,
    now: NOW,
    maxAgeMs: 5 * MIN,
    notifiedIds: new Set(),
    notifiedJobs: new Map(),
    notifiedContent: new Map(),
    persisted: {},
    isVisible: false,
    ...overrides,
  };
}

test('planOrderedNotifications sorts monotonically by id, deduplicates per report and per job, and filters expired reports', () => {
  // Out-of-order input + duplicate report ID + two reports for same job + expired report from yesterday
  const msgs = [
    { id: 105, kind: 'report', from: 'se', reply_to: 90, ts: NOW - 10_000, body: 'second for 90' },
    { id: 102, kind: 'report', from: 'fd', reply_to: 88, ts: NOW - 20_000, body: 'for 88' },
    { id: 103, kind: 'report', from: 'se', reply_to: 90, ts: NOW - 15_000, body: 'first for 90 (superseded by 105)' },
    { id: 102, kind: 'report', from: 'fd', reply_to: 88, ts: NOW - 20_000, body: 'duplicate 102' },
    { id: 104, kind: 'report', from: 'e2e', reply_to: 70, ts: NOW - 86_400_000, body: 'expired yesterday' },
    { id: 101, kind: 'report', from: 'gw', reply_to: 85, ts: NOW - 30_000, body: 'for 85' },
  ];

  const plan = planOrderedNotifications(msgs, baseOpts());
  assert.deepEqual(plan.toDeliver.map(x => x.id), [101, 102, 105], 'must deliver in strict ascending ID order with per-job dedup');
  assert.equal(plan.nextHighWater, 105);

  // Second pass with updated highWater delivers nothing
  const second = planOrderedNotifications(msgs, baseOpts({ highWater: plan.nextHighWater }));
  assert.deepEqual(second.toDeliver, []);

  // Cold start (highWater = -1) initializes watermark without bursting historical reports
  const cold = planOrderedNotifications(msgs, baseOpts({ highWater: -1 }));
  assert.deepEqual(cold.toDeliver, []);
  assert.equal(cold.nextHighWater, 105);
});

test('a visible tab never pushes: the feed already shows the report', () => {
  const msgs = [{ id: 210, kind: 'report', from: 'fd', reply_to: 41, ts: NOW - 5_000, body: 'done: controls pushed' }];
  const plan = planOrderedNotifications(msgs, baseOpts({ highWater: 200, isVisible: true }));
  assert.deepEqual(plan.toDeliver, [], 'visible tab must not raise a desktop notification');
  assert.equal(plan.nextHighWater, 210, 'visible consumption still advances the watermark');
  // The same report must not fire later just because the tab went background.
  const later = planOrderedNotifications(msgs, baseOpts({ highWater: plan.nextHighWater }));
  assert.deepEqual(later.toDeliver, []);
});

test('the same logical report re-published under a new message id notifies once', () => {
  const body = '{"v":1,"status":"ok","narrative":"Status: controls implemented and pushed on existing MR !1435"}';
  const first = [{ id: 300, kind: 'report', from: 'fd', reply_to: 20989, ts: NOW - 30_000, body }];
  const plan = planOrderedNotifications(first, baseOpts({ highWater: 290 }));
  assert.deepEqual(plan.toDeliver.map(x => x.id), [300]);

  const notifiedContent = new Map(plan.toDeliver.map(x => [x.contentKey, NOW]));
  // Relay re-sent the identical body as a fresh message (different Raft id).
  const dup = [...first, { id: 312, kind: 'report', from: 'fd', reply_to: 20989, ts: NOW - 20_000, body }];
  const next = planOrderedNotifications(dup, baseOpts({
    highWater: plan.nextHighWater,
    notifiedContent,
    // past the per-thread cooldown: content identity must still suppress it
    notifiedJobs: new Map([['fd:20989', NOW - NOTIFY_JOB_COOLDOWN_MS - 1]]),
  }));
  assert.deepEqual(next.toDeliver, [], 'identical body must not notify twice under a new id');
});

test('content identity ignores whitespace-only reformatting', () => {
  const a = notificationContentKey('se', 7, 'line one\nline two\n  line three');
  const b = notificationContentKey('se', 7, 'line one line two line three');
  assert.equal(a, b);
  assert.notEqual(a, notificationContentKey('se', 7, 'line one line two line four'));
  assert.notEqual(a, notificationContentKey('velox', 7, 'line one line two line three'));
});

test('one notification per thread inside the cooldown window, same OS tag so it replaces in place', () => {
  const msgs = [
    { id: 400, kind: 'report', from: 'opencode', reply_to: 18532, ts: NOW - 4 * MIN, body: 'first report for the thread' },
    { id: 401, kind: 'report', from: 'opencode', reply_to: 18532, ts: NOW - 2 * MIN, body: 'second report for the same thread' },
  ];
  const plan = planOrderedNotifications(msgs, baseOpts({ highWater: 399 }));
  assert.deepEqual(plan.toDeliver.map(x => x.id), [401], 'only the newest report of the thread is pushed');
  assert.equal(plan.toDeliver[0].tag, notificationTag(18532));

  // Same thread, a report arriving after the cooldown is a genuinely new event.
  const later = planOrderedNotifications(
    [{ id: 402, kind: 'report', from: 'opencode', reply_to: 18532, ts: NOW - 1_000, body: 'thread moved after the cooldown' }],
    baseOpts({ highWater: 401, notifiedJobs: new Map([['opencode:18532', NOW - NOTIFY_JOB_COOLDOWN_MS - 1]]) }),
  );
  assert.deepEqual(later.toDeliver.map(x => x.id), [402]);
  assert.equal(later.toDeliver[0].tag, 'relay-job-18532', 'the replacement reuses the same OS tag');
});

test('persisted claims suppress repeats across a page reload, including content claims', () => {
  const body = 'report body that Relay delivered once';
  const msgs = [{ id: 500, kind: 'report', from: 'e2e', reply_to: 77, ts: NOW - 60_000, body }];
  const plan = planOrderedNotifications(msgs, baseOpts({ highWater: 499 }));
  assert.equal(plan.toDeliver.length, 1);
  const item = plan.toDeliver[0];
  const persisted = {
    [String(item.id)]: NOW - 50_000,
    ['job:' + item.jobKey]: NOW - 50_000,
    ['c:' + item.contentKey]: NOW - 50_000,
  };
  const afterReload = planOrderedNotifications(
    [...msgs, { id: 501, kind: 'report', from: 'e2e', reply_to: 77, ts: NOW - 10_000, body: body + ' (re-sent)' }],
    baseOpts({ highWater: 0, persisted }),
  );
  assert.deepEqual(afterReload.toDeliver, [], 'reload must not replay an already pushed thread');
});

test('burst cap keeps the newest deliveries in ascending order', () => {
  const msgs = [1, 2, 3, 4, 5].map(i => ({
    id: 600 + i,
    kind: 'report',
    from: 'agent' + i,
    reply_to: 900 + i,
    ts: NOW - i * 1_000,
    body: 'report ' + i,
  }));
  const plan = planOrderedNotifications(msgs, baseOpts({ highWater: 599 }));
  assert.deepEqual(plan.toDeliver.map(x => x.id), [603, 604, 605]);
  assert.equal(plan.nextHighWater, 605);
});

test('non-report traffic and lead mail never notify', () => {
  const msgs = [
    { id: 700, kind: 'task', from: 'se', reply_to: 1, ts: NOW - 1_000, body: 'task' },
    { id: 701, kind: 'review', from: 'se', reply_to: 1, ts: NOW - 1_000, body: 'review' },
    { id: 702, kind: 'report', from: 'lead', reply_to: 1, ts: NOW - 1_000, body: 'lead' },
  ];
  const plan = planOrderedNotifications(msgs, baseOpts({ highWater: 690 }));
  assert.deepEqual(plan.toDeliver, []);
});

test('a content claim expires so a thread repeating a headline is not suppressed forever', () => {
  const shared = '{"v":1,"status":"ok","narrative":"Status: rebase done"}';
  const claimedAt = NOW - NOTIFY_CONTENT_TTL_MS - 1;
  // Same thread, same content, a genuinely new report long after the claim.
  const plan = planOrderedNotifications(
    [{ id: 800, kind: 'report', from: 'se', reply_to: 42, ts: NOW - 1_000, body: shared }],
    baseOpts({
      highWater: 799,
      persisted: {
        ['c:' + notificationContentKey('se', 42, shared)]: claimedAt,
        'job:se:42': claimedAt,
      },
    }),
  );
  assert.deepEqual(plan.toDeliver.map(x => x.id), [800], 'an expired content claim must not suppress a later report');

  // Inside the window the same claim still suppresses it.
  const inside = planOrderedNotifications(
    [{ id: 801, kind: 'report', from: 'se', reply_to: 42, ts: NOW - 1_000, body: shared }],
    baseOpts({
      highWater: 800,
      persisted: {
        ['c:' + notificationContentKey('se', 42, shared)]: NOW - NOTIFY_CONTENT_TTL_MS + 1_000,
        'job:se:42': NOW - NOTIFY_JOB_COOLDOWN_MS - 1,
      },
    }),
  );
  assert.deepEqual(inside.toDeliver, [], 'a live content claim still deduplicates');
});

test('an in-memory content claim ages out on the same window as a persisted one', () => {
  const shared = 'Status: rerun finished';
  const key = notificationContentKey('fd', 9, shared);
  const live = planOrderedNotifications(
    [{ id: 810, kind: 'report', from: 'fd', reply_to: 9, ts: NOW - 1_000, body: shared }],
    baseOpts({
      highWater: 809,
      notifiedContent: new Map([[key, NOW - 1_000]]),
      notifiedJobs: new Map([['fd:9', NOW - NOTIFY_JOB_COOLDOWN_MS - 1]]),
    }),
  );
  assert.deepEqual(live.toDeliver, [], 'a fresh in-memory claim suppresses');
  const stale = planOrderedNotifications(
    [{ id: 811, kind: 'report', from: 'fd', reply_to: 9, ts: NOW - 1_000, body: shared }],
    baseOpts({
      highWater: 810,
      notifiedContent: new Map([[key, NOW - NOTIFY_CONTENT_TTL_MS - 1]]),
      notifiedJobs: new Map([['fd:9', NOW - NOTIFY_JOB_COOLDOWN_MS - 1]]),
    }),
  );
  assert.deepEqual(stale.toDeliver.map(x => x.id), [811], 'an expired in-memory claim must release the thread');
});

test('the content window is never shorter than two cooldown windows', () => {
  assert.ok(contentClaimTtlMs() >= NOTIFY_JOB_COOLDOWN_MS * 2);
  assert.ok(contentClaimTtlMs(NOTIFY_JOB_COOLDOWN_MS) >= NOTIFY_JOB_COOLDOWN_MS * 2);
  // A longer cooldown (a slower thread budget) stretches the window with it.
  assert.equal(contentClaimTtlMs(NOTIFY_JOB_COOLDOWN_MS * 4), NOTIFY_JOB_COOLDOWN_MS * 8);
  assert.ok(contentClaimLive(NOW - 1_000, NOW, NOTIFY_JOB_COOLDOWN_MS));
  assert.ok(!contentClaimLive(NOW - contentClaimTtlMs(), NOW, NOTIFY_JOB_COOLDOWN_MS));
  assert.ok(!contentClaimLive(0, NOW, NOTIFY_JOB_COOLDOWN_MS), 'a missing claim is never live');
  assert.ok(contentClaimLive(NOW + 30_000, NOW, NOTIFY_JOB_COOLDOWN_MS), 'future skew only suppresses');
});

test('pruning releases expired claims and keeps the map bounded', () => {
  const key = notificationContentKey('se', 5, 'Status: same headline');
  const persisted = {
    '900': NOW - 1_000,
    ['c:' + key]: NOW - NOTIFY_CONTENT_TTL_MS - 1,
    'job:se:5': NOW - NOTIFY_CONTENT_TTL_MS - 1,
    'job:fd:6': NOW - 1_000,
  };
  const pruned = prunePersistedClaims(persisted, NOW, { jobCooldownMs: NOTIFY_JOB_COOLDOWN_MS });
  assert.deepEqual(Object.keys(pruned).sort(), ['900', 'job:fd:6'], 'expired content and job claims are released');
  assert.equal(pruned['900'], NOW - 1_000, 'message-id claims only leave by eviction');

  const many = {};
  for (let i = 0; i < 300; i++) many[String(1000 + i)] = NOW - 1_000 + i;
  assert.equal(Object.keys(prunePersistedClaims(many, NOW)).length, 240);
  assert.ok(prunePersistedClaims(many, NOW)['1299'] > 0, 'the newest claims survive eviction');
});
