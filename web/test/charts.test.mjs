import test from 'node:test';
import assert from 'node:assert/strict';
import { parseChartSpec, renderChartCard, renderBarSvg, renderLineSvg, renderDataTable } from '../dist/lib/charts.js';

test('parseChartSpec validates bar/line/stat payloads and rejects invalid JSON', () => {
  assert.equal(parseChartSpec('not json'), null);
  assert.equal(parseChartSpec('{"type":"bar","series":[]}'), null);
  const spec = parseChartSpec(JSON.stringify({
    type: 'bar',
    title: 'Q1 Throughput',
    unit: 'ms',
    labels: ['SF0.1', 'SF1'],
    series: [
      { name: 'Kernel', values: [7.35, 74.2] },
      { name: 'DuckDB', values: [45.62, 412.0] },
    ],
  }));
  assert.ok(spec);
  assert.equal(spec.type, 'bar');
  assert.equal(spec.series.length, 2);
  assert.deepEqual(spec.labels, ['SF0.1', 'SF1']);
});

test('renderChartCard escapes hostile titles and supports bar/line/table views', () => {
  const html = renderChartCard(JSON.stringify({
    type: 'line',
    title: '<script>alert(1)</script>',
    unit: 'ms',
    labels: ['t1', 't2', 't3'],
    series: [{ name: 'p95', values: [10, 20, 15] }],
  }));
  assert.ok(html);
  assert.ok(!html.includes('<script>'), 'XSS title must be escaped');
  assert.ok(html.includes('&lt;script&gt;'));
  assert.ok(html.includes('rc-svg'));
  assert.ok(html.includes('data-rc-mode="table"'));

  const spec = parseChartSpec(JSON.stringify({
    type: 'bar',
    labels: ['a', 'b'],
    series: [{ name: 'S1', values: [1, 2] }, { name: 'S2', values: [3, 4] }],
  }));
  const barHidden = renderBarSvg(spec, new Set([0]));
  assert.ok(!barHidden.includes('S1:'));
  assert.ok(barHidden.includes('S2:'));
  const line = renderLineSvg(spec);
  assert.ok(line.includes('<path d="M'));
  const tbl = renderDataTable(spec);
  assert.ok(tbl.includes('<table>'));
});
