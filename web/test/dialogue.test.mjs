import test from 'node:test';
import assert from 'node:assert/strict';
import {
  parseDiscussMeta,
  buildConversationTree,
  inferAgentGraph,
} from '../dist/lib/dialogue.js';

test('parseDiscussMeta extracts structured relay-discuss headers and natural moves', () => {
  const d = parseDiscussMeta('@opencode [relay-discuss topic=context_graph turn=2/6 move=challenge]\nWhat if we index peer turns?', 'msg');
  assert.equal(d.isDialogue, true);
  assert.equal(d.topic, 'context graph');
  assert.equal(d.move, 'challenge');
  assert.equal(d.turn, 2);
  assert.equal(d.maxTurns, 6);

  const q = parseDiscussMeta('@fd Why does cache miss spike at 16:00?', 'msg');
  assert.equal(q.isDialogue, true);
  assert.equal(q.move, 'question');

  const cb = parseDiscussMeta('@flowkit Delegated subtask #100 finished (report #101, status=ok) by se.', 'msg');
  assert.equal(cb.isDialogue, false);
  assert.equal(cb.move, 'handoff');
});

test('buildConversationTree reconstructs N-level branching replies in DFS pre-order', () => {
  const root = { id: 100, reply_to: 0, from: 'flowkit', kind: 'msg', body: '[relay-discuss topic=arch turn=1/6 move=propose] Idea A' };
  const replies = [
    { id: 101, reply_to: 100, from: 'opencode', kind: 'msg', body: '[relay-discuss topic=arch turn=2/6 move=challenge] Counterpoint B' },
    { id: 102, reply_to: 100, from: 'se', kind: 'msg', body: '[relay-discuss topic=arch turn=2/6 move=build_on] Branch C' },
    { id: 103, reply_to: 101, from: 'fd', kind: 'msg', body: '[relay-discuss topic=arch turn=3/6 move=spark] Deep spark D' },
    { id: 104, reply_to: 103, from: 'flowkit', kind: 'msg', body: '[relay-discuss topic=arch turn=4/6 move=synthesize] Synthesis E' },
  ];
  const tree = buildConversationTree(root, replies);
  // DFS pre-order groups 103 and 104 directly beneath 101, ahead of sibling branch 102.
  assert.deepEqual(tree.map(n => [n.msg.id, n.depth, n.parentId, n.parentFrom]), [
    [101, 1, 100, 'flowkit'],
    [103, 2, 101, 'opencode'],
    [104, 3, 103, 'fd'],
    [102, 1, 100, 'flowkit'],
  ]);
  assert.equal(tree[0].childCount, 1);
  assert.equal(tree[1].meta.move, 'spark');
  assert.equal(tree[2].meta.move, 'synthesize');
});

test('inferAgentGraph derives directed edges, reciprocity, and emergent roles from messages', () => {
  const msgs = [
    { id: 1, from: 'flowkit', to: ['@opencode'], kind: 'msg', reply_to: 0, body: '[relay-discuss topic=ctx turn=1/6 move=propose] hi' },
    { id: 2, from: 'opencode', to: ['@flowkit'], kind: 'msg', reply_to: 1, body: '[relay-discuss topic=ctx turn=2/6 move=build_on] yes' },
    { id: 3, from: 'opencode', to: ['@fd'], kind: 'review', reply_to: 1, body: 'check edge case' },
    { id: 4, from: 'fd', to: ['@se'], kind: 'task', reply_to: 3, body: 'fix race' },
    { id: 5, from: 'se', to: ['@fd'], kind: 'report', reply_to: 4, body: 'fixed' },
  ];
  const g = inferAgentGraph(msgs);
  assert.ok(g.edges.some(e => e.from === 'flowkit' && e.to === 'opencode' && e.dialogueCount === 1));
  assert.ok(g.edges.some(e => e.from === 'opencode' && e.to === 'flowkit' && e.dialogueCount === 1));
  const fk = g.roles.find(r => r.agent === 'flowkit');
  assert.ok(fk && fk.reciprocity === 1, 'mutual dialogue pair has reciprocity 1');
});
