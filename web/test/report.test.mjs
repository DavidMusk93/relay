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
