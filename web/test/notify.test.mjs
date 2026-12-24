import test from 'node:test';
import assert from 'node:assert/strict';
import { planOrderedNotifications } from '../dist/lib/notify.js';

test('planOrderedNotifications sorts monotonically by id, deduplicates per report and per job, and filters expired reports', () => {
  const now = 1_798_100_000_000;
  const baseOpts = () => ({
    highWater: 100,
    now,
    maxAgeMs: 5 * 60 * 1000,
    notifiedIds: new Set(),
    notifiedJobs: new Map(),
    persisted: {},
    activeFocusRoot: 0,
    isVisible: false,
  });

  // Out-of-order input + duplicate report ID + two reports for same job + expired report from yesterday
  const msgs = [
    { id: 105, kind: 'report', from: 'se', reply_to: 90, ts: now - 10_000, body: 'second for 90' },
    { id: 102, kind: 'report', from: 'fd', reply_to: 88, ts: now - 20_000, body: 'for 88' },
    { id: 103, kind: 'report', from: 'se', reply_to: 90, ts: now - 15_000, body: 'first for 90 (superseded by 105)' },
    { id: 102, kind: 'report', from: 'fd', reply_to: 88, ts: now - 20_000, body: 'duplicate 102' },
    { id: 104, kind: 'report', from: 'e2e', reply_to: 70, ts: now - 86_400_000, body: 'expired yesterday' },
    { id: 101, kind: 'report', from: 'gw', reply_to: 85, ts: now - 30_000, body: 'for 85' },
  ];

  const plan = planOrderedNotifications(msgs, baseOpts());
  assert.deepEqual(plan.toDeliver.map(x => x.id), [101, 102, 105], 'must deliver in strict ascending ID order with per-job dedup');
  assert.equal(plan.nextHighWater, 105);

  // Second pass with updated highWater delivers nothing
  const second = planOrderedNotifications(msgs, { ...baseOpts(), highWater: plan.nextHighWater });
  assert.deepEqual(second.toDeliver, []);

  // Cold start (highWater = -1) initializes watermark without bursting historical reports
  const cold = planOrderedNotifications(msgs, { ...baseOpts(), highWater: -1 });
  assert.deepEqual(cold.toDeliver, []);
  assert.equal(cold.nextHighWater, 105);
});
