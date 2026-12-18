import test from 'node:test';
import assert from 'node:assert/strict';
import { parseReport, legacyReportParts, isTimeout } from '../dist/lib/report.js';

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

test('a legacy text report is split on its markers', () => {
  const raw = '[stopped by operator — partial output]\nThe answer is 42.\n\n--- execution trace (last lines) ---\n+1s -> bash · ls\n+2s <- bash ok 1ms · a.txt\n\n---\ndispatched @velox (depth 1, message #9)';
  const p = legacyReportParts(raw);
  assert.equal(p.chip, 'stopped by operator — partial output');
  assert.equal(p.narrative, 'The answer is 42.');
  assert.deepEqual(p.trace, ['+1s -> bash · ls', '+2s <- bash ok 1ms · a.txt']);
  assert.deepEqual(p.notes, ['dispatched @velox (depth 1, message #9)']);
});

test('a legacy report without markers is just narrative', () => {
  const p = legacyReportParts('plain text report');
  assert.equal(p.chip, '');
  assert.equal(p.narrative, 'plain text report');
  assert.deepEqual(p.trace, []);
  assert.deepEqual(p.notes, []);
});

test('a parenthesised status line is a chip too', () => {
  const p = legacyReportParts('(agent flowkit timed out; last log: eof)\n');
  assert.equal(p.chip, 'agent flowkit timed out; last log: eof');
  assert.equal(p.narrative, '');
});

test('isTimeout also reads a legacy timed-out chip', () => {
  assert.equal(isTimeout('[timed out — partial output]\npartial'), true);
  assert.equal(isTimeout('[stopped by operator — partial output]\nx'), false);
});
