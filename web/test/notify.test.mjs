import test from 'node:test';
import assert from 'node:assert/strict';
import {
  planOrderedNotifications,
  planRaftEventSync,
  computeCommittedEventCursor,
  raftEventNotificationTarget,
  shouldToastInAppCompletion,
  notificationContentKey,
  notificationTag,
  NOTIFY_JOB_COOLDOWN_MS,
  NOTIFY_CONTENT_TTL_MS,
  contentClaimTtlMs,
  contentClaimLive,
  prunePersistedClaims,
  reportSignal,
  operatorPresent,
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
    { id: 105, kind: 'report', from: 'se', reply_to: 90, ts: NOW - 10_000, body: 'pushed 90aa11 second for 90' },
    { id: 102, kind: 'report', from: 'fd', reply_to: 88, ts: NOW - 20_000, body: 'pushed 88bb22 for 88' },
    { id: 103, kind: 'report', from: 'se', reply_to: 90, ts: NOW - 15_000, body: 'pushed 90cc33 first for 90 (superseded by 105)' },
    { id: 102, kind: 'report', from: 'fd', reply_to: 88, ts: NOW - 20_000, body: 'pushed 88bb22 duplicate 102' },
    { id: 104, kind: 'report', from: 'e2e', reply_to: 70, ts: NOW - 86_400_000, body: 'pushed 70ee55 expired yesterday' },
    { id: 101, kind: 'report', from: 'gw', reply_to: 85, ts: NOW - 30_000, body: 'pushed 85dd44 for 85' },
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
    { id: 400, kind: 'report', from: 'opencode', reply_to: 18532, ts: NOW - 4 * MIN, body: 'pushed 400aaaa first report for the thread' },
    { id: 401, kind: 'report', from: 'opencode', reply_to: 18532, ts: NOW - 2 * MIN, body: 'pushed 401bbbb second report for the same thread' },
  ];
  const plan = planOrderedNotifications(msgs, baseOpts({ highWater: 399 }));
  assert.deepEqual(plan.toDeliver.map(x => x.id), [401], 'only the newest report of the thread is pushed');
  assert.equal(plan.toDeliver[0].tag, notificationTag(18532));

  // Same thread, a report arriving after the cooldown is a genuinely new event.
  const later = planOrderedNotifications(
    [{ id: 402, kind: 'report', from: 'opencode', reply_to: 18532, ts: NOW - 1_000, body: 'pushed 402cccc thread moved after the cooldown' }],
    baseOpts({ highWater: 401, notifiedJobs: new Map([['opencode:18532', NOW - NOTIFY_JOB_COOLDOWN_MS - 1]]) }),
  );
  assert.deepEqual(later.toDeliver.map(x => x.id), [402]);
  assert.equal(later.toDeliver[0].tag, 'relay-job-18532', 'the replacement reuses the same OS tag');
});

test('persisted claims suppress repeats across a page reload, including content claims', () => {
  const body = 'pushed 500dddd report body that Relay delivered once';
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
    body: 'pushed 60' + i + ' report ' + i,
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
  const shared = '{"v":1,"status":"ok","narrative":"Status: rebase done, pushed 9a8b7c6"}';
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
  const shared = 'Status: rerun finished, pushed 10d0e1f';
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

// ---------------------------------------------------------------------------
// Value gate: a wake-up must carry a delta or a failure (mailbox #39185).
// The fixtures below are real bodies from the Raft log of 2026-12-24.
// ---------------------------------------------------------------------------

const REAL = {
  // fd, #38288: two real readers started, written, read back, cross-checked.
  delivery:
    '{"v":1,"status":"ok","narrative":"两套真实 FringeDB reader 已在隔离 netns 中启动并完成写入、独立读回与交叉验证，`reader-ready.json` 已通过网关前置校验。"}',
  // flowkit, #36727: dedup conclusion, nothing implemented.
  statusZh:
    '{"v":1,"status":"ok","narrative":"**查重结论**：`#22147` 的严格版本校验与 CLI 输出绑定已在 `origin/main` 落地，本轮不重复实现、不产生新提交。"}',
  // opencode, #38910: fan-in barrier, nothing to compose yet.
  statusFanIn:
    '{"v":1,"status":"ok","narrative":"## 综合状态：0/2 子任务结算，暂无可合成的子任务结果"}',
  // se, #36579: verification only, cites the commit it did not author.
  statusVerify:
    '{"v":1,"status":"ok","narrative":"**Result: report #23957 is verified; no new code change or commit needed.**  The Relay commit 3c143c8620be3b8155d10ad8b7b8f271d91e6253 is already on origin/main."}',
  // velox, #37242: the operator stopped the run — always worth a wake-up.
  failure: '{"v":1,"status":"stopped","chip":"stopped by operator — partial output","narrative":"I have confirmed the trace."}',
  // A stopped report whose prose claims nothing changed still notifies.
  failureQuiet: '{"v":1,"status":"error","narrative":"本轮无产品仓库改动，未产生新提交。"}',
};

test('reportSignal: a delta ships, a restatement does not, a failure always does', () => {
  assert.equal(reportSignal(REAL.delivery), 'delivery');
  assert.equal(reportSignal(REAL.statusZh), 'status');
  assert.equal(reportSignal(REAL.statusFanIn), 'status');
  assert.equal(reportSignal(REAL.statusVerify), 'status');
  assert.equal(reportSignal(REAL.failure), 'failure');
  assert.equal(reportSignal(REAL.failureQuiet), 'failure');
  // A bare "done" carries no delta: the feed shows it, the OS bubble does not.
  assert.equal(reportSignal('done'), 'status');
  assert.equal(reportSignal(''), 'status');
  assert.equal(reportSignal(undefined), 'status');
});

test('planner: a status-only report never notifies but still consumes the watermark', () => {
  const msgs = [
    { id: 201, kind: 'report', from: 'flowkit', reply_to: 40, ts: NOW - 1000, body: REAL.statusZh },
    { id: 202, kind: 'report', from: 'opencode', reply_to: 41, ts: NOW - 900, body: REAL.statusFanIn },
  ];
  const plan = planOrderedNotifications(msgs, baseOpts({ highWater: 200 }));
  assert.deepEqual(plan.toDeliver.map(c => c.id), []);
  // The watermark passes them: the next poll must not resurrect them.
  assert.equal(plan.nextHighWater, 202);
});

test('planner: a suppressed report takes no thread claim, so the real report still fires', () => {
  const msgs = [
    { id: 211, kind: 'report', from: 'se', reply_to: 50, ts: NOW - 2000, body: REAL.statusVerify },
    { id: 212, kind: 'report', from: 'fd', reply_to: 50, ts: NOW - 1000, body: REAL.delivery },
  ];
  const plan = planOrderedNotifications(msgs, baseOpts({ highWater: 210 }));
  assert.deepEqual(plan.toDeliver.map(c => c.id), [212]);
  // ...and the failure class ignores the value gate entirely.
  const failed = planOrderedNotifications(
    [{ id: 213, kind: 'report', from: 'velox', reply_to: 51, ts: NOW - 500, body: REAL.failureQuiet }],
    baseOpts({ highWater: 212 }),
  );
  assert.deepEqual(failed.toDeliver.map(c => c.id), [213]);
});

test('planner: agent-to-agent routing never notifies, even when labelled a report', () => {
  const msgs = [
    { id: 221, kind: 'report', from: 'fd', reply_to: 60, ts: NOW - 1000, body: '@gw Delegated subtask #22361 finished (report #38288, status=ok) by fd.\n\nContinue from report #38288.' },
    { id: 222, kind: 'report', from: 'se', reply_to: 61, ts: NOW - 900, body: '@se [relay-wait settled for #26294] check succeeded in 1200s: reader-ready.json' },
  ];
  const plan = planOrderedNotifications(msgs, baseOpts({ highWater: 220 }));
  assert.deepEqual(plan.toDeliver.map(c => c.id), []);
  assert.equal(plan.nextHighWater, 222);
});

test('reportSignal: an incidental "unknown" deep in the body does not suppress a delivery', () => {
  // The conclusion zone says what shipped; a table row further down still has
  // an open unknown item. Reading the conclusion zone (chip + head) keeps the
  // wake-up, while the whole-body scan would have swallowed it (measured on
  // #37096 / #37729 of the live log).
  const body = JSON.stringify({
    v: 1,
    status: 'ok',
    narrative:
      '已完成 #35144：并行派发 @velox（独立复核）与 @e2e（源主机只读探针），三项契约均以实测证据闭合。\n\n' +
      '**派发与结果**\n\n| item | state |\n| --- | --- |\n| ' + 'x'.repeat(200) + ' | unknown |\n',
  });
  assert.equal(reportSignal(body), 'delivery');
});

// ---------------------------------------------------------------------------
// Delivery gate regression for mailbox #85876: a real delivery report was lost
// with no trace. Two silent-drop gates were responsible in the old policy.
// ---------------------------------------------------------------------------

test('operator presence requires a visible AND focused tab; a visible window behind another app is away', () => {
  assert.equal(operatorPresent(false, true), true, 'visible + focused is presence');
  assert.equal(operatorPresent(false, false), false, 'visible but unfocused window is away');
  assert.equal(operatorPresent(true, true), false, 'hidden tab is away even if focus state says true');
  assert.equal(operatorPresent(true, false), false, 'hidden + unfocused is away');
});

test('a report above an established watermark is delivered after sleep/suspension, not expired at 5 minutes', () => {
  // Same conclusion shape as #85876 (flowkit sharded Kache index report):
  // the value gate must classify it as delivery, and 3h of suspension must not
  // swallow it once the operator returns to a hidden/unfocused tab.
  const body = JSON.stringify({
    v: 1,
    status: 'ok',
    narrative:
      '分区分表考虑过，但**单库分表不解除写锁**。\n\n## 结果\n\n' +
      'Fork 分支 `sharded-index` @ `9d207477c55dc28280e17d34958ac921f4001635`，' +
      'draft PR：<https://github.com/DavidMusk93/kache/pull/1>（base `4009b112`）。\n\n' +
      '32 线程 durable put 提升 2.89x；64 线程提升 3.37x。',
  });
  assert.equal(reportSignal(body), 'delivery');
  const ts = NOW - 3 * 60 * MIN;
  const plan = planOrderedNotifications(
    [{ id: 85876, kind: 'report', from: 'flowkit', reply_to: 84625, ts, body }],
    {
      highWater: 85875,
      now: NOW,
      // no maxAgeMs: an established watermark never expires an unseen report
      jobCooldownMs: 10 * MIN,
      notifiedIds: new Set(),
      notifiedJobs: new Map(),
      notifiedContent: new Map(),
      persisted: {},
      isVisible: false,
    },
  );
  assert.deepEqual(plan.toDeliver.map(x => x.id), [85876], 'suspended report must still deliver on wake');
  assert.deepEqual(plan.suppressed, []);
  // Cold start still consumes the same backlog silently.
  const cold = planOrderedNotifications(
    [{ id: 85876, kind: 'report', from: 'flowkit', reply_to: 84625, ts, body }],
    {
      highWater: -1,
      now: NOW,
      notifiedIds: new Set(),
      notifiedJobs: new Map(),
      notifiedContent: new Map(),
      persisted: {},
      isVisible: false,
    },
  );
  assert.deepEqual(cold.toDeliver, []);
  assert.equal(cold.nextHighWater, 85876);
  assert.ok(cold.suppressed.some(s => s.id === 85876 && s.reason === 'cold-start'));
  // An explicit maxAgeMs option still filters when a caller asks for it.
  const explicit = planOrderedNotifications(
    [{ id: 85876, kind: 'report', from: 'flowkit', reply_to: 84625, ts, body }],
    baseOpts({ highWater: 85875, now: NOW, maxAgeMs: 5 * MIN }),
  );
  assert.deepEqual(explicit.toDeliver, []);
  assert.ok(explicit.suppressed.some(s => s.id === 85876 && s.reason === 'stale'));
});

test('planner reports why a report was suppressed and why the operator-present tab stayed silent', () => {
  const status = '{"v":1,"status":"ok","narrative":"本轮无产品仓库改动，未产生新提交。"}';
  const delivery = '{"v":1,"status":"ok","narrative":"pushed 9a8b7c6d on origin/master"}';
  const msgs = [
    { id: 910, kind: 'report', from: 'flowkit', reply_to: 40, ts: NOW - 1000, body: status },
    { id: 911, kind: 'report', from: 'flowkit', reply_to: 41, ts: NOW - 900, body: delivery },
  ];
  const away = planOrderedNotifications(msgs, baseOpts({ highWater: 909 }));
  assert.deepEqual(away.toDeliver.map(x => x.id), [911]);
  assert.ok(away.suppressed.some(s => s.id === 910 && s.reason === 'status'));
  const present = planOrderedNotifications(msgs, baseOpts({ highWater: 909, isVisible: true }));
  assert.deepEqual(present.toDeliver, []);
  assert.ok(present.suppressed.some(s => s.id === 911 && s.reason === 'visible'));
});

test('planRaftEventSync preserves per-client cursor and never steals events across tabs or blocked permissions', () => {
  const events = [
    { seq: 205, msg_id: 205, reply_to: 102, root_id: 100, from: 'e2e', status: 'ok', summary: 'seed verified' },
    { seq: 201, msg_id: 201, reply_to: 101, root_id: 100, from: 'gw', status: 'ok', summary: 'cube route ready' },
  ];
  const tabA = planRaftEventSync(events, {
    clientCursor: 200,
    present: true,
    alertsOn: true,
    permissionGranted: true,
    notifiedIds: new Set(),
  });
  assert.equal(tabA.shouldServerAck, false);
  assert.equal(tabA.nextClientCursor, 205);
  assert.deepEqual(tabA.toNotify, []);
  assert.deepEqual(tabA.unreadRootIds, [100]);
  assert.deepEqual(tabA.suppressed.map(s => [s.ev.seq, s.reason]), [[201, 'visible'], [205, 'visible']]);

  const tabB = planRaftEventSync(events, {
    clientCursor: 200,
    present: false,
    alertsOn: true,
    permissionGranted: true,
    notifiedIds: new Set(),
  });
  assert.equal(tabB.shouldServerAck, false);
  assert.deepEqual(tabB.toNotify.map(e => e.seq), [201, 205]);
  assert.equal(tabB.nextClientCursor, 205);

  const blocked = planRaftEventSync(events, {
    clientCursor: 200,
    present: false,
    alertsOn: true,
    permissionGranted: false,
    notifiedIds: new Set(),
  });
  assert.equal(blocked.shouldServerAck, false);
  assert.deepEqual(blocked.toNotify, []);
  assert.deepEqual(blocked.suppressed.map(s => s.reason), ['blocked', 'blocked']);
  assert.deepEqual(blocked.unreadRootIds, [100]);
});

// ---------------------------------------------------------------------------
// Important events must not be dropped while internal noise is filtered
// (mailbox #108580: Relay dropped important events, unimportant ones were many).
// ---------------------------------------------------------------------------

test('reportSignal is fail-open: an analytical answer or review finding with no commit keyword is a delivery', () => {
  // Real live body #106023 (e2e answer to "what is metadata miss?") was
  // classified `status` by the old default-to-status gate and never marked
  // unread or notified. It has no commit sha and no "已推送/已修复" marker.
  const analytical = JSON.stringify({
    v: 1,
    status: 'ok',
    narrative:
      '**1. 元数据 miss 是什么**\n\n这里的元数据是每个 block 目录下的 `metadata` 文件，' +
      '不是表 schema、也不是 query-selection-cache/结果缓存。\n\n' +
      '- 文件内容：`offset index + Parquet FileMetaData`，写入见 `src/fringedb/detail/block.cc:1320-1345`。',
  });
  assert.equal(reportSignal(analytical), 'delivery');

  // A delivery report that also has one remaining unknown counter must not be
  // swallowed by the weak "仍为 unknown" marker (#101614).
  const deliveryWithUnknown = JSON.stringify({
    v: 1,
    status: 'ok',
    narrative:
      'MR !1466 已合入 `velox_stream`（merge commit `3dcb9b827839ec245b56878b28cad2112b38e0e3`），' +
      '线上计数器值仍为 unknown。',
  });
  assert.equal(reportSignal(deliveryWithUnknown), 'delivery');

  // A read-only review that reports findings is not a status line.
  const readOnlyFinding = JSON.stringify({
    v: 1,
    status: 'ok',
    narrative: '只读复核：发现 2 个未闭合项，详见下表。',
  });
  assert.equal(reportSignal(readOnlyFinding), 'delivery');

  // A human-decision / authorization request is never suppressed as status,
  // even when the same report says no code changed.
  const decision = JSON.stringify({
    v: 1,
    status: 'ok',
    narrative: '本轮无产品仓库改动；当前等待操作员授权后才能继续发布。',
  });
  assert.equal(reportSignal(decision), 'failure');
  assert.equal(reportSignal('review #12 exceeded the 10m SLA; human decision required.'), 'failure');
});

test('reportSignal suppresses L1 review report shapes in JSON, relay-notes and plain summary forms', () => {
  const shapes = [
    JSON.stringify({ v: 1, status: 'ok', narrative: '## L1 review — report #106515 (task #106406)\n\nVERDICT: FAIL' }),
    JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-notes\nL1 review — report #107647\n\nVERDICT: FAIL' }),
    JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-notes\nreviewer: @opencode\nscope: report\nfindings: none' }),
    JSON.stringify({ v: 1, status: 'ok', narrative: 'Review of report #107688 (task #103581)\n\nVerdict basis' }),
    'L1 review — report #123 (task #45)',
  ];
  for (const body of shapes) {
    assert.equal(reportSignal(body), 'status', `noise report must not notify: ${body.slice(0, 60)}`);
  }
  // A real delivery that merely mentions L1 review deep in the body stays news.
  const real = JSON.stringify({
    v: 1,
    status: 'ok',
    narrative: '已完成并推送 Frontier Cube 路由文档到 origin/main。\n\n' + 'x'.repeat(900) + ' L1 review note',
  });
  assert.equal(reportSignal(real), 'delivery');
});

test('planner delivers review_escalation (human decision required) and suppresses noise events', () => {
  const msgs = [
    { id: 950, kind: 'report', from: 'flowkit', reply_to: 40, ts: NOW - 2000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '## L1 review — report #106515\n\nVERDICT: FAIL' }) },
    { id: 951, kind: 'review_escalation', from: 'system', reply_to: 41, ts: NOW - 1000,
      body: 'review #41 exceeded the 10m SLA (700s waiting, state=queued, owner=unclaimed); human decision required.' },
  ];
  const plan = planOrderedNotifications(msgs, baseOpts({ highWater: 949 }));
  assert.deepEqual(plan.toDeliver.map(x => x.id), [951], 'only the human-decision escalation notifies');
  assert.ok(plan.suppressed.some(s => s.id === 950 && s.reason === 'status'));
});

test('planRaftEventSync gates noise events, keeps review_escalation, and fail-opens analytical reports', () => {
  const events = [
    { seq: 302, msg_id: 302, reply_to: 42, root_id: 200, from: 'flowkit', kind: 'report', status: 'ok',
      summary: '## L1 review — report #301 (task #106406)\n\nVERDICT: FAIL' },
    { seq: 303, msg_id: 303, reply_to: 43, root_id: 201, from: 'flowkit', kind: 'report', status: 'ok',
      summary: '**1. 元数据 miss 是什么** 这是每个 block 目录下的 metadata 文件。' },
    { seq: 304, msg_id: 304, reply_to: 44, root_id: 202, from: 'system', kind: 'review_escalation', status: 'decision',
      summary: 'review #44 exceeded the 10m SLA; human decision required.' },
  ];
  const plan = planRaftEventSync(events, {
    clientCursor: 301,
    present: false,
    alertsOn: true,
    permissionGranted: true,
    notifiedIds: new Set(),
  });
  assert.deepEqual(plan.toNotify.map(e => e.msg_id), [303, 304], 'noise suppressed, analytical + escalation delivered');
  assert.deepEqual(plan.suppressed.map(s => [s.ev.msg_id, s.reason]), [[302, 'status']]);
  assert.deepEqual(plan.unreadRootIds.sort((a, b) => a - b), [201, 202], 'noise root must not become unread');
  assert.equal(plan.shouldServerAck, false);
});

test('computeCommittedEventCursor stops before failed Notification delivery so events are never skipped', () => {
  const events = [
    { seq: 401, msg_id: 401, root_id: 10, from: 'se', kind: 'report', status: 'ok', summary: 'done 1' },
    { seq: 402, msg_id: 402, root_id: 11, from: 'se', kind: 'report', status: 'ok', summary: 'done 2' },
    { seq: 403, msg_id: 403, root_id: 12, from: 'se', kind: 'report', status: 'ok', summary: 'done 3' },
  ];
  // No failures: advances to 403.
  assert.equal(computeCommittedEventCursor(events, 400, new Set()), 403);
  // Failure on 402: commits 401, halts before 402 so 402 and 403 retry on next sync.
  assert.equal(computeCommittedEventCursor(events, 400, new Set([402])), 401);
  // Failure on first event 401: cursor does not advance at all.
  assert.equal(computeCommittedEventCursor(events, 400, new Set([401])), 400);
});

test('planRaftEventSync suppresses stale events, already-read events, and #111743 read-only verification', () => {
  const now = 1_798_612_000_000;
  const maxAgeMs = 15 * 60_000;
  const events = [
    // #111743: read-only verification report (status-only even if fresh)
    {
      seq: 111743, msg_id: 111743, reply_to: 111618, root_id: 108615, from: 'opendesign', kind: 'report', status: 'ok',
      summary: '**结论：`deploy-relay-todo-fix` 已在线上全部满足。核验时，三节点已运行当前版本，因此本轮没有重复重启或改写生产；我只做了只读核验。**',
      ts: now - 10_000,
    },
    // Stale delivery (6.5 hours old): must advance cursor silently without waking operator
    {
      seq: 111744, msg_id: 111744, reply_to: 111619, root_id: 108616, from: 'flowkit', kind: 'report', status: 'ok',
      summary: '已修复并合并 PR #29。',
      ts: now - 6 * 3600_000,
    },
    // Fresh delivery already covered by readMark: must not re-trigger
    {
      seq: 111745, msg_id: 111745, reply_to: 111620, root_id: 108617, from: 'flowkit', kind: 'report', status: 'ok',
      summary: '已修复并推送到 origin/main。',
      ts: now - 30_000,
    },
    // Fresh unread delivery: MUST notify
    {
      seq: 111746, msg_id: 111746, reply_to: 111621, root_id: 108618, from: 'se', kind: 'report', status: 'ok',
      summary: '已修复并合入 MR !3250。',
      ts: now - 20_000,
    },
    // Old unresolved review_escalation: MUST still notify (human decision required)
    {
      seq: 111747, msg_id: 111747, reply_to: 111622, root_id: 108619, from: 'system', kind: 'review_escalation', status: 'decision',
      summary: 'review #111622 exceeded the 10m SLA; human decision required.',
      ts: now - 2 * 3600_000,
    },
  ];
  const plan = planRaftEventSync(events, {
    clientCursor: 111740,
    present: false,
    alertsOn: true,
    permissionGranted: true,
    notifiedIds: new Set(),
    now,
    maxAgeMs,
    readMarks: { 108617: 111745 },
  });
  assert.equal(plan.nextClientCursor, 111747);
  assert.deepEqual(plan.toNotify.map(e => e.seq), [111746, 111747]);
  assert.deepEqual(plan.unreadRootIds.sort((a, b) => a - b), [108618, 108619]);
  assert.deepEqual(
    plan.suppressed.map(s => [s.ev.seq, s.reason]),
    [[111743, 'status'], [111744, 'stale'], [111745, 'read']],
  );
});

test('raftEventNotificationTarget isolates sibling subtasks under the same root_id (#103753)', () => {
  const now = Date.now();
  const siblings = [
    { seq: 114987, msg_id: 114987, reply_to: 114098, root_id: 103753, from: 'se', kind: 'report', status: 'ok', summary: 'r4 done', ts: now - 5000 },
    { seq: 114996, msg_id: 114996, reply_to: 114097, root_id: 103753, from: 'e2e', kind: 'report', status: 'ok', summary: 'r5 done', ts: now - 4000 },
    { seq: 115092, msg_id: 115092, reply_to: 114099, root_id: 103753, from: 'flowkit', kind: 'report', status: 'ok', summary: 'r7 done', ts: now - 3000 },
    { seq: 115192, msg_id: 115192, reply_to: 114972, root_id: 103753, from: 'fd', kind: 'report', status: 'ok', summary: 'MR merged', ts: now - 2000 },
  ];
  const plan = planRaftEventSync(siblings, {
    clientCursor: 114711,
    present: false,
    alertsOn: true,
    permissionGranted: true,
    notifiedIds: new Set(),
    now,
    maxAgeMs: 4 * 3600_000,
    readMarks: {},
  });
  assert.equal(plan.toNotify.length, 4, 'all 4 sibling completions must be queued for delivery');
  const targets = plan.toNotify.map(ev => raftEventNotificationTarget(ev));
  assert.deepEqual(
    targets.map(t => t.tag),
    ['relay-job-114098', 'relay-job-114097', 'relay-job-114099', 'relay-job-114972'],
    'each sibling subtask must get its own OS notification tag so completions never overwrite each other',
  );
  assert.deepEqual(
    targets.map(t => t.jobKey),
    ['se:114098', 'e2e:114097', 'flowkit:114099', 'fd:114972'],
    'jobKey must scope to the subtask rather than the shared root_id',
  );
  assert.ok(targets.every(t => t.rootId === 103753), 'rootId stays anchored for thread-level unread');
});

test('shouldToastInAppCompletion surfaces blocked and off-thread visible completions without spamming', () => {
  assert.equal(shouldToastInAppCompletion('blocked', 114098, 103753, 0), true);
  assert.equal(shouldToastInAppCompletion('blocked', 114098, 103753, 103753), true);
  assert.equal(shouldToastInAppCompletion('visible', 114098, 103753, 0), true);
  assert.equal(shouldToastInAppCompletion('visible', 114098, 103753, 113866), true);
  assert.equal(shouldToastInAppCompletion('visible', 114098, 103753, 114098), false);
  assert.equal(shouldToastInAppCompletion('visible', 114098, 103753, 103753), false);
  for (const r of ['duplicate', 'status', 'stale', 'read']) {
    assert.equal(shouldToastInAppCompletion(r, 114098, 103753, 0), false);
  }
});

test('#10777 regression: operator-stopped empty reports and read-only acks are suppressed while real acceptance still notifies', () => {
  const now = 1_798_715_000_000;
  const events = [
    { seq: 137039, msg_id: 137039, reply_to: 136884, root_id: 10777, from: 'velox', kind: 'report', status: 'ok', summary: '## velox 状态：#136884 / #136904 v11 分配回执已只读复核', ts: now - 5000 },
    { seq: 137041, msg_id: 137041, reply_to: 136904, root_id: 10777, from: 'se', kind: 'report', status: 'ok', summary: '已收到并登记 opencode #136904 的 v11 分配回执，未接触源主机。', ts: now - 4000 },
    { seq: 138073, msg_id: 138073, reply_to: 138041, root_id: 10777, from: 'e2e', kind: 'report', status: 'stopped', summary: '', ts: now - 3000 },
    { seq: 139416, msg_id: 139416, reply_to: 138081, root_id: 10777, from: 'e2e', kind: 'report', status: 'ok', summary: '**结论：query-selection-cache SOTA 在 smq_mirror 通过验收**', ts: now - 1000 },
  ];
  const plan = planRaftEventSync(events, {
    clientCursor: 137000,
    present: false,
    alertsOn: true,
    permissionGranted: true,
    notifiedIds: new Set(),
    now,
    maxAgeMs: 4 * 3600_000,
    readMarks: {},
  });
  assert.equal(plan.toNotify.length, 1, 'only the real SOTA acceptance report should push');
  assert.equal(plan.toNotify[0].msg_id, 139416);
  assert.equal(raftEventNotificationTarget(plan.toNotify[0]).taskId, 138081);
  assert.deepEqual(
    plan.suppressed.map(s => [s.ev.msg_id, s.reason]),
    [[137039, 'status'], [137041, 'status'], [138073, 'status']],
  );
});
