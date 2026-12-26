import test from 'node:test';
import assert from 'node:assert/strict';
import { isCacheableMessage, mergeMessagesWithCache, mergeStateDelta, compactTraceLines, RelayBrowserCache } from '../dist/lib/cache.js';
import { merge } from '../dist/lib/trace.js';

test('isCacheableMessage excludes ephemeral progress/control and body_cut previews', () => {
  assert.equal(isCacheableMessage({ id: 100, kind: 'report', body: 'full' }), true);
  assert.equal(isCacheableMessage({ id: 101, kind: 'task', body: 'prompt' }), true);
  assert.equal(isCacheableMessage({ id: 102, kind: 'progress', body: 'tick' }), false);
  assert.equal(isCacheableMessage({ id: 103, kind: 'task', body: 'cut', body_cut: true }), false);
});

test('mergeMessagesWithCache preserves cached history and upgrades body_cut previews with cached full body', () => {
  const cached = new Map([
    [100, { id: 100, kind: 'task', body: 'older historical task outside state window', state: 'done' }],
    [200, { id: 200, kind: 'task', body: 'full body of task 200 without truncation', state: 'running' }],
  ]);
  const server = [
    { id: 200, kind: 'task', body: 'full body...', body_cut: true, state: 'done' },
    { id: 201, kind: 'report', body: '{"v":1,"status":"ok","narrative":"done"}', state: 'done' },
  ];
  const merged = mergeMessagesWithCache(server, cached);
  assert.deepEqual(merged.map(m => m.id), [100, 200, 201]);
  assert.equal(merged[1].body, 'full body of task 200 without truncation');
  assert.equal(merged[1].body_cut, false);
  assert.equal(merged[1].state, 'done', 'fresh server state must win');
});

test('RelayBrowserCache works cleanly in non-IndexedDB environments (in-memory fallback)', async () => {
  const cache = new RelayBrowserCache();
  const h = await cache.hydrate();
  assert.deepEqual(h, { messages: [], docs: 0, traces: [] });
  cache.putMessages([{ id: 300, kind: 'report', body: 'ok', state: 'done' }]);
  assert.equal(cache.msgMem.get(300).body, 'ok');
  cache.putDoc('doc:a.md', '# A', 'repo');
  assert.equal(cache.getDoc('doc:a.md').content, '# A');

  // Agent execution trace persistence + differential tail merge across reloads
  cache.putTrace('11300:gpt', {
    agent: 'gpt', taskId: 11300, rootId: 11290,
    lines: ['+1s > bash cargo test', '+4s ok · 3.1s', '+5s > read src/main.rs'],
    status: 'working', secs: 5, lastId: 1, closed: false,
  });
  const saved = cache.traceMem.get('11300:gpt');
  assert.ok(saved, 'trace must be persisted in traceMem');
  assert.equal(saved.lines.length, 3);

  // Simulated reload: server only returns latest tail window; merging onto cached trace preserves full history
  const serverTail = ['+5s > read src/main.rs', '+8s > bash git diff'];
  const merged = merge(saved.lines, serverTail);
  assert.deepEqual(merged, [
    '+1s > bash cargo test',
    '+4s ok · 3.1s',
    '+5s > read src/main.rs',
    '+8s > bash git diff',
  ]);
  cache.flushNow();
});

test('compactTraceLines retains 100% of text (>>) and warning (!!) lines when bounding long traces', () => {
  const lines = [
    '+1s >> initial plan and reasoning',
    '+2s !! warning: cache miss detected',
    '+3s > bash step 1',
    '+4s > bash step 2',
    '+5s > bash step 3',
    '+6s >> mid-run conclusion',
    '+7s > bash step 4',
    '+8s > bash step 5',
  ];
  const compacted = compactTraceLines(lines, 5);
  assert.deepEqual(compacted, [
    '+1s >> initial plan and reasoning',
    '+2s !! warning: cache miss detected',
    '+6s >> mid-run conclusion',
    '+7s > bash step 4',
    '+8s > bash step 5',
  ]);
});

test('mergeMessagesWithCache reconciles stale cached running/queued tasks absent from authoritative server state', () => {
  const cached = new Map([
    [11283, { id: 11283, kind: 'task', body: 'older task cached while running', state: 'running', lease_until_ms: 999999 }],
    [11710, { id: 11710, kind: 'msg', body: 'older msg cached while queued', state: 'queued' }],
  ]);
  const server = [
    { id: 13009, kind: 'report', body: '{"v":1,"status":"ok","narrative":"all done"}', state: 'done' },
  ];
  const merged = mergeMessagesWithCache(server, cached);
  assert.equal(merged.find(m => m.id === 11283).state, 'done');
  assert.equal(merged.find(m => m.id === 11283).lease_until_ms, 0);
  assert.equal(merged.find(m => m.id === 11710).state, 'done');
});

test('mergeStateDelta keeps unchanged messages, appends new ones and closes transitioned active tasks', () => {
  const prev = {
    cluster: { term: 1 },
    agents: [{ name: 'fd' }],
    groups: [{ name: 'byte-devops' }],
    messages: [
      { id: 10, kind: 'task', state: 'done', body: 'old' },
      { id: 11, kind: 'task', state: 'running', body: 'active' },
    ],
    live_progress: [],
  };
  const delta = {
    delta: true,
    cluster: { term: 2 },
    agents: [{ name: 'fd' }, { name: 'se' }],
    groups: [{ name: 'byte-devops' }],
    messages: [
      { id: 12, kind: 'report', state: 'done', body: 'new report' },
    ],
    live_progress: [{ task_id: 12 }],
  };
  const merged = mergeStateDelta(prev, delta);
  assert.equal(merged.delta, undefined);
  assert.equal(merged.cluster.term, 2);
  assert.deepEqual(merged.messages.map(m => m.id), [10, 11, 12]);
  assert.equal(merged.messages[1].state, 'done', 'previously active message missing from delta becomes terminal');
  assert.equal(merged.messages[0].body, 'old', 'unchanged messages are preserved');
  assert.deepEqual(merged.live_progress, [{ task_id: 12 }]);

  const stillActive = mergeStateDelta(prev, { delta: true, messages: [{ id: 11, kind: 'task', state: 'running', body: 'active' }] });
  assert.equal(stillActive.messages.find(m => m.id === 11).state, 'running');
});
