import test from 'node:test';
import assert from 'node:assert/strict';
import { parseReport, reportParts, isTimeout } from '../dist/lib/report.js';

test('parseReport reads the structured report body', () => {
  const body = JSON.stringify({ v: 1, status: 'ok', narrative: 'done', trace: ['+1s x'], notes: [] });
  const r = parseReport(body);
  assert.equal(r.status, 'ok');
  assert.equal(r.narrative, 'done');
  assert.deepEqual(r.trace, ['+1s x']);
});

test('a plain text report is not structured', () => {
  assert.equal(parseReport('just text'), null);
  assert.equal(parseReport('{broken json'), null);
  assert.equal(parseReport('{"v":1}'), null, 'a report needs a narrative field');
  assert.equal(parseReport(''), null);
  assert.equal(parseReport(null), null);
});

test('isTimeout reads the status field', () => {
  assert.equal(isTimeout(JSON.stringify({ status: 'timeout', narrative: '' })), true);
  assert.equal(isTimeout(JSON.stringify({ status: 'ok', narrative: 'x' })), false);
  assert.equal(isTimeout('plain text'), false);
});

test('reportParts preserves attached markdown docs', () => {
  const body = JSON.stringify({
    v: 1,
    status: 'ok',
    narrative: 'See docs/reports/a.md',
    docs: [
      { path: 'docs/reports/a.md', content: '# Report A\n\nOK', truncated: false },
      { path: 'bad', content: 123 },
    ],
  });
  const p = reportParts(body);
  assert.equal(p.docs.length, 1);
  assert.equal(p.docs[0].path, 'docs/reports/a.md');
  assert.equal(p.docs[0].content, '# Report A\n\nOK');
});

test('parseReport recovers narrative, status, and chip from byte-truncated report JSON', () => {
  const full = JSON.stringify({
    v: 1,
    status: 'error',
    chip: 'failed: lint',
    narrative: '## Summary\n\n- Fixed `foo.cc` with **PASS**.',
    trace: ['+1s > bash test', '+2s < ok '.repeat(200)],
    notes: ['session: t1'],
  });
  const truncated = full.slice(0, 180);
  const parts = reportParts(truncated);
  assert.equal(parts.chip, 'failed: lint');
  assert.equal(parts.narrative, '## Summary\n\n- Fixed `foo.cc` with **PASS**.');
});

import { validateReceipt, receiptCanPass, receiptIsRevoked, receiptIsExpired } from '../dist/lib/report.js';

const COMMIT40 = 'c26aa711dc52b4d5f3d9f2c1b7a6e5d4c3b2a190';
const CRITERIA64 = 'a'.repeat(64);
const DIGEST64 = 'b'.repeat(64);

test('reportParts exposes typed receipt and preserves unknown report + receipt fields', () => {
  const body = JSON.stringify({
    v: 1, status: 'ok', narrative: 'done',
    receipt: {
      receipt_type: 'gate_dev', schema_version: 1, source_commit: COMMIT40,
      criteria_sha256: CRITERIA64, artifact_digest: DIGEST64,
      verification_level: 'independently_read', producer_principal: 'e2e',
      verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'baton-e2e+cf',
      attestation: 'readback:cf#1', checks: ['baton-e2e:pass'],
      future_extension: { keep: true },
    },
    server_injected: 'keep-me',
  });
  const p = reportParts(body);
  assert.ok(p.receipt);
  assert.equal(p.receipt.receipt_type, 'gate_dev');
  assert.equal(p.receipt.verification_level, 'independently_read');
  assert.deepEqual(p.receipt.future_extension, { keep: true }, 'unknown receipt key must be preserved');
  assert.equal(p.extra.server_injected, 'keep-me', 'unknown report key must be preserved');
  assert.equal(validateReceipt(p.receipt).ok, true);
  assert.equal(receiptCanPass(p.receipt), true);
});

test('producer_reported receipts never satisfy a pass gate and invalid bindings fail closed', () => {
  const producerPass = {
    receipt_type: 'gate_dev', schema_version: 1, source_commit: COMMIT40,
    criteria_sha256: CRITERIA64, artifact_digest: DIGEST64,
    verification_level: 'producer_reported', producer_principal: 'e2e',
    verdict: 'pass', scope: 'baton-e2e+cf',
  };
  const v = validateReceipt(producerPass);
  assert.equal(v.ok, false);
  assert.match(v.errors.join(' '), /producer_reported/);
  assert.equal(receiptCanPass(producerPass), false);

  const attested = { ...producerPass, verification_level: 'service_attested', verifier_principal: 'verifier', attestation: 'sig:abc', verdict: 'fail' };
  const badSchema = validateReceipt({ ...attested, schema_version: 2 });
  assert.equal(badSchema.ok, false);
  const badCommit = validateReceipt({ ...attested, source_commit: 'deadbeef' });
  assert.equal(badCommit.ok, false);
});

test('revoked/expired receipts and non-independent or unattested principals fail closed', () => {
  const base = {
    receipt_type: 'gate_dev', schema_version: 1, source_commit: COMMIT40,
    criteria_sha256: CRITERIA64, artifact_digest: DIGEST64,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'baton-e2e+cf',
    attestation: 'readback:cf#1',
  };
  assert.equal(receiptCanPass(base, 1000), true);
  assert.equal(receiptCanPass({ ...base, expires_ts: 500 }, 1000), false);
  assert.equal(receiptCanPass({ ...base, revoked: true }, 1000), false);
  assert.equal(receiptCanPass({ ...base, revoked_ts: 1 }, 1000), false);
  assert.equal(receiptCanPass({ ...base, verifier_principal: 'e2e ' }, 1000), false);
  assert.equal(receiptCanPass({ ...base, attestation: '' }, 1000), false);
  assert.equal(receiptCanPass({ ...base, attestation: '   ' }, 1000), false);
  assert.equal(receiptCanPass({ ...base, scope: '' }, 1000), false);
  assert.equal(receiptCanPass({ ...base, schema_version: '1' }, 1000), false);
  assert.equal(receiptCanPass({ ...base, expires_ts: -1 }, 1000), false);
  assert.equal(receiptCanPass({ ...base, verifier_principal: 'bad principal!' }, 1000), false);
  assert.equal(receiptCanPass({ ...producerPassShape(), verification_level: 'producer_reported', verifier_principal: 'verifier' }, 1000), false);
});

function producerPassShape() {
  return {
    receipt_type: 'gate_dev', schema_version: 1, source_commit: COMMIT40,
    criteria_sha256: CRITERIA64, artifact_digest: DIGEST64,
    verification_level: 'producer_reported', producer_principal: 'e2e',
    verdict: 'fail', scope: 'baton-e2e+cf',
  };
}

test('receipt validation rejects malformed fields and null values', () => {
  const good = {
    receipt_type: 'gate_dev', schema_version: 1, source_commit: COMMIT40,
    criteria_sha256: CRITERIA64, artifact_digest: DIGEST64,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'baton-e2e+cf',
    attestation: 'readback:cf#1',
  };
  const bads = [
    null, 'x', [],
    { ...good, receipt_type: 'bogus' },
    { ...good, target_sha: 'xyz' },
    { ...good, criteria_sha256: 'xyz' },
    { ...good, artifact_digest: 'xyz' },
    { ...good, verification_level: 'bogus' },
    { ...good, producer_principal: 'bad name!' },
    { ...good, verdict: 'bogus' },
    { ...good, window: 'bad window!' },
    { ...good, verifier_principal: '' },
    { ...good, attestation: 'a'.repeat(513) },
    { ...good, attestation: 'bad\u0001' },
  ];
  for (const bad of bads) {
    assert.equal(validateReceipt(bad).ok, false, `expected invalid receipt: ${JSON.stringify(bad)}`);
  }
  assert.equal(receiptIsRevoked(null), false);
  assert.equal(receiptIsExpired(null), false);
});
