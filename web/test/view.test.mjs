import test from 'node:test';
import assert from 'node:assert/strict';
import { cleanTargets, subjectOf, handoffChainLabel, queueAgentDisplay } from '../dist/lib/view.js';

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
