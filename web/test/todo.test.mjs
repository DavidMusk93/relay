import test from 'node:test';
import assert from 'node:assert/strict';
import { extractAutoTodos, mergeTrackedTodos } from '../dist/lib/todo.js';

test('extractAutoTodos infers permission, CI/MR, E2E, context drift, and nmem/harness todos', () => {
  const msgs = [
    // Thread 1: Lark context + E2E + permission blocker + 2 reports with nmem=0
    {
      id: 20001, kind: 'task', from: 'lead', to: ['@flowkit'], reply_to: 0, ts: 1000,
      body: '@flowkit 根据 Lark 群`AI 长连网关可观测方案沟通` 需求:\n- 补齐查询路由\n- 跑本地 baton-e2e 验证\n- 种子节点部署验证',
    },
    {
      id: 20002, kind: 'report', from: 'flowkit', to: ['#byte-devops'], reply_to: 20001, ts: 2000,
      body: JSON.stringify({
        v: 1, status: 'error', chip: 'execution gate failed: code-lint fail',
        narrative: 'MR !1646 pre-merge CI still running.',
        notes: ['tools: nmem=0 cbm=0 grep=4 total=10'],
      }),
    },
    {
      id: 20003, kind: 'report', from: 'flowkit', to: ['#byte-devops'], reply_to: 20001, ts: 3000,
      body: JSON.stringify({
        v: 1, status: 'error', chip: 'execution gate failed: code-lint fail',
        narrative: '阻塞点在权限申请仍在 authority_owner xuyiming.516 待批；MR !1646 pre-merge CI still running；种子节点暂缓。\nsuccessor_id: MR !1646 pre-merge CI green check',
        notes: ['tools: nmem=0 cbm=0 grep=3 total=8'],
      }),
    },
  ];

  const todos = extractAutoTodos(msgs, [], new Set());
  const cats = todos.map(t => t.category);
  assert.ok(cats.includes('permission'), 'should detect unresolved permission blocker');
  assert.ok(cats.includes('ci_mr'), 'should detect pending CI/MR');
  assert.ok(cats.includes('e2e'), 'should detect missing E2E pass receipt');
  assert.ok(cats.includes('seed_rollout'), 'should detect pending seed rollout');
  assert.ok(cats.includes('context_drift'), 'should detect Lark context regression check');
  assert.ok(cats.includes('knowledge'), 'should detect nmem=0 & repeated gate failures for harness sedimentation');
  assert.equal(todos[0].priority, 'P0', 'P0 blockers should sort first');
  for (const t of todos) {
    assert.ok(
      t.suggestedPrompt.startsWith(`@${t.agent} `),
      `todo ${t.id} suggestedPrompt must start with @${t.agent} so mention routing never skips it: ${t.suggestedPrompt}`
    );
  }

  // Dismissed todos are excluded
  const afterDismiss = extractAutoTodos(msgs, [], new Set(['20001:permission']));
  assert.ok(!afterDismiss.some(t => t.category === 'permission'));

  // Actively running root task is skipped so we don't nag mid-flight
  const whileLive = extractAutoTodos(msgs, [{ task_id: 20001, from: 'flowkit', body: '#20001 · 10s · working' }], new Set());
  assert.equal(whileLive.length, 0);
});

test('mergeTrackedTodos tracks queued -> running -> done (strikethrough) lifecycle without vanishing', () => {
  const tracked = {
    '10725:e2e': {
      id: '10725:e2e', taskId: 13089, rootId: 10725, agent: 'flowkit',
      category: 'e2e', label: 'E2E验证', priority: 'P1',
      title: '#10725 E2E', evidence: 'ev', suggestedPrompt: '@flowkit run e2e', ts: Date.now(),
    },
  };
  // Queued state
  const q = mergeTrackedTodos([], tracked, [{ id: 13089, kind: 'task', state: 'queued' }], []);
  assert.equal(q[0].lifecycle, 'queued');
  assert.equal(q[0].dispatchedTaskId, 13089);
  // Running state via live_progress
  const r = mergeTrackedTodos([], tracked, [{ id: 13089, kind: 'task', state: 'running' }], [{ task_id: 13089, from: 'flowkit' }]);
  assert.equal(r[0].lifecycle, 'running');
  // Done state via ok report -> stays visible as struck-through done
  const d = mergeTrackedTodos([], tracked, [
    { id: 13089, kind: 'task', state: 'done' },
    { id: 13150, kind: 'report', reply_to: 13089, body: JSON.stringify({ v: 1, status: 'ok', narrative: 'passed' }) },
  ], []);
  assert.equal(d[0].lifecycle, 'done');
});
