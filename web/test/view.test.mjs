import test from 'node:test';
import assert from 'node:assert/strict';
import {
  cleanTargets,
  subjectOf,
  handoffChainLabel,
  queueAgentDisplay,
  selectVisibleReplies,
  progressStructKey,
  extractSubJobThread,
  expandActiveJobs,
  buildTaskGraph,
  computeBusEdges,
  computeAdaptiveRunBodyHeight,
  shouldRenderRunOutput,
  RUN_LAZY_INITIAL,
  RUN_LAZY_STEP,
  computeRunWindowStart,
  resolveDispatchDuplex,
  isRoutingLine,
  isInternalNoiseMessage,
  filterSignalThreads,
  signalToggleLabel,
  summarizeTaskBoardCard,
  computeAgentWorkingSlots,
  newsReplies,
  latestNewsId,
  selectAttentionItems,
  NavHistory,
} from '../dist/lib/view.js';
import { UxTelemetry } from '../dist/lib/telemetry.js';

test('cleanTargets extracts unique @agent recipients and ignores #channels', () => {
  assert.deepEqual(cleanTargets({ to: ['#byte-devops', '@opencode', '@fd', '@opencode'] }), ['opencode', 'fd']);
  assert.deepEqual(cleanTargets({ to: ['#byte-devops'] }), []);
  assert.deepEqual(cleanTargets({}), []);
  assert.deepEqual(cleanTargets({ to: ['@fd', '@lead', '@se', '@system'] }), ['fd', 'se']);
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

  // Folded feed view: includes latest report #11077 above, and anchors ALL 3 live runs at the bottom.
  const folded = selectVisibleReplies(replies, id => live.has(id), false).map(r => r.id);
  assert.deepEqual(folded, [11077, 11044, 11076, 11080]);

  // Focus view / expanded: completed history chronologically above, live runs anchored at the bottom (never buried in the middle).
  const expanded = selectVisibleReplies(replies, id => live.has(id), true).map(r => r.id);
  assert.deepEqual(expanded, [11045, 11067, 11068, 11077, 11044, 11076, 11080]);
});

test('extractSubJobThread isolates a derived job (#11076) from sibling branches with parent breadcrumbs', () => {
  const msgs = [
    { id: 10777, kind: 'task', from: 'lead', reply_to: 0, body: 'root' },
    { id: 11028, kind: 'review', from: 'agy-dev', reply_to: 10777, body: 'rev' },
    { id: 11044, kind: 'task', from: 'gpt', reply_to: 11028, body: 'sibling live' },
    { id: 11045, kind: 'task', from: 'gpt', reply_to: 11028, body: 'opencode task' },
    { id: 11068, kind: 'msg', from: 'opencode', reply_to: 11045, body: 'cb' },
    { id: 11076, kind: 'task', from: 'gpt', reply_to: 11068, body: 'fd subjob' },
    { id: 11080, kind: 'msg', from: 'gpt', reply_to: 11068, body: 'sibling done' },
    { id: 11099, kind: 'report', from: 'fd', reply_to: 11076, body: 'fd report' },
  ];
  const live = [
    { task_id: 11044, from: 'fd', body: '#11044 · 10s', seq: 1, ts: 1 },
    { task_id: 11076, from: 'fd', body: '#11076 · 5s', seq: 2, ts: 2 },
  ];
  assert.equal(extractSubJobThread(msgs, live, 10777), null, 'top-level root returns null');
  const sub = extractSubJobThread(msgs, live, 11076);
  assert.ok(sub);
  assert.equal(sub.root.id, 11076);
  assert.equal(sub.parentRootId, 10777);
  assert.deepEqual(sub.parentChain, [10777, 11028, 11045, 11068]);
  assert.deepEqual(sub.replies.map(r => r.id), [11099]);
  assert.deepEqual([...sub.progressByTarget.keys()], [11076]);
});

test('expandActiveJobs splits multi-subjob threads into independent queue items', () => {
  const th = {
    root: { id: 10777 },
    progressByTarget: new Map([
      [11044, new Map([['fd', {}]])],
      [11076, new Map([['fd', {}]])],
    ]),
  };
  const items = expandActiveJobs([th]);
  assert.deepEqual(items.map(i => ({ workId: i.workId, rootId: i.rootId, agents: i.agents })), [
    { workId: 11076, rootId: 10777, agents: ['fd'] },
    { workId: 11044, rootId: 10777, agents: ['fd'] },
  ]);
});

test('buildTaskGraph resolves upstream ancestors, current+siblings, and downstream across report hops', () => {
  const msgs = [
    { id: 10777, kind: 'task', from: 'lead', to: ['@fd'], reply_to: 0, body: 'root task' },
    { id: 11028, kind: 'review', from: 'agy-dev', to: ['@gpt'], reply_to: 10777, body: 'gpt review' },
    { id: 11044, kind: 'task', from: 'gpt', to: ['@fd'], reply_to: 11028, depth: 1, body: 'fd parallel' },
    { id: 11045, kind: 'task', from: 'gpt', to: ['@opencode'], reply_to: 11028, depth: 1, body: 'opencode verify' },
    { id: 11067, kind: 'report', from: 'opencode', to: ['#byte-devops'], reply_to: 11045, body: '{"status":"ok"}' },
    { id: 11068, kind: 'msg', from: 'opencode', to: ['@gpt'], reply_to: 11067, depth: 2, body: 'callback to gpt' },
    { id: 11076, kind: 'task', from: 'gpt', to: ['@fd'], reply_to: 11068, depth: 3, body: 'fd fix' },
    { id: 11077, kind: 'report', from: 'gpt', to: ['#byte-devops'], reply_to: 11068, body: '{"status":"ok"}' },
    { id: 11080, kind: 'msg', from: 'gpt', to: ['@opencode'], reply_to: 11077, depth: 3, body: 'opencode followup' },
    { id: 11086, kind: 'report', from: 'opencode', to: ['#byte-devops'], reply_to: 11080, body: '{"status":"ok"}' },
  ];
  const live = [{ task_id: 11076, from: 'fd', body: '#11076 · 10s', seq: 1, ts: 1 }];

  // Centered on #11068: upstream=[10777, 11028, 11045], downstream=[11076 (live), 11080 (done via report #11077)].
  const g68 = buildTaskGraph(msgs, live, 11068);
  assert.ok(g68);
  assert.deepEqual(g68.upstream.map(n => n.id), [10777, 11028, 11045]);
  assert.equal(g68.current.id, 11068);
  assert.deepEqual(g68.downstream.map(n => ({ id: n.id, agent: n.agent, status: n.status })), [
    { id: 11076, agent: 'fd', status: 'live' },
    { id: 11080, agent: 'opencode', status: 'done' },
  ]);

  // Centered on #11076: sibling is #11080 (done), upstream includes #11068.
  const g76 = buildTaskGraph(msgs, live, 11076);
  assert.ok(g76);
  assert.deepEqual(g76.upstream.map(n => n.id), [10777, 11028, 11045, 11068]);
  assert.equal(g76.current.status, 'live');
  assert.deepEqual(g76.siblings.map(n => n.id), [11080]);
  assert.deepEqual(g76.downstream, []);

  // Raft-authoritative `state: "running"` must stay live even when ephemeral live_progress is empty.
  const msgsRunning = [
    { id: 4135, kind: 'task', from: 'lead', to: ['#byte-devops'], reply_to: 0, body: 'root' },
    { id: 11104, kind: 'task', from: 'gpt', to: ['@se'], reply_to: 4135, depth: 1, state: 'running', body: 'se task' },
  ];
  const g104 = buildTaskGraph(msgsRunning, [], 11104);
  assert.ok(g104);
  assert.equal(g104.current.status, 'live');
  const sub104 = extractSubJobThread(msgsRunning, [], 11104);
  assert.ok(sub104);
  assert.equal(sub104.progressByTarget.has(11104), true);
});

test('computeBusEdges routes orthogonal bus strictly in vertical gutter with zero card overlap', () => {
  const parent = { x: 140, y: 60 };
  const children = [
    { pt: { x: 140, y: 100 }, cls: 'st-live to-cur' },
    { pt: { x: 340, y: 100 }, cls: 'st-done to-sib' },
    { pt: { x: 520, y: 100 }, cls: 'st-failed to-sib' },
  ];
  const edges = computeBusEdges(parent, children);
  assert.equal(edges.length, 3);
  for (const e of edges) {
    assert.ok(e.busY > parent.y && e.busY < 100, `busY ${e.busY} must lie strictly between parent.y and child.y`);
  }
  // Straight vertical alignment emits a clean line with no unnecessary curves.
  assert.equal(edges[0].d, 'M 140 60 L 140 100');
  // Lateral children use rounded orthogonal bus routing.
  assert.match(edges[1].d, /^M 140 60 L 140 \d+ Q 140 80 \d+ 80 L \d+ 80 Q 340 80 340 \d+ L 340 100$/);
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

test('computeAdaptiveRunBodyHeight claims empty viewport space below in focus and feed views', () => {
  // Focused view on 1080p: feed 820px tall, run-body starts at 210px -> claims ~562px instead of fixed 340px
  const focused = computeAdaptiveRunBodyHeight({
    feedTop: 100, feedBottom: 920, bodyTop: 310, footHeight: 28,
    focused: true, expanded: false, isLive: true, isLastRun: true,
  });
  assert.equal(focused, 562);

  // Tall 1440p monitor: claims ~982px
  const tall = computeAdaptiveRunBodyHeight({
    feedTop: 100, feedBottom: 1250, bodyTop: 220, footHeight: 28,
    focused: true, expanded: false, isLive: true, isLastRun: true,
  });
  assert.equal(tall, 982);

  // Focused view with long prompt above (bodyTop near bottom): keeps >= 68% viewport floor
  const scrolled = computeAdaptiveRunBodyHeight({
    feedTop: 100, feedBottom: 920, bodyTop: 700, footHeight: 28,
    focused: true, expanded: false, isLive: true, isLastRun: true,
  });
  assert.ok(scrolled >= 550, `expected generous floor, got ${scrolled}`);

  // Expanded state caps cleanly to 1 screen height (viewportCap), never infinite
  assert.equal(computeAdaptiveRunBodyHeight({
    feedTop: 100, feedBottom: 920, bodyTop: 310, footHeight: 28,
    focused: true, expanded: true, isLive: true, isLastRun: true,
  }), 704);

  // Feed view: last run claims empty space below when remaining > baseline
  const feedLast = computeAdaptiveRunBodyHeight({
    feedTop: 100, feedBottom: 920, bodyTop: 240, footHeight: 28,
    focused: false, expanded: false, isLive: true, isLastRun: true,
  });
  assert.equal(feedLast, 632);
});

test('shouldRenderRunOutput only renders execution output the reader can see', () => {
  const base = { hidden: false, occluded: false, panelTop: 400, panelBottom: 600, feedTop: 100, feedBottom: 800 };
  assert.equal(shouldRenderRunOutput(base), true);
  // Offscreen live output is deferred instead of churning the DOM every poll.
  assert.equal(shouldRenderRunOutput({ ...base, panelTop: 1200, panelBottom: 1400 }), false);
  assert.equal(shouldRenderRunOutput({ ...base, panelTop: -500, panelBottom: -300 }), false);
  // A small prefetch margin keeps scrolling smooth without rendering the whole feed.
  assert.equal(shouldRenderRunOutput({ ...base, panelTop: 950, panelBottom: 1100 }), true);
  assert.equal(shouldRenderRunOutput({ ...base, panelTop: 1500, panelBottom: 1700 }), false);
  // Hidden tabs and an open reader/diff overlay defer all output rendering.
  assert.equal(shouldRenderRunOutput({ ...base, hidden: true }), false);
  assert.equal(shouldRenderRunOutput({ ...base, occluded: true }), false);
});

test('computeRunWindowStart mounts latest window first and steps cleanly to full history', () => {
  assert.equal(computeRunWindowStart(RUN_LAZY_INITIAL - 1, RUN_LAZY_INITIAL), 0);
  assert.equal(computeRunWindowStart(RUN_LAZY_INITIAL, RUN_LAZY_INITIAL), 0);
  assert.equal(computeRunWindowStart(180, RUN_LAZY_INITIAL), 180 - RUN_LAZY_INITIAL);
  assert.equal(computeRunWindowStart(180, RUN_LAZY_INITIAL + RUN_LAZY_STEP), 180 - (RUN_LAZY_INITIAL + RUN_LAZY_STEP));
  assert.equal(computeRunWindowStart(180, RUN_LAZY_INITIAL + RUN_LAZY_STEP * 20), 0);
  assert.equal(computeRunWindowStart(180, RUN_LAZY_INITIAL, true), 0);
});

test('resolveDispatchDuplex links outbound dispatch to worker report and return wakeup callback', () => {
  const msgs = [
    { id: 12781, kind: 'task', from: 'gpt', to: ['@flowkit'], reply_to: 12768, state: 'done' },
    { id: 12884, kind: 'task', from: 'flowkit', to: ['@fd'], reply_to: 12781, state: 'done' },
    { id: 12886, kind: 'report', from: 'flowkit', to: ['#byte-devops'], reply_to: 12781, state: 'done' },
    { id: 12980, kind: 'report', from: 'fd', to: ['#byte-devops'], reply_to: 12884, state: 'done', body: JSON.stringify({ v: 1, status: 'ok', narrative: 'FringeDB !1424 merged into velox_stream.' }) },
    { id: 12981, kind: 'msg', from: 'fd', to: ['@flowkit'], reply_to: 12980, state: 'done', body: '@flowkit Delegated subtask #12884 finished' },
  ];
  const info = resolveDispatchDuplex(12886, '@fd', msgs, []);
  assert.equal(info.childId, 12884);
  assert.equal(info.status, 'done');
  assert.equal(info.reportId, 12980);
  assert.equal(info.callbackId, 12981);
  assert.equal(info.callbackTo, 'flowkit');
  assert.match(info.reportSummary, /FringeDB !1424 merged/);
});

test('UxTelemetry tracks viewport-split counts and bounded recent interaction ring buffer', () => {
  const tel = new UxTelemetry();
  tel.track('task_focus', { id: 12884 }, 'desktop');
  tel.track('task_focus', { id: 12980 }, 'mobile');
  tel.track('dispatch_duplex_jump', { childId: 12884 }, 'desktop');
  const s = tel.summary();
  assert.equal(s.totalEvents, 3);
  assert.equal(s.top[0].ev, 'task_focus');
  assert.equal(s.top[0].desktop, 1);
  assert.equal(s.top[0].mobile, 1);
  assert.equal(s.recentCount, 3);
});

// --- routing lines are not operator news (mailbox #39185) -------------------

test('isRoutingLine: delegation callbacks and wait lifecycle are routing', () => {
  const callback = { id: 38289, kind: 'msg', from: 'fd', to: ['@gw'], reply_to: 38288,
    body: '@gw Delegated subtask #22361 finished (report #38288, status=ok) by fd.\n\nContinue from report #38288.' };
  assert.equal(isRoutingLine(callback), true);
  assert.equal(isRoutingLine({ kind: 'msg', body: 'Delegated subtask #10901 finished (report #10905, status=ok)' }), true);
  assert.equal(isRoutingLine({ kind: 'msg', body: '@gpt [Coalesced 2 subtask callbacks for the same thread]\n@x Delegated subtask #1 finished' }), true);
  assert.equal(isRoutingLine({ kind: 'msg', body: '@se [relay-wait settled for #26294] check succeeded in 1200s' }), true);
  assert.equal(isRoutingLine({ kind: 'msg', body: '@gw [relay-wait settled for #35140] wait timed out after 3649s' }), true);
  assert.equal(isRoutingLine({ kind: 'progress', body: '#22361 · running' }), true);
  assert.equal(isRoutingLine({ kind: 'control', body: 'stop 39269' }), true);
  // Ordinary handoffs and reports stay news.
  assert.equal(isRoutingLine({ kind: 'msg', body: '@fd #22361 / #26294：两套隔离 FringeDB reader 已启动并交付' }), false);
  assert.equal(isRoutingLine({ kind: 'report', from: 'fd', body: '{"v":1,"status":"ok","narrative":"两套 reader 已就绪"}' }), false);
  assert.equal(isRoutingLine(null), false);
});

test('latestNewsId: a routing line cannot open a read thread as new', () => {
  const replies = [
    { id: 38288, kind: 'report', from: 'fd', body: '{"v":1,"status":"ok"}' },
    { id: 38289, kind: 'msg', from: 'fd', body: '@gw Delegated subtask #22361 finished (report #38288, status=ok) by fd.' },
  ];
  // The operator read through the report; the callback must not re-raise it.
  assert.equal(latestNewsId(replies), 38288);
  assert.ok(latestNewsId(replies) <= 38288);
  assert.equal(latestNewsId([replies[1]]), 0);
  assert.deepEqual(newsReplies(replies).map(r => r.id), [38288]);
  assert.equal(latestNewsId(null), 0);
});

test('selectAttentionItems keeps at most 3 unresolved items, P0 first then newest', () => {
  const todos = [
    { id: 'a', priority: 'P2', ts: 50, lifecycle: 'open' },
    { id: 'b', priority: 'P0', ts: 10, lifecycle: 'open' },
    { id: 'c', priority: 'P1', ts: 30, lifecycle: 'running' },
    { id: 'd', priority: 'P0', ts: 40, lifecycle: 'open' },
    { id: 'e', priority: 'P0', ts: 90, lifecycle: 'done' },
  ];
  const top = selectAttentionItems(todos, 3);
  assert.deepEqual(top.map(t => t.id), ['d', 'b', 'c']);
  assert.equal(selectAttentionItems(todos, 0).length, 0);
  assert.deepEqual(selectAttentionItems([], 3), []);
});

test('NavHistory supports back/forward across visited tasks, dedupes consecutive entries, and truncates forward branch', () => {
  const h = new NavHistory(4);
  assert.equal(h.canBack(), false);
  assert.equal(h.canForward(), false);
  assert.equal(h.back(), null);

  h.push({ taskId: 101, label: 'first' });
  h.push({ taskId: 101, msgId: 105 });
  assert.equal(h.size(), 1);
  assert.equal(h.current()?.msgId, 105);

  h.push({ taskId: 202 });
  h.push({ taskId: 303 });
  assert.equal(h.canBack(), true);
  assert.equal(h.canForward(), false);
  assert.equal(h.peekBack()?.taskId, 202);

  assert.equal(h.back()?.taskId, 202);
  assert.equal(h.canForward(), true);
  assert.equal(h.peekForward()?.taskId, 303);
  assert.equal(h.back()?.taskId, 101);
  assert.equal(h.canBack(), false);
  assert.equal(h.forward()?.taskId, 202);

  // Pushing a new branch drops forward entry 303
  h.push({ taskId: 404 });
  assert.equal(h.canForward(), false);
  assert.equal(h.peekBack()?.taskId, 202);

  // Bounded capacity
  h.push({ taskId: 505 });
  h.push({ taskId: 606 });
  assert.equal(h.size(), 4);
  assert.equal(h.current()?.taskId, 606);
});

test('isInternalNoiseMessage and filterSignalThreads suppress scheduler/L1 noise without dropping real tasks', () => {
  const realRoot = { id: 100, kind: 'task', from: 'lead', body: '@gw verify cube routing' };
  const schedRoot = { id: 101, kind: 'task', from: 'ops', body: '@e2e follow up [relay-todo-scheduler id=100:seed_rollout]' };
  const l1Rep = { id: 102, kind: 'report', from: 'flowkit', body: JSON.stringify({ v: 1, status: 'ok', narrative: 'L1 review of report #100: clean.' }) };
  const realRep = { id: 103, kind: 'report', from: 'gw', body: JSON.stringify({ v: 1, status: 'ok', narrative: 'Cube routing verified on seed node.' }) };

  assert.equal(isInternalNoiseMessage(realRoot), false);
  assert.equal(isInternalNoiseMessage(schedRoot), true);
  assert.equal(isInternalNoiseMessage(l1Rep), true);
  assert.equal(isInternalNoiseMessage(realRep), false);

  const filtered = filterSignalThreads([{ root: realRoot, replies: [realRep] }, { root: schedRoot, replies: [] }], true);
  assert.equal(filtered.hiddenCount, 1);
  assert.deepEqual(filtered.visible.map(t => t.root.id), [100]);
});

test('signalToggleLabel exposes how many noise threads the Signal filter hides', () => {
  assert.equal(signalToggleLabel(true, 0), 'Signal');
  assert.equal(signalToggleLabel(true, 12), 'Signal · 12');
  assert.equal(signalToggleLabel(false, 12), 'Signal');
});

test('summarizeTaskBoardCard builds subtask status chips and latest verdict/blocker', () => {
  const th = {
    root: { id: 500, kind: 'task', from: 'lead', body: '@gw frontier cube routing' },
    replies: [
      { id: 501, kind: 'task', from: 'gw', to: ['@se'], reply_to: 500, state: 'done', body: '@se check 43 lagging nodes' },
      { id: 502, kind: 'report', from: 'se', reply_to: 501, body: JSON.stringify({ v: 1, status: 'ok', narrative: 'Lag reduced from 120s to 0s.' }) },
      { id: 503, kind: 'task', from: 'gw', to: ['@e2e'], reply_to: 500, state: 'running', body: '@e2e run seed verification' },
      { id: 504, kind: 'task', from: 'ops', to: ['@e2e'], reply_to: 500, state: 'done', body: '@e2e [relay-todo-scheduler id=500:seed_rollout]' },
    ],
  };
  const sum = summarizeTaskBoardCard(th, [{ task_id: 503, from: 'e2e' }]);
  assert.equal(sum.totalSubtasks, 2, 'scheduler noise task must be excluded from subtask chips');
  assert.equal(sum.doneCount, 1);
  assert.deepEqual(sum.subtasks.map(s => [s.id, s.agent, s.status]), [
    [501, 'se', 'done'],
    [503, 'e2e', 'running'],
  ]);
  assert.match(sum.latestVerdict, /Lag reduced/);
  assert.equal(sum.hasBlocker, false);
});

test('computeAgentWorkingSlots aligns strictly with Raft running+owner and drops ghost live_progress', () => {
  const now = 1_798_463_000_000;
  const msgs = [
    { id: 97112, kind: 'task', state: 'running', owner: 'se', reply_to: 96900, to: ['@se'] },
    { id: 99005, kind: 'task', state: 'running', owner: 'se', reply_to: 98708, to: ['@se'] },
    // Released back to queued -> must NOT occupy a working slot even if live_progress lingers
    { id: 98722, kind: 'task', state: 'queued', owner: '', reply_to: 98572, to: ['@se'] },
    // Already finished -> must NOT occupy a working slot even if live_progress lingers
    { id: 99167, kind: 'task', state: 'done', owner: 'se', reply_to: 98708, to: ['@se'] },
  ];
  const liveProgress = [
    { task_id: 97112, from: 'se', ts: now - 5_000 },
    { task_id: 99005, from: 'se', ts: now - 5_000 },
    { task_id: 98722, from: 'se', ts: now - 5_000 },
    { task_id: 99167, from: 'se', ts: now - 5_000 },
  ];
  const slots = computeAgentWorkingSlots(msgs, liveProgress, new Set(), now);
  const seSlots = slots.get('se') || [];
  assert.deepEqual(seSlots.map(s => s.stopId), [97112, 99005]);
});

test('isInternalNoiseMessage recognises L1 review report shapes beyond JSON narrative headings', () => {
  const flowkitHeading = {
    id: 106536, kind: 'report', from: 'flowkit',
    body: JSON.stringify({ v: 1, status: 'ok', narrative: '## L1 review — report #106515 (task #106406, #103628 closure)\n\nVERDICT: FAIL' }),
  };
  const relayNotesL1 = {
    id: 107678, kind: 'report', from: 'opencode',
    body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-notes\nL1 review — report #107647（task #104389）\n\nVERDICT: FAIL' }),
  };
  const relayNotesReviewer = {
    id: 107937, kind: 'report', from: 'opencode',
    body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-notes\nreviewer: @opencode\nscope: report\nfindings: none' }),
  };
  const plainReview = {
    id: 107711, kind: 'report', from: 'opencode',
    body: JSON.stringify({ v: 1, status: 'ok', narrative: 'Review of report #107688 (task #103581)\n\nVerdict basis' }),
  };
  const realDelivery = {
    id: 103273, kind: 'report', from: 'flowkit',
    body: JSON.stringify({ v: 1, status: 'ok', narrative: '已完成并推送 Frontier Cube 路由文档到 origin/main。' }),
  };
  for (const m of [flowkitHeading, relayNotesL1, relayNotesReviewer, plainReview]) {
    assert.equal(isInternalNoiseMessage(m), true, `noise shape missed: #${m.id}`);
  }
  assert.equal(isInternalNoiseMessage(realDelivery), false);
  // L1 review report noise is not "news": it cannot open a read thread as new.
  assert.equal(latestNewsId([{ id: 500, kind: 'report', from: 'flowkit', body: realDelivery.body }, flowkitHeading]), 500);
  assert.deepEqual(newsReplies([{ id: 500, kind: 'report', from: 'flowkit', body: realDelivery.body }, flowkitHeading]).map(r => r.id), [500]);
});

test('computeAgentWorkingSlots releases ghost slots when a running task lease has expired', () => {
  const now = 1_798_500_000_000;
  const msgs = [
    { id: 801, kind: 'task', state: 'running', owner: 'se', reply_to: 0, lease_until_ms: now + 60_000 },
    { id: 802, kind: 'task', state: 'running', owner: 'se', reply_to: 0, lease_until_ms: now - 5_000 },
    { id: 803, kind: 'task', state: 'running', owner: 'velox', reply_to: 0, lease_until_ms: 0 },
  ];
  const live = [
    { task_id: 802, from: 'se', ts: now - 10_000, body: '#802 · stale heartbeat' },
  ];
  const slots = computeAgentWorkingSlots(msgs, live, new Set(), now);
  assert.deepEqual((slots.get('se') || []).map(s => s.stopId), [801], 'expired lease #802 must not hold a ghost working slot');
  assert.deepEqual((slots.get('velox') || []).map(s => s.stopId), [803], 'legacy running task with lease_until_ms=0 remains active');
});

test('buildTaskGraph preserves node timestamps for distributed lineage spans', () => {
  const msgs = [
    { id: 2001, kind: 'task', from: 'lead', to: ['@fd'], reply_to: 0, ts: 1000, body: 'root' },
    { id: 2002, kind: 'task', from: 'fd', to: ['@velox'], reply_to: 2001, ts: 2000, body: 'child' },
    { id: 2003, kind: 'task', from: 'fd', to: ['@e2e'], reply_to: 2001, ts: 3000, body: 'sibling' },
  ];
  const g = buildTaskGraph(msgs, [], 2002);
  assert.ok(g);
  assert.equal(g.current.ts, 2000);
  assert.equal(g.upstream[0].ts, 1000);
  assert.equal(g.siblings[0].ts, 3000);
});
