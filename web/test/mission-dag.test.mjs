import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildMissionDags,
  layoutMissionDag,
  renderMissionDagSvg,
  clipDisplayWidth,
} from '../dist/lib/mission-dag.js';

test('buildMissionDags isolates CDN, Cube, and Query-Selection-Cache tracks without cross-track MR leakage', () => {
  const now = 1_798_780_000_000;
  const msgs = [
    { id: 136922, kind: 'task', from: 'ops', reply_to: 0, ts: now - 500_000, body: 'auto-plan CDN CPU & Mem jitter stabilization' },
    { id: 146012, kind: 'task', from: 'fd', reply_to: 136922, ts: now - 400_000, body: 'local baton-e2e+cf cdn-hourly-smoothness replay commit 76549116' },
    { id: 146842, kind: 'report', from: 'e2e', reply_to: 146012, ts: now - 350_000, body: JSON.stringify({ v: 1, status: 'ok', narrative: '本地 baton-e2e+cf cdn-hourly-smoothness 独立回放通过（SHA 76549116）' }) },
    { id: 152244, kind: 'report', from: 'se', reply_to: 136922, ts: now - 200_000, body: JSON.stringify({ v: 1, status: 'ok', narrative: '8647 soak 进行中，发现新硬门禁 FAIL，MR !3290 保持 open，rss_ratio 超标' }) },
    // Cube message mentioning MR !3301 must NOT leak into CDN track
    { id: 152300, kind: 'report', from: 'se', reply_to: 0, ts: now - 150_000, body: JSON.stringify({ v: 1, status: 'ok', narrative: 'Frontier Cube late-bind 修复在 smq_mirror 12h 验收通过，MR !3301 已合入，nmem 已更新' }) },
    { id: 139416, kind: 'report', from: 'e2e', reply_to: 10777, ts: now - 100_000, body: JSON.stringify({ v: 1, status: 'ok', narrative: 'query-selection-cache SOTA 在 smq_mirror 通过验收，auto-study 收敛，无阻塞' }) },
  ];

  const tracks = buildMissionDags(msgs, []);
  const cdn = tracks.find((t) => t.id === 'cdn-jitter');
  const cube = tracks.find((t) => t.id === 'cube-delivery');
  const qsc = tracks.find((t) => t.id === 'query-selection-cache');
  assert.ok(cdn && cube && qsc);

  // Strict cross-track isolation
  assert.equal(cdn.nodes.some((n) => n.msgId === 152300), false, 'Cube #152300 must not leak into CDN track');
  assert.equal(cdn.mrCount, 1, 'CDN mrCount must only count !3290, not Cube !3301');
  assert.equal(cdn.latestMsgId, 152244);
  assert.equal(cdn.stages[0].state, 'done');
  assert.equal(cdn.stages[3].state, 'done');
  assert.equal(cdn.stages[4].state, 'failed');
  assert.equal(cdn.status, 'blocked');

  assert.ok(cube.docUrl && cube.docUrl.includes('Z0hrdsgW0obUhwxOlTdmQCA7y7e'));
  assert.equal(cube.stages[1].state, 'done', 'Cube Branch Dev inferred done when MR/mirror passed');
  assert.equal(cube.stages[4].state, 'done');
  assert.equal(cube.stages[5].state, 'done');

  assert.equal(qsc.stages[2].state, 'done');
  assert.equal(qsc.stages[4].state, 'done');
  assert.equal(qsc.nodes[0].verdict, 'ok', 'negated 无阻塞 must not mark report as fail');
});

test('buildStages recovers non-monotonically when a later mirror PASS supersedes an earlier FAIL', () => {
  const msgs = [
    { id: 136922, kind: 'task', from: 'ops', reply_to: 0, ts: 1000, body: 'auto-plan CDN jitter' },
    { id: 136930, kind: 'report', from: 'e2e', reply_to: 136922, ts: 2000, body: JSON.stringify({ v: 1, status: 'ok', narrative: 'smq_mirror soak 硬门禁 FAIL，rss_ratio 超标' }) },
    { id: 136940, kind: 'report', from: 'e2e', reply_to: 136922, ts: 3000, body: JSON.stringify({ v: 1, status: 'ok', narrative: 'baton-e2e 回放通过，0 failed；smq_mirror 12h 验收通过' }) },
  ];
  const cdn = buildMissionDags(msgs, [])[0];
  assert.equal(cdn.stages[3].state, 'done');
  assert.equal(cdn.stages[4].state, 'done', 'later mirror PASS must recover earlier FAIL');
  assert.equal(cdn.status, 'converged');
});

test('layoutMissionDag handles cycles with bounded width, deduplicates edges, and escapes hostile SVG text', () => {
  const msgs = [
    { id: 10, kind: 'task', from: 'ops', reply_to: 0, ts: 1000, body: 'auto-plan CDN jitter' },
    { id: 12, kind: 'report', from: 'fd', reply_to: 10, ts: 2000, body: JSON.stringify({ v: 1, status: 'ok', narrative: 'design_update CDN <img onerror=alert(1)> rss_ratio FAIL' }) },
    { id: 13, kind: 'report', from: 'fd', reply_to: 12, ts: 3000, body: JSON.stringify({ v: 1, status: 'ok', narrative: 'design_update CDN bounded cap 64 MiB PASS\n```relay-dag\n{"nodes":[{"id":1,"kind":"tla_update","parents":[2],"outcome":"warn","summary":"cyclic node A"},{"id":2,"kind":"design_update","parents":[1],"outcome":"running","summary":"cyclic node B"}]}\n```' }) },
  ];
  const tracks = buildMissionDags(msgs, [{ task_id: 10, from: 'opencode', body: 'running' }]);
  const cdn = tracks[0];
  const cube = tracks[1];

  // Deduplicated edge check: 12->13 should have only ONE edge (supersedes), not both feeds + supersedes
  const edges12to13 = cdn.edges.filter((e) => e.from === 12 && e.to === 13);
  assert.equal(edges12to13.length, 1);
  assert.equal(edges12to13[0].relation, 'supersedes');

  // Cycle safety & bounded width + zero overlap
  const layout = layoutMissionDag(cdn.nodes, cdn.edges);
  assert.ok(layout.width < 2000, `cyclic DAG width must stay bounded, got ${layout.width}`);
  for (let i = 0; i < layout.nodes.length; i++) {
    for (let j = i + 1; j < layout.nodes.length; j++) {
      const a = layout.nodes[i];
      const b = layout.nodes[j];
      const overlaps = a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y;
      assert.equal(overlaps, false);
    }
  }

  // XSS escaping + unique track-scoped marker IDs + empty state
  const svg = renderMissionDagSvg(cdn);
  assert.ok(!svg.includes('<img onerror'), 'hostile HTML must be escaped');
  assert.ok(svg.includes('id="mdag-cdn-jitter-arr"'), 'marker IDs must be scoped per track');
  assert.ok(renderMissionDagSvg(cube).includes('mdag-empty'), 'quiet track must render empty state');

  // CJK display-width clipping
  const clipped = clipDisplayWidth('中文标题非常长用于验证节点框不会溢出到下一列', 20);
  assert.ok(clipped.endsWith('…') && clipped.length <= 12);
});
