import test from 'node:test';
import assert from 'node:assert/strict';
import { extractAutoTodos, mergeTrackedTodos, detectPendingContinuation, selectTodoMessages } from '../dist/lib/todo.js';
import { scoreTodoValue } from '../dist/lib/todo-model.js';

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

test('mergeTrackedTodos reconstructs dispatched follow-up todos from server messages even with empty localStorage', () => {
  const nowSec = Math.floor(Date.now() / 1000);
  const msgs = [
    { id: 10725, kind: 'task', from: 'lead', to: ['@flowkit'], reply_to: 0, ts: nowSec - 3600, body: '@flowkit 线上可观测改造' },
    {
      id: 13089, kind: 'task', from: 'lead', to: ['@flowkit'], reply_to: 10725, state: 'done', ts: nowSec - 600,
      body: '@flowkit 针对 #10725 当前最新代码补跑本地 E2E / 回放验证，并附实测通过回执。',
    },
    {
      id: 13150, kind: 'report', from: 'flowkit', reply_to: 13089, ts: nowSec - 300,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: 'E2E 4/4 gates passed.' }),
    },
    {
      id: 13091, kind: 'task', from: 'lead', to: ['@opencode'], reply_to: 10725, state: 'running', ts: nowSec - 500,
      body: '@opencode 对照 #10725 原始需求（含关联 Lark 群/文档上下文）做逐条回归对比，并输出 relay-contract 清单。',
    },
  ];
  const merged = mergeTrackedTodos([], {}, msgs, [{ task_id: 13091, from: 'opencode' }], new Set());
  assert.equal(merged.length, 2, 'both running and recently done server follow-ups must survive reload');
  assert.equal(merged[0].id, '10725:context_drift');
  assert.equal(merged[0].lifecycle, 'running');
  assert.equal(merged[0].dispatchedTaskId, 13091);
  assert.equal(merged[1].id, '10725:e2e');
  assert.equal(merged[1].lifecycle, 'done');
  assert.equal(merged[1].dispatchedTaskId, 13089);
});

test('mergeTrackedTodos enforces TLA+ invariants: never done while child tasks active or open contract remains', () => {
  const nowSec = Math.floor(Date.now() / 1000);
  // Case 1: #13121 finished ok (#13237) BUT spawned #13235 which is still queued -> MUST be queued, NOT done!
  const msgsWithQueuedChild = [
    { id: 10725, kind: 'task', from: 'lead', to: ['@flowkit'], reply_to: 0, ts: nowSec - 3600, body: '@flowkit 线上可观测改造' },
    {
      id: 13121, kind: 'task', from: 'lead', to: ['@opencode'], reply_to: 10725, state: 'done', ts: nowSec - 600,
      body: '@opencode 对照 #10725 原始需求做逐条回归对比，并输出 relay-contract 清单。',
    },
    {
      id: 13237, kind: 'report', from: 'opencode', reply_to: 13121, ts: nowSec - 300,
      body: JSON.stringify({
        v: 1, status: 'ok', narrative: 'dispatched child',
        notes: [
          'dispatched @flowkit (depth 1, message #13235)',
          'contract: 7/15 closed (open: gateway_derived_rate_auto_route)',
        ],
      }),
    },
    { id: 13235, kind: 'task', from: 'opencode', to: ['@flowkit'], reply_to: 13121, state: 'queued', ts: nowSec - 299, body: 'fix open items' },
  ];
  const r1 = mergeTrackedTodos([], {}, msgsWithQueuedChild, [], new Set());
  assert.equal(r1[0].lifecycle, 'queued', 'queued descendant must prevent premature done');
  assert.equal(r1[0].dispatchedTaskId, 13235, 'should point directly to active descendant #13235');

  // Case 2: child #13235 starts running -> MUST be running
  const r2 = mergeTrackedTodos([], {}, msgsWithQueuedChild, [{ task_id: 13235, from: 'flowkit' }], new Set());
  assert.equal(r2[0].lifecycle, 'running');

  // Case 3: no child spawned, report ok but open contract / followup:incomplete -> MUST stay open, NOT done
  const msgsOpenContract = [
    { id: 10777, kind: 'task', from: 'lead', to: ['@fd'], reply_to: 0, ts: nowSec - 3600, body: '@fd cache' },
    {
      id: 13122, kind: 'task', from: 'lead', to: ['@gpt'], reply_to: 10777, state: 'done', ts: nowSec - 600,
      body: '@gpt 对照 #10777 原始需求做逐条回归对比，并输出 relay-contract 清单。',
    },
    {
      id: 13261, kind: 'report', from: 'gpt', reply_to: 13122, ts: nowSec - 300,
      body: JSON.stringify({
        v: 1, status: 'ok', narrative: 'still open',
        notes: ['contract: 9/15 closed (open: footer_digest_gate)'],
      }),
    },
  ];
  const r3 = mergeTrackedTodos([], {}, msgsOpenContract, [], new Set());
  assert.equal(r3[0].lifecycle, 'open', 'open contract without closing child must never mark todo done');

  // Case 4 (#12840 regression): a harness/preflight sub-task (fd -> @flowkit) finishing `ok`
  // WITHOUT resolving permission approval / E2E / seed rollout MUST NEVER mark permission todo done!
  const msgs12840 = [
    { id: 11709, kind: 'task', from: 'lead', to: ['@fd'], reply_to: 0, ts: nowSec - 7200, body: '@fd 推进 MR + 跑 E2E + 种子节点验证' },
    {
      id: 12612, kind: 'report', from: 'fd', reply_to: 11709, ts: nowSec - 3600,
      body: JSON.stringify({ v: 1, status: 'error', narrative: 'SCM 权限阻塞，待批 authority_owner xuyiming.516，E2E 与种子节点暂缓。' }),
    },
    {
      id: 12732, kind: 'task', from: 'fd', to: ['@flowkit'], reply_to: 12612, state: 'done', ts: nowSec - 3000,
      body: 'SCM 依赖权限预检假阴性，请补充 scm_dependency_preflight.py',
    },
    {
      id: 12840, kind: 'report', from: 'e2e', reply_to: 12732, ts: nowSec - 2000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '新门禁已在真实失败源上复现，本机 sunmingqiang 跑 preflight 仍 exit 2 blocked=1。' }),
    },
  ];
  const ex4 = extractAutoTodos(msgs12840, [], new Set());
  const r4 = mergeTrackedTodos(ex4, {}, msgs12840, [], new Set());
  const perm = r4.find(t => t.id === '11709:permission');
  assert.ok(perm, '11709:permission must remain present');
  assert.equal(perm.lifecycle, 'open', 'preflight fix (#12840) with blocked=1 must NOT mark permission todo done');
});

test('contract-first monotonic ledger: local_ci closing never closes daily_ci; explicit [x] closes only its item', () => {
  const nowSec = Math.floor(Date.now() / 1000);
  const msgs = [
    { id: 6834, kind: 'task', from: 'lead', to: ['@e2e'], reply_to: 0, ts: nowSec - 7200, body: '@e2e 修复 cmake-foundation 定期 CI' },
    {
      id: 11660, kind: 'report', from: 'e2e', reply_to: 6834, ts: nowSec - 3600,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '本机 local CI 通过，但定期 CI 仍失败。\n```relay-contract\n- [x] local_ci (@e2e) — ctest 100%\n- [ ] daily_ci (@e2e) — daily scheduled CI still red\n- [ ] perm_approval (@flowkit) — waiting owner\n```',
      }),
    },
    {
      id: 12840, kind: 'report', from: 'flowkit', reply_to: 6834, ts: nowSec - 1800,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '修复 preflight 脚本。\n```relay-contract\n- [x] preflight_script (@flowkit) — committed\n```',
      }),
    },
  ];
  const todos1 = extractAutoTodos(msgs, [], new Set());
  const ct1 = todos1.find(t => t.id === '6834:contract');
  assert.ok(ct1, 'unclosed contract items must consolidate into 1 P0 contract Todo per thread');
  assert.ok(ct1.title.includes('daily_ci') && ct1.title.includes('perm_approval'), 'consolidated contract must list both open items');
  assert.ok(!ct1.title.includes('local_ci'), 'closed local_ci should not be listed');

  // Now an explicit `- [x] daily_ci` closes ONLY daily_ci, leaving perm_approval open
  msgs.push({
    id: 13900, kind: 'report', from: 'e2e', reply_to: 6834, ts: nowSec - 60,
    body: JSON.stringify({
      v: 1, status: 'ok',
      narrative: '远端定期 CI 绿灯。\n```relay-contract\n- [x] daily_ci (@e2e) — scheduled run #9901 green\n```',
    }),
  });
  const todos2 = extractAutoTodos(msgs, [], new Set());
  const ct2 = todos2.find(t => t.id === '6834:contract');
  assert.ok(ct2, 'contract Todo remains while perm_approval is open');
  assert.ok(!ct2.title.includes('daily_ci'), 'explicit [x] daily_ci removes daily_ci from open contract');
  assert.ok(ct2.title.includes('perm_approval'), 'perm_approval still remains open');
});


test('lookup-unavailable deferral keeps a settled follow-up open only when the report carries followup: incomplete', () => {
  const nowSec = Math.floor(Date.now() / 1000);
  const deferralNote = 'escalation deferred: followup: incomplete (thread #23941 lookup unavailable (http status 503); keeping existing queue without a new review, pages read: 0)';
  const baseMessages = [
    {
      id: 23941, kind: 'task', from: 'lead', to: ['@e2e'], reply_to: 0, ts: nowSec - 3600,
      body: '@e2e 完成 differential-performance 覆盖核验\n- 保留源端冻结语料\n- 核对开放引用 #17105/#17894/#18920/#18532\n- 不改动生产配置',
    },
    {
      id: 23942, kind: 'report', from: 'e2e', reply_to: 23941, ts: nowSec - 1200,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: 'first pass complete', notes: [] }),
    },
    {
      id: 23943, kind: 'task', from: 'lead', to: ['@opencode'], reply_to: 23942, state: 'done', ts: nowSec - 600,
      body: '@opencode 对照 #23941 原始需求做逐条回归对比，并输出 relay-contract 清单。',
    },
  ];
  const report = (notes) => ({
    id: 23944, kind: 'report', from: 'opencode', reply_to: 23943, ts: nowSec - 60,
    body: JSON.stringify({ v: 1, status: 'ok', narrative: 'follow-up settled', notes }),
  });

  const withDeferral = [...baseMessages, report([deferralNote])];
  const todosWith = extractAutoTodos(withDeferral, [], new Set());
  assert.ok(todosWith.some(t => t.id === '23941:context_drift'), 'follow-up task must create a resolvable context_drift todo');
  const open = mergeTrackedTodos(todosWith, {}, withDeferral, [], new Set());
  assert.equal(open.find(t => t.id === '23941:context_drift').lifecycle, 'open', 'deferral note must keep the settled follow-up open');

  const withoutDeferral = [...baseMessages, report([])];
  const todosWithout = extractAutoTodos(withoutDeferral, [], new Set());
  const done = mergeTrackedTodos(todosWithout, {}, withoutDeferral, [], new Set());
  assert.equal(done.find(t => t.id === '23941:context_drift').lifecycle, 'done', 'without the deferral note the settled follow-up closes');
});

test('extractAutoTodos surfaces an unresolved review_escalation as a P0 review_sla todo', () => {
  const msgs = [
    { id: 50001, kind: 'task', from: 'lead', to: ['@fd'], reply_to: 0, ts: 1000, body: 'fix bug' },
    { id: 50002, kind: 'report', from: 'fd', to: ['#byte-devops'], reply_to: 50001, ts: 2000, body: JSON.stringify({ v: 1, status: 'ok', narrative: 'done', notes: [] }) },
    { id: 50003, kind: 'review', from: 'fd', to: ['@opencode'], reply_to: 50002, ts: 3000, body: 'review diff', recipients: ['opencode'] },
    { id: 50004, kind: 'review_escalation', from: 'system', to: [], reply_to: 50003, ts: 700000, state: 'done', body: 'review #50003 exceeded the 10m SLA (697s waiting, state=queued, owner=unclaimed); human decision required.' },
  ];
  const todos = extractAutoTodos(msgs, [], new Set());
  const t = todos.find(x => x.category === 'review_sla');
  assert.ok(t, 'review_escalation must surface as a todo');
  assert.equal(t.priority, 'P0');
  assert.equal(t.rootId, 50001);
  assert.ok(t.suggestedPrompt.startsWith(`@${t.agent} `));
  // A later report on the thread resolves the escalation todo.
  const resolved = [...msgs, { id: 50005, kind: 'report', from: 'opencode', to: ['#byte-devops'], reply_to: 50003, ts: 710000, body: JSON.stringify({ v: 1, status: 'ok', narrative: 'PASS', notes: [] }) }];
  const after = extractAutoTodos(resolved, [], new Set());
  assert.ok(!after.some(x => x.category === 'review_sla'));
  // Dismissal suppresses it.
  const dismissed = extractAutoTodos(msgs, [], new Set(['50001:review_sla']));
  assert.ok(!dismissed.some(x => x.category === 'review_sla'));
});


test('detectPendingContinuation catches waiting-next-step reports but ignores policy/negative prose', () => {
  const hit1 = detectPendingContinuation('当前状态：MR 已合并。\n\n继续等待构建完成，完成后自动继续合并、部署与验证。');
  assert.equal(hit1.pending, true);
  assert.match(hit1.evidence, /完成后自动继续/);
  const hit2 = detectPendingContinuation('- MR !3167 已合并。\n- 待 8482 完成：以 16GiB 部署种子，观测 01:00 整点边界并复核 lag/CPU/RSS，确认不再停滞。');
  assert.equal(hit2.pending, true);
  const hit3 = detectPendingContinuation('Pre-merge CI is running. I will merge once pre-merge checks are green and report the merged SHA.');
  assert.equal(hit3.pending, true);
  assert.equal(detectPendingContinuation('全部完成，无下一步。').pending, false);
  assert.equal(detectPendingContinuation('- 已合并后删除临时分支；无待修复 CI、无部署；按策略不轮询 post-merge 检查。').pending, false);
  assert.equal(detectPendingContinuation('```text\n等待构建完成，完成后部署\n```\n代码块中的示例不触发。').pending, false);
});

test('clean pending-next-step report yields a continuation todo, structured obligations do not duplicate', () => {
  const task = { id: 64576, kind: 'task', from: 'lead', to: ['@fd'], reply_to: 0, ts: 1000, body: '@fd 跟进种子节点部署与持续消费观测' };
  const pendingReport = {
    id: 65689, kind: 'report', from: 'fd', to: ['#byte-devops'], reply_to: 64576, ts: 2000,
    body: JSON.stringify({ v: 1, status: 'ok', narrative: '## 5. 下一步\n- 待 8482 完成：部署种子并观测 01:00 整点边界。', notes: [] }),
  };
  const todos = extractAutoTodos([task, pendingReport], [], new Set());
  const cont = todos.find(t => t.category === 'continuation');
  assert.ok(cont, 'pending next-step report must surface continuation todo');
  assert.equal(cont.id, '64576:continuation');
  assert.equal(cont.priority, 'P1');
  assert.match(cont.suggestedPrompt, /relay-wait/);
  const merged = mergeTrackedTodos(todos, {}, [task, pendingReport], [], new Set());
  assert.ok(merged.some(t => t.id === '64576:continuation' && t.lifecycle === 'open'));

  const structuredReport = {
    ...pendingReport,
    id: 65690,
    body: JSON.stringify({ v: 1, status: 'ok', narrative: '## 5. 下一步\n- 待 8482 完成：部署种子。\n\n```relay-wait\ncheck: echo run-done\ninterval: 60\ntimeout: 1800\nresume: deploy seed\n```', notes: [] }),
  };
  const structuredTodos = extractAutoTodos([task, structuredReport], [], new Set());
  assert.ok(!structuredTodos.some(t => t.category === 'continuation'), 'structured relay-wait must not create duplicate continuation todo');
});

test('pending-continuation and todo extraction regressions from feedback 0027-0035', () => {
  // 0027: a clean closure sentence using "待办已完成...收口" is not pending work.
  assert.equal(detectPendingContinuation('**结论：#65886 的 ci_mr 待办已完成验收收口。').pending, false);
  // 0031/0033: evidence headings that merely contain Todo/待办 are not pending headings.
  assert.equal(detectPendingContinuation('## Todo gate 回归探针\n复现通过。').pending, false);
  assert.equal(detectPendingContinuation('## 上轮 todo 仍 open 的根因\n已修复并验证。').pending, false);
  // 0034/0035: `!` inside inline code must not split a sentence into a fake `#...` heading.
  assert.equal(detectPendingContinuation('#70504 的陈旧 ci_mr 待办已闭环：关联 MR `tide/gateway` `!1664` 已 merge。').pending, false);
  // Real pending sentence still detected.
  assert.equal(detectPendingContinuation('等待构建完成，完成后部署。').pending, true);

  const nowSec = Math.floor(Date.now() / 1000);
  // 0029: `accounting.cc:403` and echoed todo_gate meta must not create permission todos.
  const permMsgs = [
    { id: 60001, kind: 'task', from: 'lead', to: ['@fd'], reply_to: 0, ts: nowSec - 600, body: '@fd 修复 MR 测试' },
    {
      id: 60002, kind: 'report', from: 'fd', reply_to: 60001, ts: nowSec - 300,
      body: JSON.stringify({
        v: 1, status: 'ok', narrative: '已在 accounting.cc:403 复核。\ntodo_gate: open permission:60001:permission (open)',
        notes: [],
      }),
    },
  ];
  assert.ok(!extractAutoTodos(permMsgs, [], new Set()).some(t => t.category === 'permission'),
    'path :403 and echoed todo_gate meta must not infer a permission todo');

  // 0030/0032: semantic closure phrases ("已合并", "status: merged", "pre-merge passed") close ci_mr.
  for (const closure of ['MR !1664 已合并，pre-merge CI all_passed。', 'MR status: merged，pre-merge passed。']) {
    const ciMsgs = [
      { id: 61001, kind: 'task', from: 'lead', to: ['@fd'], reply_to: 0, ts: nowSec - 600, body: '@fd 修复 MR' },
      { id: 61002, kind: 'report', from: 'fd', reply_to: 61001, ts: nowSec - 300,
        body: JSON.stringify({ v: 1, status: 'ok', narrative: closure, notes: [] }) },
    ];
    assert.ok(!extractAutoTodos(ciMsgs, [], new Set()).some(t => t.category === 'ci_mr'),
      `ci_mr must stay closed for: ${closure}`);
  }

  // successor_id: none must never be read as an unfinished successor.
  const noneMsgs = [
    { id: 62001, kind: 'task', from: 'lead', to: ['@fd'], reply_to: 0, ts: nowSec - 600, body: '@fd 修复' },
    { id: 62002, kind: 'report', from: 'fd', reply_to: 62001, ts: nowSec - 300,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '完成。\nsuccessor_id: none', notes: [] }) },
  ];
  assert.ok(!extractAutoTodos(noneMsgs, [], new Set()).some(t => t.category === 'continuation'));
});

test('truncated /v1/state report previews never fabricate nmem=0 knowledge Todo (#88078 regression)', () => {
  const fullReport = (id, replyTo, ts, narrative, notes) => ({
    id, kind: 'report', from: 'opencode', to: ['#byte-devops'], reply_to: replyTo, ts,
    body: JSON.stringify({ v: 1, status: 'ok', narrative, notes }),
  });
  const cutPreview = (msg, limit = 4096) => {
    const buf = Buffer.from(msg.body, 'utf8');
    if (buf.length <= limit) return msg;
    let cut = limit;
    while (cut > 0 && (buf[cut] & 0xC0) === 0x80) cut--;
    return { ...msg, body: buf.subarray(0, cut).toString('utf8'), body_bytes: buf.length, body_cut: true };
  };
  const task = {
    id: 88078, kind: 'task', from: 'lead', to: ['@e2e'], reply_to: 0, ts: 900,
    body: '@e2e 收敛任务',
  };
  const pad = 'seed rollout evidence line '.repeat(220);
  const full = [
    fullReport(88602, 88078, 1000, pad, ['tools: nmem=3 cbm=0 grep=5 total=20']),
    fullReport(90659, 88078, 2000, pad, ['tools: nmem=2 cbm=0 grep=6 total=21']),
  ];
  const previews = full.map(m => cutPreview(m));
  assert.ok(previews.every(m => m.body_cut === true), 'fixture report bodies exceed the 4 KiB state preview');
  assert.ok(!previews.some(m => m.body.includes('nmem=')), 'trailing notes are cut from the preview');

  const fromPreview = extractAutoTodos([task, ...previews], [], new Set());
  assert.equal(
    fromPreview.some(t => t.id === '88078:knowledge'),
    false,
    'body_cut previews must not fabricate an nmem=0 knowledge Todo',
  );

  // Hydrated full bodies (body_cut cleared) with nmem>0 also produce no knowledge Todo.
  const fromHydrated = extractAutoTodos([task, ...full.map(m => ({ ...m }))], [], new Set());
  assert.equal(fromHydrated.some(t => t.id === '88078:knowledge'), false);

  // Complete uncut reports with genuinely nmem=0 still trigger the knowledge Todo.
  const zero = [
    fullReport(91001, 88078, 1000, 'round 1', ['tools: nmem=0 cbm=0 grep=1 total=2']),
    fullReport(91002, 88078, 2000, 'round 2', ['tools: nmem=0 cbm=0 grep=1 total=2']),
  ];
  const zeroTodos = extractAutoTodos([task, ...zero], [], new Set());
  assert.ok(zeroTodos.some(t => t.id === '88078:knowledge'), 'uncut nmem=0 reports must still trigger knowledge Todo');

  // Any body_cut report leaves thread nmem evidence incomplete, even beside uncut nmem=0 reports.
  const mixed = [zero[0], cutPreview(full[1])];
  const mixedTodos = extractAutoTodos([task, ...mixed], [], new Set());
  assert.equal(mixedTodos.some(t => t.id === '88078:knowledge'), false);
});

test('active relay-wait suppresses redundant seed_rollout todo and review replies never hijack primary agent', () => {
  const root = {
    id: 88078,
    kind: 'task',
    from: 'ctl',
    to: ['@e2e'],
    reply_to: 0,
    ts: 1000,
    body: '@e2e 跟进种子节点部署与观测',
  };
  const waitRep = {
    id: 95827,
    kind: 'report',
    from: 'e2e',
    to: ['#byte-devops'],
    reply_to: 88078,
    ts: 2000,
    body: JSON.stringify({
      v: 1,
      status: 'ok',
      narrative: 'lag 仍在下降，待观测，已重注册 `relay-wait`。\n```relay-wait\ncheck: echo 1\n```',
      notes: [],
    }),
  };
  const todosWithWait = extractAutoTodos([root, waitRep], [], new Set());
  assert.equal(todosWithWait.some(t => t.id === '88078:seed_rollout'), false);

  // Without relay-wait, a reviewer's report replying to a review message must NOT hijack primaryAgentForThread.
  const noWaitRep = {
    id: 95820,
    kind: 'report',
    from: 'e2e',
    to: ['#byte-devops'],
    reply_to: 88078,
    ts: 1500,
    body: JSON.stringify({ v: 1, status: 'ok', narrative: '种子节点暂缓扩展，待观测。', notes: [] }),
  };
  const revMsg = {
    id: 95828,
    kind: 'review',
    from: 'e2e',
    to: ['@opencode'],
    reply_to: 95820,
    ts: 1600,
    body: 'review request',
  };
  const revRep = {
    id: 95846,
    kind: 'report',
    from: 'opencode',
    to: ['#byte-devops'],
    reply_to: 95828,
    ts: 1700,
    body: JSON.stringify({ v: 1, status: 'ok', narrative: 'verdict: real open work', notes: [] }),
  };
  const todosAfterRev = extractAutoTodos([root, noWaitRep, revMsg, revRep], [], new Set());
  const seedTodo = todosAfterRev.find(t => t.id === '88078:seed_rollout');
  assert.ok(seedTodo, 'seed_rollout todo should still be extracted when no relay-wait is parked');
  assert.equal(seedTodo.agent, 'e2e', 'reviewer @opencode must not hijack primary executor @e2e');
});

test('todo-value small model suppresses merged MR, sedimented nmem, and readonly scheduler loops', () => {
  // 1. #95398: MR !1695 already merged -> must not fabricate ci_mr todo
  const mrRoot = {
    id: 91089,
    kind: 'task',
    from: 'lead',
    to: ['@gw'],
    reply_to: 0,
    ts: 1000,
    body: '@gw 跟进 MR !1695 pre-merge CI 与合入',
  };
  const mrRep = {
    id: 95398,
    kind: 'report',
    from: 'gw',
    to: ['#byte-devops'],
    reply_to: 91089,
    ts: 2000,
    body: JSON.stringify({
      v: 1,
      status: 'ok',
      narrative: 'MR !1695 已合并，pre-merge CI 之前 running 的检查已全部通过，待办已闭环。',
      notes: [],
    }),
  };
  const mrTodos = extractAutoTodos([mrRoot, mrRep], [], new Set());
  assert.equal(mrTodos.some(t => t.id === '91089:ci_mr'), false);

  // 2. #93861: narrative already cites nmem memory id -> must not fabricate knowledge todo
  const knRoot = {
    id: 93861,
    kind: 'task',
    from: 'ops',
    to: ['@flowkit'],
    reply_to: 0,
    ts: 1000,
    body: '@flowkit 复盘 #93861',
  };
  const knRep1 = {
    id: 93862,
    kind: 'report',
    from: 'flowkit',
    to: ['#byte-devops'],
    reply_to: 93861,
    ts: 2000,
    body: JSON.stringify({ v: 1, status: 'ok', narrative: '已完成复盘，经验已写入 nmem（memory `17c6197e-b76c`），已闭环。', notes: ['tools: nmem=0'] }),
  };
  const knRep2 = {
    id: 93863,
    kind: 'report',
    from: 'flowkit',
    to: ['#byte-devops'],
    reply_to: 93861,
    ts: 3000,
    body: JSON.stringify({ v: 1, status: 'ok', narrative: '复盘已完成，已写入 nmem（memory `17c6197e-b76c`），已闭环。', notes: ['tools: nmem=0'] }),
  };
  const knTodos = extractAutoTodos([knRoot, knRep1, knRep2], [], new Set());
  assert.equal(knTodos.some(t => t.id === '93861:knowledge'), false);

  // 3. Read-only scheduler loop (>=4 reports + >=2 scheduler dispatches + 只读复核) -> suppressed
  const loopRoot = {
    id: 88078,
    kind: 'task',
    from: 'ctl',
    to: ['@e2e'],
    reply_to: 0,
    ts: 1000,
    body: '@e2e 跟进种子节点部署与观测',
  };
  const loopMsgs = [
    loopRoot,
    { id: 95001, kind: 'task', from: 'ops', to: ['@e2e'], reply_to: 88078, ts: 1100, body: '@e2e 跟进 [relay-todo-scheduler id=88078:seed_rollout]' },
    { id: 95002, kind: 'report', from: 'e2e', to: ['#byte-devops'], reply_to: 95001, ts: 1200, body: JSON.stringify({ v: 1, status: 'ok', narrative: '只读复核确认 seed 持续运行，待观测。', notes: [] }) },
    { id: 95003, kind: 'task', from: 'ops', to: ['@e2e'], reply_to: 95002, ts: 1300, body: '@e2e 跟进 [relay-todo-scheduler id=88078:seed_rollout]' },
    { id: 95004, kind: 'report', from: 'e2e', to: ['#byte-devops'], reply_to: 95003, ts: 1400, body: JSON.stringify({ v: 1, status: 'ok', narrative: '只读复核确认 seed 持续运行，待观测。', notes: [] }) },
    { id: 95005, kind: 'report', from: 'e2e', to: ['#byte-devops'], reply_to: 95003, ts: 1500, body: JSON.stringify({ v: 1, status: 'ok', narrative: '只读复核确认 seed 持续运行，待观测。', notes: [] }) },
    { id: 95006, kind: 'report', from: 'e2e', to: ['#byte-devops'], reply_to: 95003, ts: 1600, body: JSON.stringify({ v: 1, status: 'ok', narrative: '只读复核确认 seed 持续运行，待观测。', notes: [] }) },
  ];
  const loopTodos = extractAutoTodos(loopMsgs, [], new Set());
  assert.equal(loopTodos.some(t => t.id === '88078:seed_rollout'), false);

  // 4. Orphan scheduler-dispatched task whose original root fell outside /v1/state
  //    must NEVER spawn a new synthetic root Todo (regression test for Todo mitosis).
  const mitosisMsgs = [
    {
      id: 97572,
      kind: 'task',
      from: 'ops',
      to: ['@e2e'],
      reply_to: 96500, // #96500 fell outside sliding window
      ts: 1000,
      body: '@e2e 跟进 #96500 的种子节点部署与持续消费观测（注意重启更换 consume id）。\n\n[relay-todo-scheduler id=96500:seed_rollout ref=#96500 priority=P1]',
    },
    {
      id: 97580,
      kind: 'report',
      from: 'e2e',
      to: ['#byte-devops'],
      reply_to: 97572,
      ts: 2000,
      body: JSON.stringify({
        v: 1,
        status: 'ok',
        narrative: '**结论**：只读复核确认 seed job 30731 持续运行且 error 0；待观测。',
        notes: [],
      }),
    },
  ];
  const mitosisTodos = extractAutoTodos(mitosisMsgs, [], new Set());
  assert.equal(mitosisTodos.length, 0, 'orphan scheduler task must never clone a new Todo root');

  // 5. mergeTrackedTodos must NOT resurrect a settled `[relay-todo-scheduler` task
  //    back into an `open` Todo when extractAutoTodos already converged/suppressed it.
  const resurrected = mergeTrackedTodos([], {}, mitosisMsgs, [], new Set());
  assert.equal(
    resurrected.filter(t => t.lifecycle === 'open').length,
    0,
    'mergeTrackedTodos must not resurrect settled scheduler tasks as open Todos',
  );
});

test('selectTodoMessages scopes Auto-Todo to the canonical server window and drops cached history', () => {
  const oldThread = [
    {
      id: 100, kind: 'task', from: 'lead', to: ['@flowkit'], reply_to: 0, ts: 1000,
      body: '@flowkit 种子节点部署验证',
    },
    {
      id: 101, kind: 'report', from: 'flowkit', to: ['#byte-devops'], reply_to: 100, ts: 2000,
      body: JSON.stringify({
        v: 1, status: 'ok', narrative: '待观测 pre-merge CI still running',
        notes: ['contract: 0/1 closed (open: x)'],
      }),
    },
  ];
  const revivedRoot = { id: 200, kind: 'task', from: 'lead', to: ['@flowkit'], reply_to: 0, ts: 3000, body: '@flowkit 种子节点部署' };
  const revivedReply = {
    id: 700, kind: 'report', from: 'flowkit', to: ['#byte-devops'], reply_to: 200, ts: 9000,
    body: JSON.stringify({ v: 1, status: 'ok', narrative: '本轮观测待观测', notes: [] }),
  };
  const recent = [
    { id: 600, kind: 'task', from: 'lead', to: ['@flowkit'], reply_to: 0, ts: 8000, body: '@flowkit contract check' },
    {
      id: 601, kind: 'report', from: 'flowkit', to: ['#byte-devops'], reply_to: 600, ts: 8500,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: 'contract open', notes: [] }) +
        '\n```relay-contract\n- [ ] item-recent — pending\n```',
    },
  ];
  const all = [...oldThread, revivedRoot, revivedReply, ...recent];
  const scoped = selectTodoMessages(all, [], 500);
  assert.deepEqual(scoped.map(m => m.id), [200, 700, 600, 601]);
  assert.ok(scoped.some(m => m.id === 200), 'older root of a revived thread must stay for title/ledger context');
  const allTodoIds = extractAutoTodos(all, [], new Set()).map(t => t.id);
  const scopedTodoIds = extractAutoTodos(scoped, [], new Set()).map(t => t.id);
  assert.ok(allTodoIds.some(id => id.startsWith('100:')), `legacy projection sees cached old todo: ${allTodoIds}`);
  assert.ok(!scopedTodoIds.some(id => id.startsWith('100:')), `scoped projection must drop out-of-window thread: ${scopedTodoIds}`);
  assert.ok(scopedTodoIds.includes('600:contract'), `scoped projection keeps in-window contract todo: ${scopedTodoIds}`);
  assert.ok(scopedTodoIds.includes('200:seed_rollout'), `scoped projection keeps revived in-window root: ${scopedTodoIds}`);
  // Active live progress below the boundary keeps its thread.
  const activeScoped = selectTodoMessages(all, [{ task_id: 100, from: 'flowkit' }], 500);
  assert.ok(activeScoped.some(m => m.id === 100), 'active task below floor must stay');
  // A missing/zero windowFrom preserves legacy behavior.
  assert.equal(selectTodoMessages(all, [], 0).length, all.length);
});

test('selectTodoMessages with exact serverWindowIds ignores cached history even when one ancient pinned message drags window_from back', () => {
  const ancientPinned = { id: 137071, kind: 'msg', from: 'flowkit', to: ['#byte-devops'], reply_to: 0, ts: 1000, body: 'pinned notice' };
  const cachedGhostThread = [
    { id: 153659, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: 2000, body: '@se old task' },
    {
      id: 154168, kind: 'report', from: 'se', to: ['#byte-devops'], reply_to: 153659, ts: 2500,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: 'old report', notes: [] }) +
        '\n```relay-contract\n- [ ] old-ghost-item — pending\n```',
    },
  ];
  const liveRoot = { id: 152778, kind: 'task', from: 'lead', to: ['@opencode'], reply_to: 0, ts: 1500, body: '@opencode active root' };
  const liveReply = {
    id: 158298, kind: 'report', from: 'e2e', to: ['#byte-devops'], reply_to: 152778, ts: 9000,
    body: JSON.stringify({ v: 1, status: 'ok', narrative: 'active report', notes: [] }) +
      '\n```relay-contract\n- [ ] real-open-item — pending\n```',
  };
  const all = [ancientPinned, liveRoot, ...cachedGhostThread, liveReply];
  // Without serverWindowIds, window_from=137071 leaks the cached ghost thread #153659.
  const leaky = selectTodoMessages(all, [], 137071);
  assert.ok(leaky.some(m => m.id === 153659));
  // With exact serverWindowIds (only #137071 and #158298 are in /v1/state), #153659 is dropped
  // while #152778 (cached root of in-window #158298) is preserved!
  const exact = selectTodoMessages(all, [], 137071, new Set([137071, 158298]));
  assert.deepEqual(exact.map(m => m.id), [137071, 152778, 158298]);
  const todos = extractAutoTodos(exact, [], new Set());
  assert.ok(todos.some(t => t.id === '152778:contract'), 'keeps real in-window contract todo');
  assert.ok(!todos.some(t => t.id.startsWith('153659:')), 'drops out-of-window cached ghost todo');
});

test('mergeTrackedTodos collapses chained scheduler todos onto the original root (no mitosis)', () => {
  const now = Date.now();
  const rep = (id, replyTo, ts, status = 'ok') => ({
    id, kind: 'report', from: 'e2e', reply_to: replyTo, ts,
    body: JSON.stringify({ v: 1, status, narrative: '本轮观测完成，待观测', notes: [] }),
  });
  const chain = [
    { id: 88078, kind: 'task', from: 'lead', to: ['@e2e'], reply_to: 0, state: 'done', ts: now - 60000, body: '@e2e 种子节点部署验证' },
    rep(88602, 88078, now - 55000),
    {
      id: 94601, kind: 'task', from: 'ops', to: ['@e2e'], reply_to: 88602, state: 'done', ts: now - 50000,
      body: '@e2e 跟进 #88078 的种子节点部署与持续消费观测。 [relay-todo-scheduler id=88078:seed_rollout ref=#88602 priority=P1]',
    },
    rep(95613, 94601, now - 45000),
    {
      id: 95895, kind: 'task', from: 'ops', to: ['@e2e'], reply_to: 95613, state: 'done', ts: now - 40000,
      body: '@e2e 跟进 #94601 的种子节点部署与持续消费观测。 [relay-todo-scheduler id=94601:seed_rollout ref=#95613 priority=P1]',
    },
    rep(96154, 95895, now - 35000),
    {
      id: 97455, kind: 'task', from: 'ops', to: ['@e2e'], reply_to: 96154, state: 'done', ts: now - 30000,
      body: '@e2e 跟进 #95895 的种子节点部署与持续消费观测。 [relay-todo-scheduler id=95895:seed_rollout ref=#96154 priority=P1]',
    },
    rep(98708, 97455, now - 25000, 'timeout'),
  ];
  const merged = mergeTrackedTodos([], {}, chain, [], new Set());
  assert.deepEqual(merged.map(t => t.id), ['88078:seed_rollout']);
  assert.equal(merged[0].rootId, 88078);
  assert.notEqual(merged[0].lifecycle, 'done');
});

test('quoted historical awaiting in completed report #112346/#113248 never triggers continuation todo', () => {
  const narrative112346 =
    'Merged and deployed. PR #28 (`fe-image-input` @ `32dcadf`) is merged as `50e2744` on `origin/master`; web dist is live on cc/cc2/racknerd.\n\n' +
    '## Why execution was interrupted\n\n' +
    '- After #110353, the previous session\'s report ended "awaiting round-2 review before opening the MR/merge" with no `relay-wait`/successor binding, so the thread went idle.\n\n' +
    '## What I did\n\n' +
    '1. Merged PR #28 and deployed web/dist.';

  // 1. Continuation detector ignores retrospective section + quoted past-tense awaiting.
  assert.equal(detectPendingContinuation(narrative112346).pending, false);

  // 2. Quoted awaiting even outside a retrospective heading is ignored.
  assert.equal(
    detectPendingContinuation('Summary: the previous session ended "awaiting round-2 review" and is now merged.').pending,
    false,
  );

  // 3. Trained todo-value small model ALSO suppresses it even if fed the quoted evidence directly.
  const verdict = scoreTodoValue({
    category: 'continuation',
    priority: 'P1',
    evidence: 'The previous session\'s report ended "awaiting round-2 review before opening the MR/merge"',
    latestNarrative: narrative112346,
    reportCount: 3,
    hasActiveRelayWait: false,
    hasSchedulerLoop: false,
  });
  assert.equal(verdict.actionable, false, `expected model suppress, got ${JSON.stringify(verdict)}`);

  // 4. End-to-end extractAutoTodos emits zero continuation todo for #112346.
  const now = Date.now();
  const msgs = [
    { id: 109384, kind: 'task', from: 'lead', to: ['@opendesign'], reply_to: 0, state: 'done', ts: now - 10000, body: '@opendesign add image input' },
    { id: 112346, kind: 'report', from: 'opendesign', reply_to: 109384, state: 'done', ts: now - 5000, body: JSON.stringify({ v: 1, status: 'ok', narrative: narrative112346, notes: [] }) },
  ];
  const todos = extractAutoTodos(msgs, [], new Set());
  assert.equal(todos.filter(t => t.category === 'continuation').length, 0, JSON.stringify(todos));

  // 5. Real present-tense pending continuation still fires.
  assert.equal(detectPendingContinuation('Waiting for pre-merge CI to turn green, then will merge and deploy.').pending, true);

  // 6. Read-only seed_rollout recheck mentioning unrelated "失败" (#109713 / 88078)
  //    must converge and be suppressed by the todo-value small model.
  const seedVerdict = scoreTodoValue({
    category: 'seed_rollout',
    priority: 'P1',
    evidence: '只读复核 #88078 host18 6510 种子节点：无新部署，同机生产 producer 29859 仍每约 5 分钟失败 24 个 task。',
    latestNarrative: '**结论**：只读复核 #88078 host18 6510 种子节点：仍为 SCM 1.1.0.8519；无新部署、无 job 重提交；同机生产 producer 29859 仍每约 5 分钟失败 24 个 task。',
    reportCount: 3,
    hasActiveRelayWait: false,
    hasSchedulerLoop: true,
  });
  assert.equal(seedVerdict.actionable, false, `expected readonly seed recheck suppressed, got ${JSON.stringify(seedVerdict)}`);
  assert.equal(seedVerdict.reason, 'readonly_recheck_converged');
});

test('harvest-todo-feedback classifies settled scheduler outcomes into anonymized training rows', async () => {
  const { classifyOutcomePayload, harvestStateFeedback } = await import('../auto-ui/harvest-todo-feedback.mjs');
  assert.equal(classifyOutcomePayload(JSON.stringify({ status: 'ok', narrative: '结论：本轮是一次假阳性续跑，没有新代码改动。' })).label, 0);
  assert.equal(classifyOutcomePayload(JSON.stringify({ status: 'ok', narrative: '已修复并推送到 origin/main，测试全部通过。' })).label, 1);

  const state = {
    messages: [
      { id: 100, kind: 'report', from: 'opendesign', body: JSON.stringify({ status: 'ok', narrative: 'Merged and deployed. PR #28 is merged.' }) },
      { id: 200, kind: 'task', from: 'ops', to: ['@opendesign'], reply_to: 100, body: '@opendesign continue\n\n[relay-todo-scheduler id=100:continuation ref=#100 priority=P1]' },
      { id: 201, kind: 'report', from: 'opendesign', reply_to: 200, body: JSON.stringify({ status: 'ok', narrative: '结论：假阳性续跑，无代码改动。' }) },
    ],
  };
  const rows = harvestStateFeedback(state);
  assert.equal(rows.length, 1);
  assert.equal(rows[0].label, 0);
  assert.equal(rows[0].category, 'continuation');
  assert.equal(rows[0].x.length, 13);
});

test('mergeTrackedTodos evicts out-of-window historical trackedTodos instead of showing ghost queued items', () => {
  const now = Date.now();
  const tracked = {
    // Old historical follow-up whose taskId rolled out of /v1/state window: must NOT show as queued.
    '65000:continuation': {
      id: '65000:continuation', rootId: 65000, category: 'continuation', label: '待续跑',
      priority: 'P1', agent: 'flowkit', title: '#65000 old todo', evidence: 'old',
      suggestedPrompt: '@flowkit old', taskId: 65001, ts: now - 3600_000,
    },
    // Freshly clicked (<60s) optimistic follow-up before next poll arrives: stays queued.
    '113500:e2e': {
      id: '113500:e2e', rootId: 113500, category: 'e2e', label: 'E2E',
      priority: 'P1', agent: 'e2e', title: '#113500 fresh todo', evidence: 'fresh',
      suggestedPrompt: '@e2e fresh', taskId: 113501, ts: now - 5_000,
    },
  };
  const windowMsgs = [
    { id: 113400, kind: 'task', from: 'lead', to: ['@e2e'], state: 'done', reply_to: 0, ts: now - 20_000, body: '@e2e check' },
  ];
  const merged = mergeTrackedTodos([], tracked, windowMsgs, [], new Set());
  assert.deepEqual(merged.map(t => [t.id, t.lifecycle]), [['113500:e2e', 'queued']]);
});

test('mergeTrackedTodos does not mark FAIL checklist audit report (#113207) as done', () => {
  const now = Date.now();
  const msgs = [
    { id: 103753, kind: 'task', from: 'lead', to: ['@e2e'], state: 'done', reply_to: 0, ts: now - 50000, body: '@e2e analyze SLA' },
    { id: 113158, kind: 'task', from: 'lead', to: ['@opencode'], state: 'done', reply_to: 103753, ts: now - 20000, body: '@opencode 对照 #103753 原始需求做回归对比' },
    {
      id: 113207, kind: 'report', from: 'opencode', reply_to: 113158, state: 'done', ts: now - 10000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '**结论：本轮判定仍为 FAIL。**\n```text\nPASS  r1-ok\nFAIL  r2-five-day-query-success — missing 12-24/25\n```',
        notes: [],
      }),
    },
  ];
  const merged = mergeTrackedTodos([], {}, msgs, [], new Set());
  const item = merged.find(t => t.id === '103753:context_drift');
  assert.ok(item, 'FAIL audit must remain visible');
  assert.equal(item.lifecycle, 'open', 'FAIL checklist audit must not be marked done');
});

test('truncated JSON report never leaks trace into continuation closure and preserves timeout status', () => {
  const now = Date.now();
  // Mirrors live #113257: /v1/state truncated mid-trace; trace contains an older
  // future-tense phrase ("本地测试通过后，发布cdn 种子机器。"), while narrative is cleanly closed.
  const truncOk = '{"v":1,"status":"ok","narrative":"结论：`#107638` 的第 3 项已在当前 `origin/main` 上完成并推送，不需要新提交，也不需要 `relay-wait`。","trace":["+12s | 本地测试通过后，发布cdn 种子机器。","+14s | truncated';
  const msgsOk = [
    { id: 107638, kind: 'task', from: 'lead', to: ['@flowkit'], state: 'done', reply_to: 0, ts: now - 60_000, body: '@flowkit check 8558' },
    { id: 113157, kind: 'task', from: 'ops', to: ['@flowkit'], state: 'done', reply_to: 107638, ts: now - 30_000, body: '@flowkit 继续 #107638\n\n[relay-todo-scheduler id=107638:continuation ref=#107638 priority=P1]' },
    { id: 113257, kind: 'report', from: 'flowkit', reply_to: 113157, state: 'done', ts: now - 10_000, body: truncOk },
  ];
  const mergedOk = mergeTrackedTodos([], {}, msgsOk, [], new Set());
  const itemOk = mergedOk.find(t => t.id === '107638:continuation');
  assert.ok(itemOk, 'recent done continuation should be present');
  assert.equal(itemOk.lifecycle, 'done', 'truncated trace must not reopen a cleanly closed continuation');

  // Truncated JSON with status=timeout must preserve failed lifecycle instead of defaulting to ok.
  const truncTimeout = '{"v":1,"status":"timeout","chip":"timed out","narrative":"partial work","trace":["+3300s | cut';
  const msgsTimeout = [
    { id: 109384, kind: 'task', from: 'lead', to: ['@opendesign'], state: 'done', reply_to: 0, ts: now - 60_000, body: '@opendesign fix ui' },
    { id: 110100, kind: 'task', from: 'ops', to: ['@opendesign'], state: 'done', reply_to: 109384, ts: now - 30_000, body: '@opendesign 继续 #109384\n\n[relay-todo-scheduler id=109384:continuation ref=#109384 priority=P1]' },
    { id: 110141, kind: 'report', from: 'opendesign', reply_to: 110100, state: 'done', ts: now - 10_000, body: truncTimeout },
  ];
  const mergedTimeout = mergeTrackedTodos([], {}, msgsTimeout, [], new Set());
  const itemTimeout = mergedTimeout.find(t => t.id === '109384:continuation');
  assert.ok(itemTimeout);
  assert.equal(itemTimeout.lifecycle, 'failed', 'truncated timeout report must preserve failed lifecycle');
});

test('mergeTrackedTodos drops orphaned done scheduler clones and enforces 4h done retention', () => {
  const now = Date.now();
  const msgs = [
    // Orphaned Dec 28 seed_rollout mitosis clone: root #97453 is NOT in window
    {
      id: 98742, kind: 'task', from: 'ops', to: ['@e2e'], state: 'done', reply_to: 98397, ts: now - 30 * 60_000,
      body: '@e2e 跟进 #97453 的种子节点部署与持续消费观测。\n\n[relay-todo-scheduler id=97453:seed_rollout ref=#98397 priority=P1]',
    },
    { id: 98750, kind: 'report', from: 'e2e', reply_to: 98742, state: 'done', ts: now - 25 * 60_000, body: JSON.stringify({ v: 1, status: 'ok', narrative: '全量验收通过' }) },
    // In-window done follow-up older than 4h should expire
    { id: 108580, kind: 'task', from: 'lead', to: ['@opendesign'], state: 'done', reply_to: 0, ts: now - 10 * 3600_000, body: '@opendesign check perms' },
    {
      id: 110191, kind: 'task', from: 'ops', to: ['@opendesign'], state: 'done', reply_to: 108580, ts: now - 5 * 3600_000,
      body: '@opendesign 检查 #108580 权限阻塞\n\n[relay-todo-scheduler id=108580:permission ref=#108580 priority=P0]',
    },
    { id: 110264, kind: 'report', from: 'opendesign', reply_to: 110191, state: 'done', ts: now - 5 * 3600_000, body: JSON.stringify({ v: 1, status: 'ok', narrative: '权限已获批' }) },
  ];
  const merged = mergeTrackedTodos([], {}, msgs, [], new Set());
  assert.deepEqual(merged, [], 'orphaned done scheduler clones and >4h done todos must be dropped');
});

test('mergeTrackedTodos deduplicates identical open contract items across sibling threads (invNoDuplicateContractTodos)', () => {
  const now = Date.now();
  const msgs = [
    { id: 135374, kind: 'task', from: 'opencode', to: ['@e2e'], state: 'done', reply_to: 0, ts: now - 30_000, body: '@e2e retest' },
    {
      id: 135375, kind: 'report', from: 'e2e', reply_to: 135374, state: 'done', ts: now - 25_000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-contract\n- [ ] deploy-and-3h-retest — pending\n```' }),
    },
    { id: 135892, kind: 'task', from: 'opencode', to: ['@e2e'], state: 'done', reply_to: 0, ts: now - 15_000, body: '@e2e retest' },
    {
      id: 135893, kind: 'report', from: 'e2e', reply_to: 135892, state: 'done', ts: now - 10_000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-contract\n- [ ] deploy-and-3h-retest — pending\n```' }),
    },
  ];
  const raw = extractAutoTodos(msgs, [], new Set());
  const merged = mergeTrackedTodos(raw, {}, msgs, [], new Set());
  const contractTodos = merged.filter(t => t.category === 'contract');
  assert.equal(contractTodos.length, 1, 'duplicate open contract item deploy-and-3h-retest must collapse to 1 canonical Todo');
});

test('mergeTrackedTodos marks relay-wait parked contract Todos as waiting and active child runs as running', () => {
  const now = Date.now();
  const msgs = [
    // Thread 1: contract open, but latest report parked a relay-wait timer -> waiting
    { id: 135660, kind: 'task', from: 'opencode', to: ['@e2e'], state: 'done', reply_to: 0, ts: now - 30_000, body: '@e2e check gate' },
    {
      id: 135788, kind: 'report', from: 'e2e', reply_to: 135660, state: 'done', ts: now - 20_000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '等待 18:05 CST 采样窗。\n```relay-wait\ncheck: true\ninterval: 60\n```\n```relay-contract\n- [ ] gate-runtime-acceptance — waiting\n```',
      }),
    },
    // Thread 2: contract open, and child task #136514 is currently running -> running
    { id: 135668, kind: 'task', from: 'opencode', to: ['@e2e'], state: 'done', reply_to: 0, ts: now - 25_000, body: '@e2e p3 hardening' },
    {
      id: 136486, kind: 'report', from: 'e2e', reply_to: 135668, state: 'done', ts: now - 15_000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-contract\n- [ ] gate-residual-p3-hardening — open\n```' }),
    },
    { id: 136514, kind: 'task', from: 'lead', to: ['@opencode'], state: 'running', reply_to: 136486, ts: now - 5_000, body: '@opencode verify p3' },
  ];
  const raw = extractAutoTodos(msgs, [{ task_id: 136514, from: 'opencode' }], new Set());
  const merged = mergeTrackedTodos(raw, {}, msgs, [{ task_id: 136514, from: 'opencode' }], new Set());
  const tWait = merged.find(t => t.id === '135660:contract');
  const tRun = merged.find(t => t.id === '135668:contract');
  assert.equal(tWait?.lifecycle, 'waiting', 'parked relay-wait contract Todo must show waiting');
  assert.equal(tWait?.dispatchedTaskId, 135788);
  assert.equal(tRun?.lifecycle, 'running', 'Todo with active running child task must show running');
  assert.equal(tRun?.dispatchedTaskId, 136514);
});

test('body_cut previews and failed hydration suppress fail/nmem=0 inference until hydrated', () => {
  const task = { id: 93001, kind: 'task', from: 'lead', to: ['@fd'], reply_to: 0, ts: 1000, body: '@fd 修复 CDN 抖动' };
  const cutFail = {
    id: 93002, kind: 'report', from: 'fd', reply_to: 93001, ts: 2000,
    body_cut: true, body_bytes: 9000,
    body: '{"v":1,"status":"error","narrative":"硬门禁 FAIL rss_ratio 超标"',
  };
  const failedHydration = { ...cutFail, id: 93003, hydration_failed: true };
  const todos = extractAutoTodos([task, failedHydration], [], new Set());
  assert.equal(todos.some(t => t.category === 'knowledge'), false, 'unhydrated report must not fabricate nmem=0');
  assert.equal(todos.some(t => t.lifecycle === 'failed'), false, 'unhydrated report must not infer failure');
  const resolved = mergeTrackedTodos(todos, {}, [task, cutFail], [], new Set());
  assert.equal(resolved.some(t => t.lifecycle === 'failed'), false, 'body_cut report must not render failed');
});
