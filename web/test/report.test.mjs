import test from 'node:test';
import assert from 'node:assert/strict';
import { parseReport, isTimeout } from '../dist/lib/report.js';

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
