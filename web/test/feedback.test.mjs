import test from 'node:test';
import assert from 'node:assert/strict';
import {
  parseFeedbackBody,
  formatFeedbackPayload,
  aggregateFeedback,
  buildInterruptRestartBody,
} from '../src/lib/feedback.ts';

test('feedback vote aggregation supports toggle, change, and multi-actor counts', () => {
  const msgs = [
    { id: 1, kind: 'report', from: 'se', body: 'done' },
    { id: 2, kind: 'feedback', from: 'lead', reply_to: 1, ts: 10, body: formatFeedbackPayload({ type: 'vote', target: 1, vote: 'up' }) },
    { id: 3, kind: 'feedback', from: 'ops', reply_to: 1, ts: 20, body: formatFeedbackPayload({ type: 'vote', target: 1, vote: 'down' }) },
    { id: 4, kind: 'feedback', from: 'lead', reply_to: 1, ts: 30, body: formatFeedbackPayload({ type: 'vote', target: 1, vote: 'down' }) },
  ];
  const map = aggregateFeedback(msgs, 'lead');
  const s = map.get(1);
  assert.ok(s);
  assert.equal(s.up, 0);
  assert.equal(s.down, 2);
  assert.equal(s.userVote, 'down');

  // Toggle off (empty vote clears viewer vote)
  msgs.push({ id: 5, kind: 'feedback', from: 'lead', reply_to: 1, ts: 40, body: formatFeedbackPayload({ type: 'vote', target: 1, vote: '' }) });
  const map2 = aggregateFeedback(msgs, 'lead');
  assert.equal(map2.get(1).down, 1);
  assert.equal(map2.get(1).userVote, '');
});

test('non-executing comments aggregate chronologically and ignore malformed payloads', () => {
  const msgs = [
    { id: 10, kind: 'feedback', from: 'lead', reply_to: 99, ts: 100, body: formatFeedbackPayload({ type: 'comment', target: 99, text: 'Root cause missed lock order' }) },
    { id: 11, kind: 'feedback', from: 'lead', reply_to: 99, ts: 200, body: 'not-json' },
    { id: 12, kind: 'feedback', from: 'lead', reply_to: 99, ts: 300, body: formatFeedbackPayload({ type: 'comment', target: 99, text: 'Add regression test next cycle' }) },
  ];
  const map = aggregateFeedback(msgs);
  const s = map.get(99);
  assert.ok(s);
  assert.equal(s.comments.length, 2);
  assert.equal(s.comments[0].text, 'Root cause missed lock order');
  assert.equal(s.comments[1].text, 'Add regression test next cycle');
  assert.equal(parseFeedbackBody('{"type":"comment","target":1,"text":"   "}'), null);
});

test('buildInterruptRestartBody preserves original goal and addresses target agent', () => {
  const body = buildInterruptRestartBody({
    rootId: 136922,
    originalGoal: 'Stabilize CDN CPU/Mem jitter',
    instruction: 'Use dedicated exp-cdn-jitter branch and run baton-e2e first',
    agent: 'flowkit',
  });
  assert.ok(body.startsWith('@flowkit [Interrupt & Restart #136922 | Goal: Stabilize CDN CPU/Mem jitter]'));
  assert.ok(body.includes('Use dedicated exp-cdn-jitter branch and run baton-e2e first'));
});
