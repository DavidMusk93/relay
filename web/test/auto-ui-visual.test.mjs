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

test('#113205 regression: negated and historical FAIL phrases never render red background or error badges', () => {
  const body113205 = [
    '**PASS** — 这条 scheduler narrative 是 6bf1b8fd 之前的旧 FAIL 看法，当前 `origin/main` 已包含修复；worktree 干净。',
    '',
    '- F1 复现：`F1 checkout+symlink: ["docs/designs/example.md: broken local link"]`',
    '',
    '结论：F1/F2/F3 及后续 symlink parent traversal、escaped gitlink 路径问题均已修复并有回归测试，当前无剩余 FAIL 项，无需新增提交或记忆。',
  ].join('\n');

  assert.equal(classifyTone(body113205), 'positive', '#113205 must classify as positive, never critical');
  assert.equal(classifyTone('没有 FAIL，所有测试均已通过'), 'positive');
  assert.equal(classifyTone('No remaining FAIL items; build is green'), 'positive');

  const html = fmtBody(body113205);
  assert.doesNotMatch(html, /aui-terminal-err|data-terminal="err"/, '#113205 conclusion must never get a red terminal error background');
  assert.doesNotMatch(html, /lint-err/, 'negated/historical FAIL mentions must not get red lint-err pills');
  assert.match(html, /data-terminal="ok"/, '#113205 conclusion should highlight as calm ok');
});

test('#117816 regression: unclosed/in-progress section with sub-step "完成干净 configure 并开始编译" never renders green ok', () => {
  const body117816 = [
    '**结论：3 项契约中 1 项闭环（`report-commit-push`），2 项仍在执行中并已注册 `relay-wait`，完成后再逐项标记。** 本轮为只读核对与等待，无仓库改动。',
    '',
    '3. `stream-engine-tests` — **未闭环，外部执行中**。',
    '   - 该 revision 的 `ctest-stream-engine` 记录仍有 3 个失败。',
    '   - 已派发 `@velox`（task `#117121`，state=running）。19:11 CST 已在 `/tmp/task-117121` 完成干净 configure（`configure rc 0`）并开始编译。',
  ].join('\n');

  assert.equal(classifyTone(body117816), 'warning', '#117816 partial/in-progress report must classify as warning, not critical or positive');
  const html = fmtBody(body117816);
  assert.doesNotMatch(html, /aui-terminal-ok|data-terminal="ok"/, 'unclosed in-progress section must never get green terminal-ok background');
  assert.match(html, /data-terminal="warn"/, 'unclosed in-progress section should surface calm amber warn');
});
