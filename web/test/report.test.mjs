import test from 'node:test';
import assert from 'node:assert/strict';
import { parseReport, reportParts, reportPreviewText, isTimeout, unwrapNestedReportJson } from '../dist/lib/report.js';
import { fmtBody } from '../dist/lib/markdown.js';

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

test('reportPreviewText unwraps report JSON for sidebar and board previews', () => {
  const full = JSON.stringify({ v: 1, status: 'ok', narrative: '## Summary\n\nFixed the phase timeline', trace: ['+1s x'] });
  assert.equal(reportPreviewText(full), '## Summary\n\nFixed the phase timeline');
  const truncated = JSON.stringify({ v: 1, status: 'ok', narrative: '## Summary\n\nTruncated body', trace: ['+1s x '.repeat(80)] }).slice(0, 120);
  assert.match(reportPreviewText(truncated), /^## Summary/);
  assert.equal(reportPreviewText('plain task body'), 'plain task body');
  assert.equal(reportPreviewText('[note]\nplain task body'), '[note]\nplain task body', 'plain text keeps its leading bracket line');
  assert.equal(reportPreviewText(JSON.stringify({ v: 1, status: 'ok', chip: 'failed: lint', narrative: '   ' })), 'failed: lint');
  assert.equal(reportPreviewText(JSON.stringify({ v: 1, status: 'stopped', chip: 'stopped by operator' })), 'stopped by operator');
  assert.equal(reportPreviewText('{"status":"ok","items":[1,2]}'), '{"status":"ok","items":[1,2]}', 'non-report JSON passes through');
  assert.equal(reportPreviewText('{"narrative":"hello","items":[1,2]}'), '{"narrative":"hello","items":[1,2]}', 'narrative-only JSON is not a report');
  assert.equal(reportPreviewText('{"v":1,"type":"chart"}'), '{"v":1,"type":"chart"}', 'non-report v:1 JSON passes through');
  assert.equal(reportPreviewText('{"v":1,"status":"ok","items":[1,2]}'), '{"v":1,"status":"ok","items":[1,2]}', 'status-only v:1 JSON passes through');
  assert.equal(parseReport('{"v":1,"status":"ok","items":[1,2]}'), null);
  assert.equal(reportPreviewText(JSON.stringify({ v: 1, notes: ['x'] })), JSON.stringify({ v: 1, notes: ['x'] }), 'empty-preview envelope falls back to body');
  assert.equal(reportPreviewText('{"v":1,"status":"ok","narrative":" ","chip":123}'), 'ok', 'malformed chip does not throw');
  const truncChip = '{"v":1,"status":"error","chip":"failed: lint","trace":["+1s ' + 'x'.repeat(120);
  assert.equal(reportPreviewText(truncChip), 'failed: lint', 'truncated report without narrative still previews chip');
  assert.equal(reportPreviewText(''), '');
});

test('timeout report without narrative classifies complete and truncated bodies', () => {
  const complete = JSON.stringify({ v: 1, status: 'timeout', chip: 'timed out' });
  assert.equal(isTimeout(complete), true);
  assert.equal(reportParts(complete).narrative, '');
  assert.equal(reportParts(complete).chip, 'timed out');
  const trunc = '{"v":1,"status":"timeout","chip":"timed out","trace":["+1s ' + 'x'.repeat(120);
  assert.equal(isTimeout(trunc), true);
  const parts = reportParts(trunc);
  assert.equal(parts.status, 'timeout');
  assert.equal(parts.chip, 'timed out');
  assert.equal(parts.narrative, '');
});

test('truncated report without narrative keeps raw content in unwrapNestedReportJson', () => {
  const trunc = '{"v":1,"status":"timeout","chip":"timed out","trace":["+1s ' + 'x'.repeat(40);
  assert.equal(unwrapNestedReportJson(trunc), trunc);
});

test('fenced and multi-line report JSON examples are not rewritten', () => {
  const fenced = fmtBody('```json\n{"v":1,"status":"ok","narrative":"example"}\n```');
  assert.match(fenced, /narrative/);
  assert.match(fenced, /example/);
  assert.doesNotMatch(fenced, /class="aui-json"/);
  const pretty = fmtBody('Last output:\n{"v":1,"status":"ok",\n"narrative":"hello"\n}');
  assert.match(pretty, /narrative/);
  assert.match(pretty, /hello/);
  const tilde = fmtBody('~~~ note `x`\n{"v":1,"status":"ok","narrative":"example"}\n~~~');
  assert.match(tilde, /status/);
  assert.match(tilde, /narrative/);
});
