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

import { missionDagKey } from '../dist/lib/mission-dag.js';

const C40 = 'c26aa711dc52b4d5f3d9f2c1b7a6e5d4c3b2a190';
const C64 = 'c'.repeat(64);
const D64 = 'd'.repeat(64);

function reportBody(narrative, receipt, extra = {}) {
  return JSON.stringify({ v: 1, status: 'ok', narrative, ...(receipt ? { receipt } : {}), ...extra });
}

test('Relay #155399 scheduled future verdict renders waiting, not fail', () => {
  const narrative = [
    '**状态：全部 8647 soak 编排定时器均已 armed，node00 live 槽未被触碰。下一门禁为 23:05:30/23:10 CST 的旧终判与 8647 bringup。**',
    '- `rss_ratio_max = 1.2363`，远超 1.10 阈值；sawtooth 仍在，23:05:30 旧终判预期 FAIL。',
  ].join('\n');
  const msgs = [
    { id: 154804, kind: 'task', from: 'opencode', reply_to: 0, ts: 1000, body: '8647 soak window coordination' },
    { id: 155399, kind: 'report', from: 'opencode', reply_to: 154804, ts: 2000, body: reportBody(narrative) },
  ];
  const cdn = buildMissionDags(msgs, [])[0];
  const node = cdn.nodes.find((n) => n.msgId === 155399);
  assert.equal(node.verdict, 'waiting', '#155399 expected future FAIL must render waiting');
  assert.equal(cdn.status, 'waiting');
  assert.notEqual(cdn.status, 'blocked');
});

test('receipt verdict drives gates; producer_reported never passes and prose fallback is labeled inferred', () => {
  const base = [
    { id: 1000, kind: 'task', from: 'ops', reply_to: 0, ts: 1000, body: 'auto-plan CDN jitter' },
  ];
  const attested = reportBody('CDN 8647 baton-e2e+cf 回放通过', {
    receipt_type: 'gate_dev', schema_version: 1, source_commit: C40,
    criteria_sha256: C64, artifact_digest: D64,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'baton-e2e+cf',
    attestation: 'readback:cf#1', checks: ['baton-e2e:pass'],
  });
  const okTrack = buildMissionDags([...base, { id: 1001, kind: 'report', from: 'e2e', reply_to: 1000, ts: 2000, body: attested }], [])[0];
  assert.equal(okTrack.nodes.find((n) => n.msgId === 1001).verdict, 'ok');
  assert.equal(okTrack.nodes.find((n) => n.msgId === 1001).verdictSource, 'receipt');
  assert.equal(okTrack.nodes.find((n) => n.msgId === 1001).evidenceDigest, D64);
  assert.equal(okTrack.stages[3].state, 'done');
  assert.match(okTrack.stages[3].detail, /independently_read receipt dddddddd/);

  const producer = reportBody('CDN 8647 baton-e2e+cf PASS', {
    receipt_type: 'gate_dev', schema_version: 1, source_commit: C40,
    criteria_sha256: C64, artifact_digest: D64,
    verification_level: 'producer_reported', producer_principal: 'e2e',
    verdict: 'pass', scope: 'baton-e2e+cf',
  });
  const prodTrack = buildMissionDags([...base, { id: 1002, kind: 'report', from: 'e2e', reply_to: 1000, ts: 2000, body: producer }], [])[0];
  const prodNode = prodTrack.nodes.find((n) => n.msgId === 1002);
  assert.notEqual(prodNode.verdict, 'ok', 'producer_reported must never render PASS');
  assert.equal(prodTrack.stages[3].state, 'active');
  assert.match(prodTrack.stages[3].detail, /producer-reported/);

  // Prose-only fallback (no receipt) is explicitly labeled inferred.
  const prose = reportBody('CDN 8647 baton-e2e+cf 回放通过，smq_mirror 12h 验收通过', null);
  const proseTrack = buildMissionDags([...base, { id: 1003, kind: 'report', from: 'e2e', reply_to: 1000, ts: 2000, body: prose }], [])[0];
  assert.equal(proseTrack.nodes.find((n) => n.msgId === 1003).verdictSource, 'inferred');
  assert.match(proseTrack.stages[3].detail, /inferred/);
  assert.match(proseTrack.stages[4].detail, /inferred/);
});

test('unbound receipt fails closed to unknown and body_cut previews render unknown', () => {
  const base = [
    { id: 1100, kind: 'task', from: 'ops', reply_to: 0, ts: 1000, body: 'auto-plan CDN jitter' },
  ];
  const unbound = reportBody('CDN 8647 baton-e2e PASS source_commit=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', {
    receipt_type: 'gate_dev', schema_version: 1, source_commit: C40,
    criteria_sha256: C64, artifact_digest: D64,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'baton-e2e+cf',
    attestation: 'readback:cf#1',
  });
  const unboundTrack = buildMissionDags([...base, { id: 1101, kind: 'report', from: 'e2e', reply_to: 1100, ts: 2000, body: unbound }], [])[0];
  const n1 = unboundTrack.nodes.find((n) => n.msgId === 1101);
  assert.equal(n1.verdict, 'unknown');
  assert.equal(n1.verdictSource, 'unknown');
  assert.notEqual(unboundTrack.stages[3].state, 'done');
  assert.match(unboundTrack.stages[3].detail, /invalid receipt/);

  const cut = {
    id: 1102, kind: 'report', from: 'e2e', reply_to: 1100, ts: 3000,
    body_cut: true, body_bytes: 9000,
    body: reportBody('CDN 8647 baton-e2e FAIL 硬门禁 FAIL rss_ratio 超标', null),
  };
  const cutTrack = buildMissionDags([...base, cut], [])[0];
  const n2 = cutTrack.nodes.find((n) => n.msgId === 1102);
  assert.equal(n2.verdict, 'unknown', 'body_cut preview must not infer fail before hydration');
  assert.equal(n2.verdictSource, 'unknown');
  assert.equal(cutTrack.stages[3].state, 'pending');
  assert.equal(cutTrack.stages[4].state, 'pending');

  // Hydration failure keeps the node unknown and never fabricates a gate verdict.
  const failedHydration = {
    id: 1103, kind: 'report', from: 'e2e', reply_to: 1100, ts: 3100,
    body_cut: true, hydration_failed: true,
    body: reportBody('CDN 8647 baton-e2e PASS 硬门禁 FAIL', null),
  };
  const hydTrack = buildMissionDags([...base, failedHydration], [])[0];
  const n3 = hydTrack.nodes.find((n) => n.msgId === 1103);
  assert.equal(n3.verdict, 'unknown', 'failed hydration must render unknown');
  assert.equal(n3.verdictSource, 'unknown');
});

test('bounded DAG window flags truncation, keeps total count, and preserves parent edges', () => {
  const msgs = [{ id: 100, kind: 'task', from: 'ops', reply_to: 0, ts: 1000, body: 'auto-plan CDN jitter' }];
  for (let i = 1; i <= 13; i++) {
    msgs.push({
      id: 100 + i, kind: 'report', from: 'fd', reply_to: 99 + i, ts: 1000 + i,
      body: reportBody(`CDN 8647 step ${i}`, null),
    });
  }
  const cdn = buildMissionDags(msgs, [])[0];
  assert.equal(cdn.truncated, true);
  assert.equal(cdn.totalNodes, 14);
  assert.ok(cdn.nodes.length <= 24, 'window stays bounded');
  // Last 12 nodes are 102..113; parent of 102 is 101, preserved via parent closure.
  assert.ok(cdn.nodes.some((n) => n.msgId === 101), 'missing parent must be pulled into bounded window');
  assert.ok(cdn.edges.some((e) => e.from === 101 && e.to === 102), 'parent edge 101->102 must be preserved');
  const first = cdn.nodes.find((n) => n.msgId === 101);
  assert.deepEqual(first.parents, [100], 'out-of-window parent ref stays preserved on node');
});

test('missionDagKey changes when only a node verdict changes (verdict-change repaint)', () => {
  const mk = (narrative) => buildMissionDags([
    { id: 1200, kind: 'task', from: 'ops', reply_to: 0, ts: 1000, body: 'auto-plan CDN jitter' },
    { id: 1201, kind: 'report', from: 'e2e', reply_to: 1200, ts: 2000, body: reportBody(narrative, null) },
  ], []);
  const passTracks = mk('CDN 8647 baton-e2e+cf 回放通过');
  const failTracks = mk('CDN 8647 baton-e2e+cf 硬门禁 FAIL');
  assert.equal(passTracks[0].nodes.length, failTracks[0].nodes.length);
  assert.equal(passTracks[0].latestMsgId, failTracks[0].latestMsgId);
  assert.notEqual(passTracks[0].nodes[1].verdict, failTracks[0].nodes[1].verdict);
  assert.notEqual(missionDagKey(passTracks), missionDagKey(failTracks));
  assert.equal(missionDagKey(passTracks), missionDagKey(mk('CDN 8647 baton-e2e+cf 回放通过')));
});

test('revoked or expired receipts never pass and never fall through to prose', () => {
  const base = [{ id: 1300, kind: 'task', from: 'ops', reply_to: 0, ts: 1000, body: 'auto-plan CDN jitter' }];
  const mkReceipt = (extra) => ({
    receipt_type: 'gate_dev', schema_version: 1, source_commit: C40,
    criteria_sha256: C64, artifact_digest: D64,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'baton-e2e+cf',
    attestation: 'readback:cf#1', ...extra,
  });
  const revoked = reportBody('CDN 8647 baton-e2e+cf 回放通过', mkReceipt({ revoked: true, revoked_by: 'lead' }));
  const tr = buildMissionDags([...base, { id: 1301, kind: 'report', from: 'e2e', reply_to: 1300, ts: 2000, body: revoked }], [])[0];
  assert.equal(tr.nodes.find((n) => n.msgId === 1301).verdict, 'unknown');
  assert.notEqual(tr.stages[3].state, 'done', 'revoked receipt must not pass the gate');

  const expired = reportBody('CDN 8647 baton-e2e+cf 回放通过', mkReceipt({ expires_ts: 1 }));
  const te = buildMissionDags([...base, { id: 1302, kind: 'report', from: 'e2e', reply_to: 1300, ts: 2000, body: expired }], [])[0];
  assert.equal(te.nodes.find((n) => n.msgId === 1302).verdict, 'unknown');
  assert.notEqual(te.stages[3].state, 'done', 'expired receipt must not pass the gate');
  assert.match(te.stages[3].detail, /expired/);

  const timedOut = reportBody('CDN 8647 baton-e2e+cf partial output', mkReceipt({}), { status: 'timeout' });
  const tt = buildMissionDags([...base, { id: 1303, kind: 'report', from: 'e2e', reply_to: 1300, ts: 2000, body: timedOut }], [])[0];
  assert.equal(tt.nodes.find((n) => n.msgId === 1303).verdict, 'unknown');
  assert.notEqual(tt.stages[3].state, 'done', 'pass receipt on a timed-out report must not pass');
});

test('unhydrated newer report blocks stale older gate pass', () => {
  const base = [{ id: 1400, kind: 'task', from: 'ops', reply_to: 0, ts: 1000, body: 'auto-plan CDN jitter' }];
  const older = reportBody('CDN 8647 baton-e2e+cf 回放通过', {
    receipt_type: 'gate_dev', schema_version: 1, source_commit: C40,
    criteria_sha256: C64, artifact_digest: D64,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'baton-e2e+cf',
    attestation: 'readback:cf#1',
  });
  const newer = {
    id: 1402, kind: 'report', from: 'e2e', reply_to: 1400, ts: 3000,
    body_cut: true, body_bytes: 9000, body: '{"v":1,"status":"ok","narrative":"CDN 8647 baton-e2e+cf truncated',
  };
  const tr = buildMissionDags([
    ...base,
    { id: 1401, kind: 'report', from: 'e2e', reply_to: 1400, ts: 2000, body: older },
    newer,
  ], [])[0];
  assert.notEqual(tr.stages[3].state, 'done', 'stale older pass must not survive an unhydrated newer report');
  assert.match(tr.stages[3].detail, /unhydrated/);
});

test('invalid receipt cannot fall through to prose pass and server evidence is authoritative', () => {
  const base = [{ id: 1500, kind: 'task', from: 'ops', reply_to: 0, ts: 1000, body: 'auto-plan CDN jitter' }];
  const prosePass = 'CDN 8647 baton-e2e+cf 回放通过';
  const validReceipt = {
    receipt_type: 'gate_dev', schema_version: 1, source_commit: C40,
    criteria_sha256: C64, artifact_digest: D64,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'baton-e2e+cf',
    attestation: 'readback:cf#1',
  };
  // Missing attestation makes the attested receipt invalid: prose must not rescue it.
  const { attestation: _drop, ...missingAttestation } = validReceipt;
  const invalid = reportBody(prosePass, missingAttestation);
  const t1 = buildMissionDags([...base, { id: 1501, kind: 'report', from: 'e2e', reply_to: 1500, ts: 2000, body: invalid }], [])[0];
  assert.equal(t1.nodes.find((n) => n.msgId === 1501).verdict, 'unknown');
  assert.notEqual(t1.stages[3].state, 'done', 'invalid receipt must not fall through to prose pass');

  const forgedBody = reportBody(prosePass, validReceipt);
  const t2 = buildMissionDags([...base, {
    id: 1502, kind: 'report', from: 'e2e', reply_to: 1500, ts: 3000, body: forgedBody,
    receipt_server: { state: 'unknown', digest: D64 },
  }], [])[0];
  assert.equal(t2.nodes.find((n) => n.msgId === 1502).verdict, 'unknown');
  assert.notEqual(t2.stages[3].state, 'done', 'forged receipt absent from server store must not pass');

  const t3 = buildMissionDags([...base, {
    id: 1503, kind: 'report', from: 'e2e', reply_to: 1500, ts: 4000, body: forgedBody,
    receipt_server: { state: 'revoked', revoked: true, digest: D64, can_pass: false },
  }], [])[0];
  assert.equal(t3.nodes.find((n) => n.msgId === 1503).verdict, 'unknown');
  assert.notEqual(t3.stages[3].state, 'done', 'server-revoked receipt must not pass');
});

test('bounded DAG window keeps an embedded node updated by the newest report', () => {
  const base = [{ id: 1600, kind: 'task', from: 'ops', reply_to: 0, ts: 1000, body: 'auto-plan CDN jitter' }];
  const dagBlock = (nodes) => '```relay-dag\n' + JSON.stringify({ nodes }) + '\n```';
  const nodes = Array.from({ length: 13 }, (_, i) => ({
    id: i + 1, kind: 'experiment', agent: 'fd', summary: `step ${i + 1}`, outcome: 'ok',
  }));
  const msgs = [
    ...base,
    { id: 1601, kind: 'report', from: 'fd', reply_to: 1600, ts: 2000, body: reportBody('CDN 8647 progress ' + dagBlock(nodes), null) },
    { id: 1602, kind: 'report', from: 'fd', reply_to: 1600, ts: 3000, body: reportBody('CDN 8647 update ' + dagBlock([{ id: 1, kind: 'experiment', agent: 'fd', summary: 'updated step 1', outcome: 'ok' }]), null) },
  ];
  const cdn = buildMissionDags(msgs, [])[0];
  assert.equal(cdn.truncated, true);
  assert.ok(cdn.nodes.some((n) => n.id === -1), 'updated embedded node must stay in bounded window');
  assert.equal(cdn.nodes.find((n) => n.id === -1).title, 'updated step 1');
});

test('receipt verdict mapping, binding mismatches, and gate failure branches', () => {
  const base = [{ id: 1700, kind: 'task', from: 'ops', reply_to: 0, ts: 1000, body: 'auto-plan CDN jitter' }];
  const receipt = (over = {}) => ({
    receipt_type: 'gate_dev', schema_version: 1, source_commit: C40,
    criteria_sha256: C64, artifact_digest: D64,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'baton-e2e+cf',
    attestation: 'readback:cf#1', ...over,
  });
  const msg = (id, body, extra = {}) => ({ id, kind: 'report', from: 'e2e', reply_to: 1700, ts: 2000 + id, body, ...extra });
  for (const [verdict, expected] of [['fail', 'fail'], ['waiting', 'waiting'], ['warn', 'warn'], ['unknown', 'unknown']]) {
    const tr = buildMissionDags([...base, msg(1701, reportBody('CDN 8647 baton-e2e+cf', receipt({ verdict })))], [])[0];
    assert.equal(tr.nodes.find((n) => n.msgId === 1701).verdict, expected);
    assert.equal(tr.stages[3].state, verdict === 'fail' ? 'failed' : 'active');
  }
  const mismatchEnvelope = JSON.stringify({
    v: 1, status: 'ok', narrative: 'CDN 8647 baton-e2e+cf 回放通过',
    source_commit: 'a'.repeat(40), receipt: receipt(),
  });
  const trEnv = buildMissionDags([...base, msg(1702, mismatchEnvelope)], [])[0];
  assert.equal(trEnv.nodes.find((n) => n.msgId === 1702).verdict, 'unknown');
  assert.notEqual(trEnv.stages[3].state, 'done');

  const mismatchProse = JSON.stringify({
    v: 1, status: 'ok', narrative: 'CDN 8647 baton-e2e+cf 回放通过 criteria_sha256=' + 'f'.repeat(64),
    receipt: receipt(),
  });
  const trProse = buildMissionDags([...base, msg(1703, mismatchProse)], [])[0];
  assert.notEqual(trProse.stages[3].state, 'done');

  const srvBody = reportBody('CDN 8647 baton-e2e+cf 回放通过', receipt());
  const trSrv = buildMissionDags([...base, msg(1704, srvBody, {
    receipt_server: { state: 'valid', verdict: 'fail', verification_level: 'service_attested', can_pass: false },
  })], [])[0];
  assert.notEqual(trSrv.stages[3].state, 'done');

  const trProdFail = buildMissionDags([...base, msg(1705, reportBody('CDN 8647 baton-e2e+cf', receipt({
    verification_level: 'producer_reported', verifier_principal: '', attestation: '', verdict: 'fail',
  })))], [])[0];
  assert.equal(trProdFail.stages[3].state, 'failed');
  const trProdWait = buildMissionDags([...base, msg(1706, reportBody('CDN 8647 baton-e2e+cf', receipt({
    verification_level: 'producer_reported', verifier_principal: '', attestation: '', verdict: 'waiting',
  })))], [])[0];
  assert.equal(trProdWait.stages[3].state, 'active');

  const trInvalid = buildMissionDags([...base, msg(1707, reportBody('CDN 8647 baton-e2e+cf 回放通过', receipt({
    source_commit: 'deadbeef',
  })))], [])[0];
  assert.notEqual(trInvalid.stages[3].state, 'done');

  const trUnhydrated = buildMissionDags([...base, {
    id: 1708, kind: 'report', from: 'e2e', reply_to: 1700, ts: 3708,
    body_cut: true, body: 'CDN 8647 baton-e2e+cf 回放通过',
  }], [])[0];
  assert.notEqual(trUnhydrated.stages[3].state, 'done');

  const trInferred = buildMissionDags([...base, msg(1709, reportBody('CDN 8647 baton-e2e in progress', null))], [])[0];
  assert.equal(trInferred.stages[3].state, 'active');

  const mirrorReceipt = (over = {}) => receipt({ receipt_type: 'gate_release', scope: 'smq_mirror', ...over });
  const mirror = (id, over, extra = {}) => msg(id, reportBody('CDN 8647 smq_mirror 12h 验收通过', mirrorReceipt(over)), extra);
  const trM1 = buildMissionDags([...base, mirror(1710, {})], [])[0];
  assert.equal(trM1.stages[4].state, 'done');
  const trM2 = buildMissionDags([...base, mirror(1711, { verdict: 'fail' })], [])[0];
  assert.equal(trM2.stages[4].state, 'failed');
  const trM3 = buildMissionDags([...base, mirror(1712, { verdict: 'warn' })], [])[0];
  assert.equal(trM3.stages[4].state, 'active');
  const trM4 = buildMissionDags([...base, mirror(1713, { verification_level: 'producer_reported', verifier_principal: '', attestation: '', verdict: 'fail' })], [])[0];
  assert.equal(trM4.stages[4].state, 'failed');
  const trM5 = buildMissionDags([...base, mirror(1714, { verification_level: 'producer_reported', verifier_principal: '', attestation: '', verdict: 'waiting' })], [])[0];
  assert.equal(trM5.stages[4].state, 'active');
  const trM6 = buildMissionDags([...base, mirror(1715, { attestation: '' })], [])[0];
  assert.equal(trM6.stages[4].state, 'active');
  const trM7 = buildMissionDags([...base, mirror(1716, { revoked: true })], [])[0];
  assert.equal(trM7.stages[4].state, 'active');
  const trM8 = buildMissionDags([...base, mirror(1717, { expires_ts: 1 })], [])[0];
  assert.equal(trM8.stages[4].state, 'active');
  const trM9 = buildMissionDags([...base, {
    id: 1718, kind: 'report', from: 'e2e', reply_to: 1700, ts: 3718,
    body_cut: true, body: 'CDN 8647 smq_mirror 12h 验收通过',
  }], [])[0];
  assert.notEqual(trM9.stages[4].state, 'done');
  const trScope = buildMissionDags([...base, msg(1719, reportBody('CDN 8647 baton-e2e+cf 回放通过', receipt({
    receipt_type: 'benchmark', scope: 'baton-e2e+cf',
  })))], [])[0];
  assert.equal(trScope.stages[3].state, 'done');
});

test('buildMissionDags prefers real rl-feedback-delivery auto-study snapshot with findings and SOTA decision', () => {
  const snapshot = {
    schema_version: 1,
    tracks: [
      {
        topic: 'lvs-stream-event-time-sla',
        title: 'LVS stream event-time SLA',
        status: 'converged',
        owner: 'flowkit-agent',
        outcome: 'pass',
        record_count: 17,
        metric_count: 9,
        decision: 'Iteration 3 converged on seed: 70.33% vs 70.43% (gap 0.10pp).',
        next_action: 'No merge until user GO.',
        score: {
          total: 100,
          max: 100,
          grade: 'A',
          components: [{ id: 'plan', label: 'auto-plan', weight: 15, earned: 15, deductions: [] }],
        },
        findings: [],
        nodes: [
          { id: 1, kind: 'plan', author: 'flowkit', summary: 'Initial plan', parents: [], supersedes: 0 },
          { id: 8, kind: 'convergence', author: 'flowkit', summary: 'Converged 70.33%', parents: [1], supersedes: 0, go_no_go: 'GO' },
        ],
      },
      {
        topic: 'cdn-cpu-mem-jitter',
        title: 'CDN CPU/Mem hourly jitter',
        status: 'experimenting',
        owner: 'opencode',
        outcome: 'fail',
        record_count: 76,
        metric_count: 47,
        decision: 'NO-GO on exp-boundary-pacing-cpu: 40.4 GiB > 16 GiB.',
        next_action: 'Joint Mem+CPU Pareto SOTA convergence.',
        score: {
          total: 84,
          max: 100,
          grade: 'B',
          components: [{ id: 'metrics', label: 'measured metrics', weight: 20, earned: 16, deductions: ['16 metrics failed'] }],
        },
        findings: [
          { id: 'topic.metrics.failed', severity: 'error', title: 'A measured metric failed its threshold', detail: '16 metric rows failed.' },
        ],
        nodes: [
          { id: 1, kind: 'hypothesis', author: 'opencode', summary: 'Pacing hypothesis', parents: [], supersedes: 0 },
          { id: 2, kind: 'experiment', author: 'opencode', summary: 'NO-GO pacing=50', parents: [1], supersedes: 0, go_no_go: 'NO-GO' },
        ],
      },
    ],
  };

  const tracks = buildMissionDags([], [], snapshot);
  const lvs = tracks.find((t) => t.id === 'lvs-stream-event-time-sla');
  const cdn = tracks.find((t) => t.id === 'cdn-jitter');
  const cube = tracks.find((t) => t.id === 'cube-delivery');

  assert.equal(lvs.dataSource, 'rl-delivery');
  assert.equal(lvs.status, 'converged');
  assert.equal(lvs.score.grade, 'A');
  assert.ok(lvs.sotaDecision.includes('70.33%'));

  assert.equal(cdn.dataSource, 'rl-delivery');
  assert.equal(cdn.status, 'blocked');
  assert.equal(cdn.score.grade, 'B');
  assert.equal(cdn.findings[0].severity, 'error');
  assert.ok(cdn.sotaDecision.includes('NO-GO'));

  assert.equal(cube.dataSource, 'task-fallback');
  assert.equal(cube.findings[0].id, 'ledger.missing');
});
