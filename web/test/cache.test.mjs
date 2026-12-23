import test from 'node:test';
import assert from 'node:assert/strict';
import { isCacheableMessage, mergeMessagesWithCache, RelayBrowserCache } from '../dist/lib/cache.js';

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
  assert.deepEqual(h, { messages: [], docs: 0 });
  cache.putMessages([{ id: 300, kind: 'report', body: 'ok', state: 'done' }]);
  assert.equal(cache.msgMem.get(300).body, 'ok');
  cache.putDoc('doc:a.md', '# A', 'repo');
  assert.equal(cache.getDoc('doc:a.md').content, '# A');
});
