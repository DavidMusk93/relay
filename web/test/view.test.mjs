import test from 'node:test';
import assert from 'node:assert/strict';
import {
  cleanTargets,
  subjectOf,
  handoffChainLabel,
  queueAgentDisplay,
  selectVisibleReplies,
  progressStructKey,
} from '../dist/lib/view.js';

test('cleanTargets extracts unique @agent recipients and ignores #channels', () => {
  assert.deepEqual(cleanTargets({ to: ['#byte-devops', '@opencode', '@fd', '@opencode'] }), ['opencode', 'fd']);
  assert.deepEqual(cleanTargets({ to: ['#byte-devops'] }), []);
  assert.deepEqual(cleanTargets({}), []);
});

test('subjectOf uses target agent (to) for task/review and author (from) for report/msg', () => {
  // #11045: gpt -> @opencode task => executing subject is opencode, assignedBy gpt.
  const t = subjectOf({ id: 11045, from: 'gpt', to: ['@opencode'], kind: 'task', depth: 1, chain: ['gpt'] });
  assert.deepEqual(t, { name: 'opencode', assignedBy: 'gpt', extraTargets: [] });

  // Multi-target review preserves extra targets.
  const rev = subjectOf({ from: 'lead', to: ['@gpt', '@se'], kind: 'review' });
  assert.deepEqual(rev, { name: 'gpt', assignedBy: 'lead', extraTargets: ['se'] });

  // Report subject is always the producing agent (from).
  const rep = subjectOf({ from: 'fd', to: ['#byte-devops'], kind: 'report' });
  assert.deepEqual(rep, { name: 'fd', assignedBy: '', extraTargets: [] });
});

test('handoffChainLabel deduplicates chain+from and appends to target (never gpt -> gpt)', () => {
  assert.equal(
    handoffChainLabel({ from: 'gpt', to: ['@opencode'], depth: 1, chain: ['gpt'] }),
    'gpt → opencode',
  );
  assert.equal(
    handoffChainLabel({ from: 'gpt', to: ['@fd'], depth: 2, chain: ['flowkit', 'gpt'] }),
    'flowkit → gpt → fd',
  );
  assert.equal(handoffChainLabel({ from: 'lead', to: ['@fd'], depth: 0, chain: [] }), '');
});

test('queueAgentDisplay shows all parallel live agents and falls back to task target before from', () => {
  assert.deepEqual(
    queueAgentDisplay(['fd', 'opencode'], { from: 'lead', to: ['@fd'], kind: 'task' }, '', 11044),
    { primary: 'fd', display: '@fd · @opencode' },
  );
  // Before any report or progress arrives, executing agent must be `to` (@fd), not `from` (lead).
  assert.deepEqual(
    queueAgentDisplay([], { from: 'lead', to: ['@fd'], kind: 'task' }, '', 10777),
    { primary: 'fd', display: '@fd' },
  );
});

test('selectVisibleReplies never hides live runs or latest report in folded threads, and shows all in focus view', () => {
  const replies = [
    { id: 11044, kind: 'task', from: 'lead' },
    { id: 11045, kind: 'task', from: 'gpt' },
    { id: 11067, kind: 'report', from: 'opencode' },
    { id: 11068, kind: 'msg', from: 'opencode' },
    { id: 11076, kind: 'task', from: 'gpt' },
    { id: 11077, kind: 'report', from: 'gpt' },
    { id: 11080, kind: 'msg', from: 'gpt' },
  ];
  const live = new Set([11044, 11076, 11080]);

  // Folded feed view: must include ALL 3 live runs + latest report #11077 in chronological order.
  const folded = selectVisibleReplies(replies, id => live.has(id), false).map(r => r.id);
  assert.deepEqual(folded, [11044, 11076, 11077, 11080]);

  // Focus view / expanded: must include every reply chronologically.
  const expanded = selectVisibleReplies(replies, id => live.has(id), true).map(r => r.id);
  assert.deepEqual(expanded, [11044, 11045, 11067, 11068, 11076, 11077, 11080]);
});

test('progressStructKey tracks concurrent same-agent runs and detects compact -> full event transition', () => {
  const byTarget = new Map([
    [11044, new Map([['fd', {}]])],
    [11076, new Map([['fd', {}]])],
  ]);
  const traces = new Map([
    ['11044:fd', { lines: ['+1s > bash test'] }],
    ['11076:fd', { lines: [] }],
  ]);
  const k0 = progressStructKey(byTarget, traces);
  assert.equal(k0, '11044:fd:1,11076:fd:0');

  // Once #11076 receives its first trace event, key must change so compact run upgrades to full .run-body.
  traces.set('11076:fd', { lines: ['+2s > bash rg'] });
  const k1 = progressStructKey(byTarget, traces);
  assert.equal(k1, '11044:fd:1,11076:fd:1');
  assert.notEqual(k0, k1);
});
