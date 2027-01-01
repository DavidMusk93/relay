import test from 'node:test';
import assert from 'node:assert/strict';
import {
  collectPendingApprovals,
  collectAsyncWakeups,
  parseTaskBrief,
  parseSessionContextHealth,
} from '../dist/lib/operator-view.js';

test('collectPendingApprovals centralizes open relay-approve and review_escalation and drops decided ones', () => {
  const msgs = [
    { id: 100, kind: 'task', from: 'lead', to: ['@flowkit'], reply_to: 0, ts: 1000, body: '@flowkit deploy' },
    {
      id: 101, kind: 'report', from: 'flowkit', reply_to: 100, ts: 2000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: 'Need prod restart.\n```relay-approve\nitem: restart-prod-relayd\ntarget: node-1..3\nscope: rolling restart\nrisks: 3s leader election\n```',
      }),
    },
    // Already decided thread
    { id: 200, kind: 'task', from: 'lead', to: ['@e2e'], reply_to: 0, ts: 1000, body: '@e2e check' },
    {
      id: 201, kind: 'report', from: 'e2e', reply_to: 200, ts: 1500,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: old-approval\ntarget: host1\n```' }),
    },
    { id: 202, kind: 'task', from: 'lead', to: ['@e2e'], reply_to: 201, ts: 1800, body: 'approved, go ahead' },
    // Open escalation
    { id: 300, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: 1000, body: '@se fix' },
    { id: 301, kind: 'review_escalation', from: 'system', reply_to: 300, ts: 2500, body: 'review #300 exceeded 10m SLA' },
  ];

  const pending = collectPendingApprovals(msgs);
  assert.equal(pending.length, 2, 'only undecided approval and escalation should remain');
  assert.equal(pending[0].kind, 'escalation');
  assert.equal(pending[0].msgId, 301);
  assert.equal(pending[1].kind, 'approve');
  assert.equal(pending[1].item, 'restart-prod-relayd');
  assert.equal(pending[1].target, 'node-1..3');
});

test('parseTaskBrief strips machine contract_id preamble into clean goal and metadata pills', () => {
  const raw = '|-   contract_id=contract-fd-8576-fix environment=production scope=deploy-and-3h-retest covers=deploy-and-3h-retest reference_valid=true Deploy 8576 seed and run 3h observation.';
  const brief = parseTaskBrief(raw);
  assert.equal(brief.hasMeta, true);
  assert.equal(brief.contractId, 'contract-fd-8576-fix');
  assert.equal(brief.environment, 'production');
  assert.equal(brief.scope, 'deploy-and-3h-retest');
  assert.equal(brief.goal, 'Deploy 8576 seed and run 3h observation.');
});

test('parseSessionContextHealth classifies healthy, warm, heavy, and cold sessions', () => {
  const cold = parseSessionContextHealth(['session: t109539 (traex)', 'context_fit: fresh (p=0.00, ttl_expired)', 'tokens: thread_in=1.2k cache=0% out=3.1k turns=1']);
  assert.equal(cold?.tier, 'cold');
  assert.match(cold?.summary || '', /ctx cold/);

  const healthy = parseSessionContextHealth(['session: t100 (traex)', 'context_fit: reuse (p=0.91)', 'tokens: thread_in=48k cache=74% out=2k turns=4']);
  assert.equal(healthy?.tier, 'healthy');
  assert.equal(healthy?.cachePct, 74);

  const heavy = parseSessionContextHealth(['session: t200 (traex)', 'context_fit: reuse (p=0.82)', 'tokens: thread_in=320k cache=55% out=8k turns=22']);
  assert.equal(heavy?.tier, 'heavy');
  assert.equal(heavy?.budgetPct, 80);
});

test('collectPendingApprovals syncs with in-task [APPROVED #msgId] tags and optimistic apLocks even across truncated parents', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    // Parent #50 is missing from the state window (truncated); report #501 has relay-approve
    {
      id: 501, kind: 'report', from: 'e2e', reply_to: 50, ts: now - 5000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: tlb-window-v12\ntarget: host-a\n```' }),
    },
    // In-task gate posted canonical [APPROVED #501 · tlb-window-v12]
    {
      id: 502, kind: 'task', from: 'lead', to: ['@e2e'], reply_to: 501, ts: now - 3000,
      body: '@e2e [APPROVED #501 · tlb-window-v12] 操作员已批准「tlb-window-v12」。',
    },
    // Second approval only locked optimistically in apLocks (before server round-trip)
    {
      id: 601, kind: 'report', from: 'se', reply_to: 60, ts: now - 2000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
    // Third approval genuinely open
    {
      id: 701, kind: 'report', from: 'fd', reply_to: 70, ts: now - 1000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: mirror-reset\ntarget: host-c\n```' }),
    },
  ];
  const pending = collectPendingApprovals(msgs, { '601:seed-swap': { mode: 'approve', ts: now - 100 } }, now);
  assert.equal(pending.length, 1, 'both server-approved and locally-locked approvals must clear immediately');
  assert.equal(pending[0].msgId, 701);
  assert.equal(pending[0].taskId, 70, 'taskId must bind to the owning task (reply_to) even when parent #70 is outside state window');
  assert.equal(pending[0].item, 'mirror-reset');
});

test('collectAsyncWakeups surfaces active relay-wait and fan-in watchers and clears settled or running ones', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    // Active relay-wait watcher
    {
      id: 901, kind: 'report', from: 'se', reply_to: 900, ts: now - 60_000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: 'Blocked on @fd; armed watcher.\n```relay-wait\ncheck: git ls-remote origin release-0.0.3\nafter: 120s\ninterval: 60s\ntimeout: 3600s\n```' }),
    },
    // Settled relay-wait watcher (must be excluded)
    {
      id: 911, kind: 'report', from: 'e2e', reply_to: 910, ts: now - 120_000,
      body: '[relay-wait armed for #910] waiting for mirror soak',
    },
    {
      id: 912, kind: 'msg', from: 'system', reply_to: 910, ts: now - 30_000,
      body: '[relay-wait settled for #910] condition met',
    },
    // Active runner supersedes parked wait (must be excluded)
    {
      id: 921, kind: 'report', from: 'fd', reply_to: 920, ts: now - 50_000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '已注册 `relay-wait` 等待 CI' }),
    },
  ];
  const live = [{ task_id: 920, from: 'fd', body: 'running' }];
  const wakeups = collectAsyncWakeups(msgs, live, now);
  assert.equal(wakeups.length, 1);
  assert.equal(wakeups[0].taskId, 900);
  assert.equal(wakeups[0].agent, 'se');
  assert.equal(wakeups[0].kind, 'relay-wait');
  assert.match(wakeups[0].schedule, /after 120s/);
});

import { classifyEvidence, collectEvidenceViews, renderEvidenceCard } from '../dist/lib/operator-view.js';

const EV_COMMIT = 'c26aa711dc52b4d5f3d9f2c1b7a6e5d4c3b2a190';
const EV_CRIT = 'e'.repeat(64);
const EV_DIGEST = 'f'.repeat(64);

test('classifyEvidence models valid, unknown, expired, and revoked evidence states', () => {
  const base = {
    digest: EV_DIGEST, receipt_type: 'gate_release', schema_version: 1,
    source_commit: EV_COMMIT, criteria_sha256: EV_CRIT, artifact_digest: EV_DIGEST,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'smq_mirror',
    attestation: 'readback:cf#1', expires_ts: 2_000_000,
  };
  const valid = classifyEvidence(base, 1_000_000);
  assert.equal(valid.state, 'valid');
  assert.equal(valid.canPass, true);
  assert.match(valid.freshness, /expires in/);

  const expired = classifyEvidence(base, 3_000_000);
  assert.equal(expired.state, 'expired');
  assert.equal(expired.canPass, false);

  const revoked = classifyEvidence({ ...base, revoked: true, revoked_by: 'lead' }, 1_000_000);
  assert.equal(revoked.state, 'revoked');
  assert.match(revoked.reason, /revoked by lead/);
  assert.equal(revoked.canPass, false);

  const unknown = classifyEvidence({ ...base, schema_version: 2, artifact_digest: 'not-hex' }, 1_000_000);
  assert.equal(unknown.state, 'unknown');
  assert.equal(unknown.canPass, false);
  assert.match(unknown.reason, /schema_version/);
});

test('producer_reported evidence cannot pass and views expose principals and digests', () => {
  const views = collectEvidenceViews([{
    digest: EV_DIGEST, receipt_type: 'test', schema_version: 1,
    source_commit: EV_COMMIT, criteria_sha256: EV_CRIT, artifact_digest: EV_DIGEST,
    verification_level: 'producer_reported', producer_principal: 'e2e',
    verdict: 'pass', scope: 'unit',
  }], 1000);
  assert.equal(views.length, 1);
  assert.equal(views[0].state, 'unknown');
  assert.equal(views[0].canPass, false);
  assert.equal(views[0].producerPrincipal, 'e2e');
  assert.equal(views[0].digest, EV_DIGEST);
  assert.equal(views[0].criteriaSha256, EV_CRIT);
});

test('renderEvidenceCard exposes digest, commit, criteria, level, principals, and states', () => {
  const record = {
    digest: EV_DIGEST, receipt_type: 'gate_release', schema_version: 1,
    source_commit: EV_COMMIT, criteria_sha256: EV_CRIT, artifact_digest: EV_DIGEST,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'smq_mirror',
    attestation: 'readback:cf#1', expires_ts: 2_000_000,
  };
  const html = renderEvidenceCard(record, 1_000_000);
  assert.match(html, /ev-valid/);
  assert.match(html, new RegExp(EV_DIGEST));
  assert.match(html, new RegExp(EV_COMMIT));
  assert.match(html, new RegExp(EV_CRIT));
  assert.match(html, /independently_read/);
  assert.match(html, /producer<\/dt><dd>e2e/);
  assert.match(html, /verifier<\/dt><dd>verifier-svc/);
  assert.match(html, /can pass gate/);
  assert.match(html, /expires in/);

  const expired = renderEvidenceCard(record, 3_000_000);
  assert.match(expired, /ev-expired/);
  assert.match(expired, /cannot pass gate/);

  const revoked = renderEvidenceCard({ ...record, revoked: true, revoked_by: 'lead' }, 1_000_000);
  assert.match(revoked, /ev-revoked/);
  assert.match(revoked, /revoked by lead/);

  const unknown = renderEvidenceCard({ ...record, schema_version: 2 }, 1_000_000);
  assert.match(unknown, /ev-unknown/);
  assert.match(unknown, /cannot pass gate/);
});

test('classifyEvidence rejects malformed fields and renderEvidenceCard ignores null', () => {
  const base = {
    digest: EV_DIGEST, receipt_type: 'gate_release', schema_version: 1,
    source_commit: EV_COMMIT, criteria_sha256: EV_CRIT, artifact_digest: EV_DIGEST,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'smq_mirror',
    attestation: 'readback:cf#1',
  };
  const bads = [
    { ...base, receipt_type: 'bad' },
    { ...base, source_commit: 'xyz' },
    { ...base, target_sha: 'xyz' },
    { ...base, criteria_sha256: 'xyz' },
    { ...base, digest: 'xyz', artifact_digest: 'xyz' },
    { ...base, verification_level: 'bad' },
    { ...base, producer_principal: 'bad name!' },
    { ...base, verdict: 'bad' },
    { ...base, scope: '' },
    { ...base, window: 'bad window!' },
    { ...base, expires_ts: -1 },
    { ...base, verifier_principal: '' },
    { ...base, verifier_principal: 'bad name!' },
    { ...base, verifier_principal: 'e2e' },
    { ...base, attestation: '' },
    { ...base, attestation: 'bad\u0001' },
    { ...base, verification_level: 'producer_reported', verifier_principal: 'verifier-svc' },
  ];
  for (const bad of bads) {
    const v = classifyEvidence(bad, 1000);
    assert.equal(v.state, 'unknown', JSON.stringify(bad));
    assert.equal(v.canPass, false);
  }
  assert.equal(renderEvidenceCard(null), '');
});
