import test from 'node:test';
import assert from 'node:assert/strict';
import {
  classifyTone,
  gradientHex,
  gradientRgb,
  gradientRgba,
  progressCells,
  sparklineCells,
  sparkline,
  parseInlineSeries,
  TONE_COLORS,
} from '../dist/lib/auto-ui-visual.js';
import { fmtBody } from '../dist/lib/markdown.js';

test('auto-ui-visual matches upstream rust/src/visual.rs golden tone and gradient parity', () => {
  // Tone parity with auto-ui/rust/src/visual.rs tests
  assert.equal(classifyTone('严重：旧队列阻塞导致写入失败，需立即回滚'), 'critical');
  assert.equal(classifyTone('Critical: write path blocked by queue overflow; roll back now'), 'critical');
  assert.equal(classifyTone('收益：延迟下降 35%，吞吐提升 20%，等待明显改善'), 'positive');
  assert.equal(classifyTone('Benefit: latency reduced 35% and throughput improved 20%'), 'positive');
  assert.equal(classifyTone('Warning: latency elevated, partial results pending'), 'warning');
  assert.equal(classifyTone('详情：配置说明与指标'), 'info');
  assert.equal(classifyTone('No errors in service log'), 'neutral');
  assert.equal(classifyTone('无异常，服务正常'), 'positive');
  assert.equal(classifyTone('plain neutral line'), 'neutral');
  assert.equal(classifyTone('元数据持续增长且存在风险'), 'warning');
  assert.equal(classifyTone('错误率下降 50%，收益明显'), 'positive');

  // Palette parity
  assert.equal(TONE_COLORS.critical.accentLight, '#b42318');
  assert.equal(TONE_COLORS.critical.paperLight, '#fbeeef');
  assert.equal(TONE_COLORS.positive.accentLight, '#177f76');
  assert.equal(TONE_COLORS.info.accentLight, '#3b6ea8');

  // Gradient parity
  assert.equal(gradientHex('progress', 0.0), '#7fa8c9');
  assert.equal(gradientHex('progress', 1.0), '#0071e3');
  assert.equal(gradientHex('progress', Number.NaN), '#7fa8c9');
  assert.equal(gradientHex('alert', 2.0), '#c24a4a');
  assert.ok(gradientRgb('timeseries', 0.5)[1] > 120);
  assert.equal(gradientRgba('progress', 0.5, 0.5), 'rgba(83,150,204,0.500)');

  // Progress + sparkline parity
  const cells = progressCells(0.5, 10);
  assert.equal(cells.length, 10);
  assert.equal(cells.filter(c => c.filled).length, 5);
  assert.equal(cells[0].glyph, '█');
  assert.equal(cells[9].glyph, '░');
  assert.equal(sparkline([1, 2, 3], 3), '▁▅█');
  assert.equal(sparkline([7], 2), '▅▅');
  assert.equal(sparklineCells([1, Number.NaN, 5, 3, 8], 4).length, 4);
  assert.deepEqual(parseInlineSeries('12, 18, 24, 15, 9'), [12, 18, 24, 15, 9]);
  assert.deepEqual(parseInlineSeries('48.4ms -> 53.2ms -> 56.5ms'), [48.4, 53.2, 56.5]);
  assert.equal(parseInlineSeries('not a series'), null);
});

test('Relay FE callout, KV, and checklist renderers apply auto-ui semantic tones and sparklines', () => {
  // Untagged critical blockquote auto-routes to critical/caution tone
  const critHtml = fmtBody('> 严重：旧队列阻塞导致写入失败，需立即回滚');
  assert.match(critHtml, /aui-callout-caution/);
  assert.match(critHtml, /data-tone="critical"/);

  // Untagged positive blockquote auto-routes to positive/tip tone
  const posHtml = fmtBody('> 收益：延迟下降 35%，吞吐提升 20%，等待明显改善');
  assert.match(posHtml, /aui-callout-tip/);
  assert.match(posHtml, /data-tone="positive"/);

  // KV block tints status rows with calm semantic pills and renders inline sparkline for numeric series
  const kvHtml = fmtBody('status: passed and healthy\nlatency_p95: 48.4ms -> 53.2ms -> 56.5ms -> 41.0ms\nverdict: critical failure');
  assert.match(kvHtml, /aui-kv-pill aui-tone-positive/);
  assert.match(kvHtml, /aui-kv-pill aui-tone-critical/);
  assert.match(kvHtml, /class="aui-spark"/);

  // Checklist progress bar gets calm info/positive tone
  const chkDone = fmtBody('- [x] build\n- [x] deploy');
  assert.match(chkDone, /data-tone="positive"/);
});
