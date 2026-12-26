import test from 'node:test';
import assert from 'node:assert/strict';
import { parseChartSpec, renderChartCard, renderChartBody, renderBarSvg, renderLineSvg, renderAreaSvg, renderHBarSvg, renderDonutSvg, renderStatCards, renderDataTable, tableToChartSpec, autoChartButtonForTable, chartKindsForSpec, defaultChartKind, lintChartSvg } from '../dist/lib/charts.js';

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

test('tableToChartSpec auto-detects numeric comparison tables and skips text tables', () => {
  assert.equal(tableToChartSpec(['Item', 'Note'], [['a', 'foo'], ['b', 'bar']]), null);
  const spec = tableToChartSpec(
    ['Engine', 'median', 'ns/row'],
    [
      ['Kernel', '7.35 ms', '12.24 ns/row'],
      ['DuckDB', '45.62 ms', '75.97 ns/row'],
    ],
  );
  assert.ok(spec);
  assert.equal(spec.unit, '', 'mixed units must not collapse into one global unit');
  assert.equal(spec.series[0].unit, 'ms');
  assert.equal(spec.series[1].unit, 'ns/row');
  assert.equal(spec.series.length, 2);
  assert.deepEqual(spec.series[0].values, [7.35, 45.62]);
  const splitSvg = renderBarSvg(spec);
  assert.ok(splitSvg.includes('rc-subplots'), 'mixed-unit bar chart must split into per-unit subplots');
  assert.ok(splitSvg.includes('rc-sub-lbl">ms<') && splitSvg.includes('rc-sub-lbl">ns/row<'));
  const btn = autoChartButtonForTable(['Name', 'Latency'], [['A', '10 ms'], ['B', '25 ms']]);
  assert.ok(btn.includes('data-rc-expand='));
});

test('compact dynamic SVG width avoids empty horizontal padding and preserves series unit', () => {
  const spec = parseChartSpec(JSON.stringify({
    type: 'bar',
    title: 'Small',
    labels: ['A', 'B'],
    series: [
      { name: 'lat', unit: 'ms', values: [7, 45] },
      { name: 'cost', unit: 'ns/row', values: [12, 76] },
    ],
  }));
  assert.equal(spec.series[0].unit, 'ms');
  assert.equal(spec.series[1].unit, 'ns/row');
  const html = renderBarSvg(spec);
  assert.ok(html.includes('rc-subplots'), 'mixed-unit relay-chart JSON must split into subplots');
  const m = html.match(/viewBox="0 0 (\d+) (\d+)"/);
  assert.ok(m, 'SVG must have viewBox');
  const w = Number(m[1]);
  assert.ok(w < 360, `2-group single-series subplot must stay compact, got width=${w}`);
  assert.ok(html.includes(`style="max-width:${w}px"`), 'SVG must cap its rendered width to viewBox width');
});

test('multi-series bar and line charts emit shared X-column hover tooltips with all curves', () => {
  const barSpec = parseChartSpec(JSON.stringify({
    type: 'bar',
    labels: ['A', 'B'],
    series: [
      { name: 'Kernel', unit: 'ms', values: [7.35, 45.62] },
      { name: 'DuckDB', unit: 'ms', values: [12.5, 60.0] },
    ],
  }));
  const barHtml = renderBarSvg(barSpec);
  assert.ok(barHtml.includes('rc-bar-col') && barHtml.includes('rc-col-hit'));
  assert.ok(barHtml.includes('Kernel: 7.35 ms · DuckDB: 12.5 ms'), 'bar hover must include all series in the group');
  assert.ok(barHtml.includes('data-rc-items='));

  const lineSpec = parseChartSpec(JSON.stringify({
    type: 'line',
    labels: ['t1', 't2'],
    series: [
      { name: 'p50', unit: 'ms', values: [10, 20] },
      { name: 'p95', unit: 'ms', values: [30, 40] },
    ],
  }));
  const lineHtml = renderLineSvg(lineSpec);
  assert.ok(lineHtml.includes('rc-x-col') && lineHtml.includes('rc-crosshair'), 'line charts need shared vertical crosshair columns');
  assert.ok(lineHtml.includes('p50: 10 ms · p95: 30 ms'), 'line hover must display all curves at the same X coordinate');
  assert.ok(lineHtml.includes('data-rc-items='));

  const cardHtml = renderChartCard(JSON.stringify({
    type: 'line',
    labels: ['t1', 't2'],
    series: [{ name: 'S', values: [1, 2] }],
  }));
  assert.ok(cardHtml.includes('rc-float-tip'), 'chart card must include floating hover tooltip element');
});

test('chart SVG lint enforces first-principles tiered leader-line axis: zero rotation, zero truncation, zero overlap, zero stem crossing', () => {
  const barSpec = {
    type: 'bar',
    title: 'CF / Products 验证结果',
    unit: 'tests',
    labels: ['CF lib', 'locks', 'graph', 'ci', 'execution', 'development', 'lifecycle', 'in_place', 'FringeDB CTest', 'StreamEngine CTest'],
    series: [{ name: 'passed', values: [179, 11, 4, 12, 26, 29, 6, 9, 31, 171] }],
  };
  const barSvg = renderBarSvg(barSpec);
  assert.deepEqual(lintChartSvg(barSvg), [], 'dense 10-bar chart must have zero overlapping, stem-crossing, or clipped labels');
  assert.doesNotMatch(barSvg, /transform="rotate\(/, 'must NEVER rotate X-axis labels');
  assert.match(barSvg, /class="rc-stem"/, 'dense labels must use tiered vertical leader-line stems');
  assert.ok(barSvg.includes('StreamEngine CTest') && barSvg.includes('FringeDB CTest'), 'must preserve 100% full untruncated label keys');

  const lineSpec = {
    type: 'line',
    title: 'Long-label trend',
    unit: 'ms',
    labels: ['2026-12-23 01:00', '2026-12-23 02:00', '2026-12-23 03:00', '2026-12-23 04:00', '2026-12-23 05:00'],
    series: [{ name: 'p99', values: [12, 18, 15, 22, 19] }],
  };
  const lineSvg = renderLineSvg(lineSpec);
  assert.deepEqual(lintChartSvg(lineSvg), [], 'dense line chart must pass tiered axis lint with 0 errors');
  assert.doesNotMatch(lineSvg, /transform="rotate\(/, 'line chart must NEVER rotate X-axis labels');
  assert.ok(lineSvg.includes('2026-12-23 01:00') && lineSvg.includes('2026-12-23 05:00'), 'line chart must preserve full timestamps without ellipsis');

  // Linter itself must actively reject rotated labels and stem-text crossings
  const badRot = '<svg viewBox="0 0 300 200"><text x="80" y="160" class="rc-axis rc-x-lbl" transform="rotate(-32 80 160)">bad</text></svg>';
  assert.ok(lintChartSvg(badRot).some(e => e.includes('rotated')), 'linter must reject rotated X labels');
  const badCross = '<svg viewBox="0 0 300 200"><line x1="100" y1="140" x2="100" y2="180" class="rc-stem"/><text x="70" y="165" class="rc-axis rc-x-lbl" text-anchor="start">crossing label text</text></svg>';
  assert.ok(lintChartSvg(badCross).some(e => e.includes('crosses label')), 'linter must reject vertical stem-text crossings');
});

test('mixed CPU (%) and Memory (GiB/bytes) charts automatically split into independent-scale subplots', () => {
  // Label-mixed case (#10933): CPU % (840..3063) mixed with RSS GiB (40..72).
  const lblMixed = parseChartSpec(JSON.stringify({
    type: 'bar',
    title: 'CPU & RSS',
    unit: '%',
    labels: ['CPU 均值', 'CPU 峰值', 'RSS 均值 GiB', 'RSS 峰值 GiB'],
    series: [
      { name: 'seed-8421', values: [840.2, 2325.7, 40.25, 50.83] },
      { name: 'controls-8331', values: [899.1, 3063.1, 53.78, 72.70] },
    ],
  }));
  const lblHtml = renderBarSvg(lblMixed);
  assert.ok(lblHtml.includes('rc-subplots'), 'mixed CPU/RSS X-labels must split into separate subplots');
  assert.ok(lblHtml.includes('rc-sub-lbl">%<') && lblHtml.includes('rc-sub-lbl">GiB<'));

  // Series-mixed case (#10870): bytes (628020) mixed with RSS GiB x1000 (3484).
  const serMixed = parseChartSpec(JSON.stringify({
    type: 'bar',
    title: 'Bytes & RSS',
    unit: 'bytes',
    labels: ['LZ4', 'ZSTD'],
    series: [
      { name: '落盘字节', values: [628020, 499181] },
      { name: 'RSS GiB x1000', values: [3484, 3489] },
    ],
  }));
  const serHtml = renderBarSvg(serMixed);
  assert.ok(serHtml.includes('rc-subplots'), 'mixed bytes/RSS series must split into separate subplots');
});

test('parseChartSpec accepts area/donut/hbar aliases and stacked flag', () => {
  const mk = (o) => parseChartSpec(JSON.stringify({ labels: ['a', 'b'], series: [{ name: 's', values: [1, 2] }], ...o }));
  assert.equal(mk({ type: 'area' }).type, 'area');
  assert.equal(mk({ type: 'donut' }).type, 'donut');
  assert.equal(mk({ type: 'pie' }).type, 'donut');
  assert.equal(mk({ type: 'hbar' }).type, 'hbar');
  assert.equal(mk({ type: 'barh' }).type, 'hbar');
  assert.equal(mk({ type: 'bar', stacked: true }).stacked, true);
  assert.equal(mk({ type: 'unknown' }).type, 'bar');
});

test('chart card exposes expression switcher for bar/line/area/hbar/stacked/donut', () => {
  const single = parseChartSpec(JSON.stringify({
    type: 'bar', unit: 'ms', labels: ['A', 'B', 'C'],
    series: [{ name: 'p95', values: [12, 28, 19] }],
  }));
  assert.deepEqual(chartKindsForSpec(single).map(k => k.kind), ['bar', 'line', 'area', 'hbar', 'donut']);
  assert.equal(defaultChartKind(single), 'bar');
  const card = renderChartCard(JSON.stringify({
    type: 'bar', unit: 'ms', labels: ['A', 'B', 'C'],
    series: [{ name: 'p95', values: [12, 28, 19] }],
  }));
  assert.match(card, /data-rc-kind="bar"/);
  for (const kind of ['bar', 'line', 'area', 'hbar', 'donut']) {
    assert.ok(card.includes(`data-rc-kind-btn="${kind}"`), `missing ${kind} switcher`);
  }

  const multi = parseChartSpec(JSON.stringify({
    type: 'bar', unit: 'ms', labels: ['A', 'B'],
    series: [{ name: 'p50', values: [7, 12] }, { name: 'p95', values: [15, 30] }],
  }));
  assert.ok(chartKindsForSpec(multi).some(k => k.kind === 'stacked'));
  assert.ok(!chartKindsForSpec(multi).some(k => k.kind === 'donut'));
  assert.equal(defaultChartKind({ ...multi, stacked: true }), 'stacked');
  const grouped = renderChartBody(multi, 'bar');
  const stacked = renderChartBody(multi, 'stacked');
  const xs = (html) => [...html.matchAll(/<rect x="([0-9.]+)" y="[0-9.]+" width="[0-9.]+" height="[0-9.]+" rx="[23]" fill="(?:var\([^)]+\)|#[0-9a-fA-F]+)" class="rc-bar"/g)].map(m => m[1]);
  const gx = xs(grouped).slice(0, 2);
  const sx = xs(stacked).slice(0, 2);
  assert.equal(gx.length, 2);
  assert.ok(sx[0] === sx[1], 'stacked bars share one X baseline');
  assert.ok(gx[0] !== gx[1], 'grouped bars sit side by side');
});

test('area and horizontal bar views keep lossless labels and hover data', () => {
  const spec = parseChartSpec(JSON.stringify({
    type: 'line', unit: 'ms', labels: ['kernel', 'duckdb', 'stream_engine'],
    series: [{ name: 'p50', values: [7.3, 45.6, 31.2] }],
  }));
  const area = renderAreaSvg(spec);
  assert.match(area, /class="rc-area"/);
  assert.match(area, /fill-opacity="0\.16"/);
  assert.match(area, /data-rc-tip="kernel · p50: 7\.3 ms"/);
  assert.deepEqual(lintChartSvg(area), []);

  const longSpec = parseChartSpec(JSON.stringify({
    type: 'hbar', unit: 'ms',
    labels: ['a-very-long-service-name-that-must-stay-untruncated', 'stream_engine'],
    series: [{ name: 'p99', values: [123.4, 56.7] }],
  }));
  const hbar = renderHBarSvg(longSpec);
  assert.match(hbar, /class="rc-hbar-row"/);
  assert.ok(hbar.includes('a-very-long-service-name-that-must-stay-untruncated'), 'horizontal bars must keep full labels');
  assert.ok(hbar.includes('data-rc-tip='));
  assert.ok(hbar.includes('p99: 123.4 ms'));
  assert.deepEqual(lintChartSvg(hbar), []);

  const mixed = parseChartSpec(JSON.stringify({
    type: 'line', unit: 'ms', labels: ['A', 'B'],
    series: [
      { name: 'lat', unit: 'ms', values: [7, 45] },
      { name: 'mem', unit: 'GiB', values: [1.2, 3.4] },
    ],
  }));
  const splitLine = renderChartBody(mixed, 'line');
  assert.ok(splitLine.includes('rc-subplots'), 'mixed-unit line view must split into independent subplots');
  assert.ok(splitLine.includes('rc-sub-lbl">ms<') && splitLine.includes('rc-sub-lbl">GiB<'));
});

test('donut view, stat sparkline, and table auto-type heuristics', () => {
  const donutSpec = parseChartSpec(JSON.stringify({
    type: 'donut', title: 'Share', unit: 'tests',
    labels: ['unit', 'e2e', 'ci'],
    series: [{ name: 'passed', values: [60, 30, 10] }],
  }));
  const donut = renderDonutSvg(donutSpec);
  assert.equal((donut.match(/class="rc-donut-slice"/g) || []).length, 3);
  assert.ok(donut.includes('60.0%'));
  assert.ok(donut.includes('100 tests'));
  assert.ok(donut.includes('data-rc-tip='));
  assert.ok(donut.includes('class="rc-donut-legend"'));
  const svg = donut.match(/<svg[\s\S]*?<\/svg>/)[0];
  assert.deepEqual(lintChartSvg(svg), []);

  const statSpec = parseChartSpec(JSON.stringify({
    type: 'stat', unit: 'ms', labels: ['t1', 't2', 't3', 't4'],
    series: [{ name: 'p95', values: [12, 18, 15, 22] }],
  }));
  const stat = renderStatCards(statSpec);
  assert.match(stat, /class="rc-stat-spark"/);
  assert.match(stat, /class="rc-stat-range"/);
  const statCard = renderChartCard(JSON.stringify({
    type: 'stat', unit: 'ms', labels: ['t1', 't2', 't3', 't4'],
    series: [{ name: 'p95', values: [12, 18, 15, 22] }],
  }));
  assert.match(statCard, /data-rc-kind="stat"/);
  assert.ok(!/data-rc-kind-btn=/.test(statCard), 'stat cards do not need expression switcher');

  const temporal = tableToChartSpec(['day', 'count'], [['2026-12-20', '10'], ['2026-12-21', '20'], ['2026-12-22', '15']]);
  assert.equal(temporal.type, 'line');
  const share = tableToChartSpec(['item', 'share %'], [['a', '60'], ['b', '30'], ['c', '10']]);
  assert.equal(share.type, 'donut');
  const longRows = Array.from({ length: 5 }, (_, i) => [`very-long-category-label-${i}`, String(10 + i)]);
  assert.equal(tableToChartSpec(['service', 'score'], longRows).type, 'hbar');
  const mixed = tableToChartSpec(['Engine', 'median', 'ns/row'], [['Kernel', '7.35 ms', '12.24 ns/row'], ['DuckDB', '45.62 ms', '75.97 ns/row']]);
  assert.equal(mixed.type, 'bar');
});


test('status tables chart only when there are multiple outcomes', () => {
  const spec = tableToChartSpec(['Check', 'Status'], [['unit', 'PASS'], ['mtls', 'FAIL'], ['lint', 'PASS']]);
  assert.ok(spec, 'mixed status table should produce a chart spec');
  assert.equal(spec.stacked, true);
  assert.deepEqual(spec.labels, ['unit', 'mtls', 'lint']);
  assert.deepEqual(spec.series.map(s => [s.name, s.values]), [['Pass', [1, 0, 1]], ['Fail', [0, 1, 0]]]);
  const card = renderChartCard(JSON.stringify(spec));
  assert.match(card, /data-rc-kind="stacked"/);
  assert.equal(tableToChartSpec(['Check', 'Status'], [['unit', 'PASS'], ['lint', 'PASS']]), null, 'all-pass is a single value, not a chart');
});
