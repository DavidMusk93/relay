import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { gunzipSync } from 'node:zlib';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { classifyAutoUiBlock, classifyCodeLanguage, sanitizeAutoUiText, autoUiModelInfo } from '../dist/lib/auto-ui/auto-ui-core.js';
import { extractAutoUiFeatures, AUTO_UI_LABELS, AUTO_UI_FEATURES, AUTO_UI_CODE_LANGS } from '../dist/lib/auto-ui/auto-ui-features.js';
import { fmtBody, lintRenderedMarkdown, codeStore, setAutoUiMetricsObserver } from '../dist/lib/markdown.js';
import { AutoUiMetrics } from '../dist/lib/telemetry.js';
import { generateCorpus, generateLangCorpus } from '../src/lib/auto-ui/train/corpus.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const webRoot = join(__dirname, '..');

function plainText(html) {
  return html
    .replace(/<svg[\s\S]*?<\/svg>/g, ' ')
    .replace(/<[^>]+>/g, '')
    .replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'").replace(/&amp;/g, '&')
    .replace(/\s+/g, ' ');
}

function words(text) {
  return (String(text).match(/[A-Za-z0-9_]{2,}/g) || []).map((w) => w.toLowerCase());
}

test('auto-ui model artifacts are tiny, integer-quantized, and structurally valid', () => {
  const info = autoUiModelInfo();
  assert.equal(info.version, 2);
  assert.deepEqual(info.labels, [...AUTO_UI_LABELS]);
  assert.deepEqual(info.features, [...AUTO_UI_FEATURES]);
  assert.deepEqual(info.langLabels, [...AUTO_UI_CODE_LANGS]);
  assert.equal(info.features.length, 113);
  assert.equal(info.leafScale, 32);
  assert.equal(info.treeCount, AUTO_UI_LABELS.length * 40);
  assert.equal(info.langTreeCount, AUTO_UI_CODE_LANGS.length * 30);
  assert.ok(info.temperature > 0 && info.temperature < 5);
  const src = readFileSync(join(webRoot, 'src', 'lib', 'auto-ui', 'auto-ui-model.ts'), 'utf8');
  const langSrc = readFileSync(join(webRoot, 'src', 'lib', 'auto-ui', 'auto-ui-lang-model.ts'), 'utf8');
  assert.ok(Buffer.byteLength(src) < 64 * 1024, `block model artifact too large: ${Buffer.byteLength(src)} bytes`);
  assert.ok(Buffer.byteLength(langSrc) < 48 * 1024, `language model artifact too large: ${Buffer.byteLength(langSrc)} bytes`);
  const stripped = src.replace(/^\/\/.*$/gm, '');
  assert.ok(
    !/\d+\.\d+/.test(stripped.replace(/version: 2,|leafScale: 32,|temperature: [0-9.]+,/g, '')),
    'tree thresholds/leaves must be integers (no float literals)',
  );
  assert.equal(extractAutoUiFeatures('hello').length, AUTO_UI_FEATURES.length);
});

test('real feature dataset is anonymized, typed, and sized for training', () => {
  const raw = gunzipSync(readFileSync(join(webRoot, 'src', 'lib', 'auto-ui', 'train', 'data', 'real-features.jsonl.gz'))).toString('utf8');
  const rows = raw.trim().split('\n').map((l) => JSON.parse(l));
  assert.ok(rows.length > 1500, `expected real feature rows, got ${rows.length}`);
  const keys = new Set();
  for (const row of rows) {
    for (const k of Object.keys(row)) keys.add(k);
    assert.ok(row.k === 'b' || row.k === 'l');
    assert.ok(row.h === 0 || row.h === 1);
    assert.ok(['r', 'm', 'n'].includes(row.s));
    assert.equal(typeof row.y, 'string');
    const bytes = Buffer.from(row.x, 'base64');
    assert.equal(bytes.length, AUTO_UI_FEATURES.length, 'feature vector width matches extractor');
    assert.ok(!('text' in row) && !('body' in row), 'committed feature dataset must not carry raw text');
  }
  assert.deepEqual([...keys].sort(), ['h', 'k', 's', 'x', 'y']);
});

test('auto-ui features are quantized integers in [0,255] and deterministic', () => {
  const samples = [
    'plain prose sentence.',
    '| a | b |\n| --- | --- |\n| 1 | 2 |',
    '```\nnot a fence here\n```',
    '错误：失败\n✓ ok\n2026-12-25T10:00:00Z ERROR x',
    '┌──┐\n└──┘',
  ];
  for (const text of samples) {
    const a = extractAutoUiFeatures(text);
    const b = extractAutoUiFeatures(text);
    assert.deepEqual(a, b);
    for (const v of a) {
      assert.ok(Number.isInteger(v) && v >= 0 && v <= 255, `feature out of range: ${v}`);
    }
  }
  const p1 = classifyAutoUiBlock('| a | b |\n| --- | --- |\n| x | 1 |');
  const p2 = classifyAutoUiBlock('| a | b |\n| --- | --- |\n| x | 1 |');
  assert.deepEqual(p1, p2);
  assert.equal(p1.label, 'table');
  assert.ok(p1.confidence > 0.9);
});

test('auto-ui holdout accuracy on unseen layout families clears quality gates', () => {
  const { holdout } = generateCorpus({ trainPerFamily: 30, holdoutPerFamily: 20 });
  const confusion = Object.fromEntries(AUTO_UI_LABELS.map((l) => [l, Object.fromEntries(AUTO_UI_LABELS.map((x) => [x, 0]))]));
  let correct = 0;
  for (const sample of holdout) {
    const pred = classifyAutoUiBlock(sample.text);
    confusion[sample.label][pred.label]++;
    if (pred.label === sample.label) correct++;
  }
  const acc = correct / holdout.length;
  assert.ok(acc >= 0.9, `holdout accuracy ${acc.toFixed(4)} < 0.90`);
  for (const label of AUTO_UI_LABELS) {
    const row = confusion[label];
    const support = Object.values(row).reduce((a, b) => a + b, 0);
    const recall = row[label] / support;
    assert.ok(recall >= 0.65, `class ${label} recall ${recall.toFixed(3)} < 0.65`);
  }
});

test('code-language classifier generalizes on unseen language templates', () => {
  const { holdout } = generateLangCorpus({ trainPerFamily: 24, holdoutPerFamily: 16 });
  let correct = 0;
  for (const sample of holdout) {
    const pred = classifyCodeLanguage(sample.text);
    if (pred.lang === sample.label) correct++;
  }
  const acc = correct / holdout.length;
  assert.ok(acc >= 0.85, `language holdout accuracy ${acc.toFixed(4)} < 0.85`);
  const cases = [
    ['rust', 'fn main() {\n    let mut total = 0u64;\n    println!("{}", total);\n}'],
    ['js', 'export function parse(input) {\n  const rows = input.split("\\n");\n  return rows.filter((line) => line.length > 0);\n}'],
    ['py', 'import json\ndef load(path):\n    with open(path) as f:\n        return json.load(f)'],
    ['c', '#include <stdint.h>\nstatic int add(int a, int b) { return a + b; }'],
    ['go', 'package main\n\nfunc main() {\n    x := 1\n    if x > 0 { fmt.Println("ok") }\n}'],
    ['sh', '#!/usr/bin/env bash\nset -euo pipefail\necho "hello" | wc -l'],
    ['sql', 'SELECT id, status FROM jobs WHERE state = \'run\' ORDER BY id DESC LIMIT 10;'],
    ['json', '{\n  "ok": true,\n  "count": 42\n}'],
    ['html', '<section class="card"><header><span>Title</span></header></section>'],
    ['java', 'public final class Service {\n    public int run(int[] xs) {\n        return xs.length;\n    }\n}'],
  ];
  for (const [expected, text] of cases) {
    const pred = classifyCodeLanguage(text);
    assert.equal(pred.lang, expected, `language mismatch for ${expected}: got ${pred.lang} (${pred.confidence})`);
    assert.ok(pred.confidence >= 0.35, `low language confidence for ${expected}: ${pred.confidence}`);
  }
});

test('auto-ui classifies novel surface patterns without regex special-casing', () => {
  const cases = [
    ['prose', '## Notes\n\n**Summary**: The gateway keeps stale frames. See [docs](https://example.com).'],
    ['prose', 'The quick brown fox jumps over the lazy dog.\nAnother line of ordinary narrative here.'],
    ['prose', 'The gateway keeps stale requests until the next snapshot completes.'],
    ['table', 'name | score\n--- | ---\nfoo | 12\nbar | 7'],
    ['code', 'function foo(x) {\n  return x + 1;\n}'],
    ['code', 'SELECT * FROM jobs WHERE state = \'run\' AND attempts < 3;'],
    ['diff', '*** Begin Patch\n*** Update File: web/app.ts\n@@\n-const a = 1;\n+const a = 2;\n*** End Patch'],
    ['log', 'pytest: 3 passed, 1 failed in 0.42s\nFAILED tests/test_x.py::test_a - AssertionError'],
    ['log', '错误：连接失败，重试 3 次\n警告：响应超时\n完成：已恢复'],
    ['diagram', '┌─────┐\n│ api │──▶ db\n└─────┘'],
    ['diagram', 'src\n├── main.ts\n└── lib'],
    ['kv', 'HOST=db.local\nPORT=5432\nMODE=strict'],
    ['kv', '[server]\nhost = db.local\nport = 5432\n# note'],
    ['checklist', '✓ wrote model\n○ add tests\n○ deploy'],
    ['checklist', '[x] build\n[ ] push'],
    ['callout', '> **Warning:** careful change\n> verify first'],
    ['chart-data', '{"type":"bar","title":"x","labels":["a","b"],"series":[{"name":"s","values":[1,2]}]}'],
    ['chart-data', 'labels,values\njan,10\nfeb,20\nmar,15'],
    ['json', '{"ok":true,"n":3}'],
    ['trace-noise', '[12:00:01] • step 1/4 waiting (3s)\n[12:00:04] • step 2/4 polling (2s)'],
  ];
  for (const [expected, text] of cases) {
    const pred = classifyAutoUiBlock(text);
    assert.equal(pred.label, expected, `expected ${expected} for: ${text.slice(0, 60)} (got ${pred.label} ${pred.confidence})`);
    assert.ok(pred.confidence >= 0.5, `low confidence ${pred.confidence} for ${expected}`);
  }
});

test('sanitizeAutoUiText removes invisible noise but keeps visible content', () => {
  const raw = '\u001b[31mERROR\u001b[0m line one\u200b\u202e\r\nnext  \n\n\n\ntail\t \u001b]8;;https://example.com\u0007link\u001b]8;;\u0007';
  const clean = sanitizeAutoUiText(raw);
  assert.equal(clean, 'ERROR line one\nnext\n\ntail\t link');
  assert.equal(sanitizeAutoUiText(clean), clean, 'sanitizer must be idempotent');
  assert.equal(sanitizeAutoUiText(null), '');
});

test('auto-ui renders structured blocks losslessly and passes render lint', () => {
  const samples = [
    '```text\nHOST=db.local\nPORT=5432\nMODE=strict\n```',
    '```\n2026-12-25T10:00:00Z ERROR worker failed\n2026-12-25T10:00:01Z INFO retry ok\n```',
    '```text\n┌─────┐\n│ api │──▶ db\n└─────┘\n```',
    '```\n--- a/f.c\n+++ b/f.c\n@@ -1,2 +1,2 @@\n-old_call();\n+new_call();\n```',
    '```\n{"ok":true,"count":42}\n```',
    '```\n✓ wrote model\n○ add tests\n○ deploy\n```',
    '```\nlabels,values\njan,10\nfeb,20\nmar,15\n```',
    '```\n[12:00:01] • step 1/4 waiting (3s)\n[12:00:04] • step 2/4 polling (2s)\n```',
    'Build output below.\n\n2026-12-25T10:00:00Z ERROR worker failed\n2026-12-25T10:00:01Z INFO retry ok\n\ndone.',
    '```text\nKey: only one line\n```',
    '```\n{"broken": \n```',
    '\u001b[31mERROR\u001b[0m ansi noise\nsecond line\u200b',
  ];
  for (const md of samples) {
    const html = fmtBody(md);
    assert.deepEqual(lintRenderedMarkdown(html), [], `render lint failed for: ${md.slice(0, 60)}`);
    assert.ok(!/<script/i.test(html));
    const renderedText = plainText(html).toLowerCase();
    const sourceTokens = words(sanitizeAutoUiText(md).replace(/```[a-zA-Z]*/g, ' '));
    const missing = sourceTokens.filter((w) => !renderedText.includes(w) && w !== 'text');
    // Tokens from structural syntax that renderers intentionally replace (none expected to be absent for these samples).
    assert.deepEqual([...new Set(missing)].slice(0, 5), [], `content missing in render for: ${md.slice(0, 60)}`);
  }
});

test('fmtBody routes user input and agent output through auto-ui without ugly fallbacks', () => {
  const kv = fmtBody('```text\nHOST=db.local\nPORT=5432\nMODE=strict\n```');
  assert.match(kv, /class="aui-kv"/);
  assert.match(kv, /<dt>HOST<\/dt><dd>db\.local<\/dd>/);

  const log = fmtBody('```\n2026-12-25T10:00:00Z ERROR worker failed\n2026-12-25T10:00:01Z INFO retry ok\n```');
  assert.match(log, /class="code log[^"]*"/);
  assert.match(log, /class="log-line log-err"/);

  const checklist = fmtBody('Tasks:\n\n✓ wrote model\n○ add tests\n○ deploy');
  assert.match(checklist, /<p>Tasks:<\/p>/);
  assert.match(checklist, /class="aui-checklist"/);
  assert.match(checklist, /task-item done/);

  const folded = fmtBody('Report follows.\n\n[12:00:01] • step 1/4 waiting (3s)\n[12:00:04] • step 2/4 polling (2s)\n\nThe final answer is done.');
  assert.match(folded, /class="md-details aui-noise"/);
  assert.match(folded, /progress lines folded/);
  assert.match(folded, /The final answer is done\./);

  const csv = fmtBody('labels,values\njan,10\nfeb,20\nmar,15');
  assert.match(csv, /class="md-table"/);
  assert.match(csv, /class="rc-auto-btn"/);

  const diff = fmtBody('We changed the limit.\n\n--- a/f.c\n+++ b/f.c\n@@ -1,2 +1,2 @@\n-old_call();\n+new_call();\n\nAll tests pass.');
  assert.match(diff, /class="code diff"/);
  assert.match(diff, /All tests pass\./);

  const badKv = fmtBody('```text\nKey: only one line\n```');
  assert.match(badKv, /<figure class="code"/);
  assert.match(badKv, /Key: only one line/);
  const copyMatch = badKv.match(/data-code="(c\d+)"/);
  assert.ok(copyMatch && codeStore.get(copyMatch[1]).includes('Key: only one line'));

  const hostile = fmtBody('```\n{"broken": <script>alert(1)</script>\n```');
  assert.ok(!/<script/i.test(hostile));
  assert.match(hostile, /&lt;script&gt;/);

  const prose = fmtBody('**Summary**: we shipped it.\n\nDetails: the build is green.');
  assert.match(prose, /<strong>Summary<\/strong>/);
  assert.ok(!/class="aui-kv"/.test(prose));

  const ansi = fmtBody('\u001b[31mERROR\u001b[0m worker failed\nINFO retry ok');
  assert.match(ansi, /class="code log[^"]*"/);
  assert.ok(!/\u001b/.test(ansi));

  const rustFence = fmtBody('```\nfn main() {\n    let mut total = 0u64;\n    println!("{}", total);\n}\n```');
  assert.match(rustFence, /data-lang="rust"/);
  const taskFence = fmtBody('Tasks:\n\n- [x] build\n- [ ] push');
  assert.match(taskFence, /class="aui-checklist"/);
  assert.match(taskFence, /Tasks:/);

  const arrowProse = fmtBody('Use the arrow a -> b -> c in the diagram.');
  assert.match(arrowProse, /^<p>/);
  assert.doesNotMatch(arrowProse, /class="code diagram"/);
});

test('auto-ui training artifact is deterministic and reproducible (train.mjs --check)', () => {
  const out = execFileSync(process.execPath, [
    join(webRoot, 'src', 'lib', 'auto-ui', 'train', 'train.mjs'),
    '--check',
    '--features', join(webRoot, 'dist', 'lib', 'auto-ui', 'auto-ui-features.js'),
  ], {
    cwd: webRoot,
    timeout: 60000,
    encoding: 'utf8',
  });
  assert.match(out, /auto-ui --check: models reproducible and quality gates pass/);
});

test('malformed inline fences are repaired and #64512 task input renders as clean steps', () => {
  const body = '#61666 继续执行（上一份报告 #64047）：\n\n' +
    '你在 #64047 里写“继续等待构建完成，完成后自动继续合并、部署与验证”，但没有注册 ```relay-wait、```relay-contract 或 successor_id，Relay 因此把你的报告视为 status=ok 且无未决义务，任务已结束、无人继续。现在请实际继续完成剩余工作：\n\n' +
    '1. 查询 SE pin MR !3166 的 Jenkins Coverage Gate（build 4952）以及 SCM online 构建 1.1.0.8478 的最新状态；\n' +
    '2. 若 pre-merge 全绿，合并 MR !3166，并校验 merge commit tree 与预构建提交 205454deead0d09961b4782f610142ebce731e1b 是否一致；不一致则按合并提交重建；\n' +
    '3. 完成种子节点发布、64 row-group sweep 与新版本安装/重启/探针验证；\n' +
    '4. 报告真实命令与结果；所有开放验收项用 ```relay-contract 显式跟踪并证明关闭；\n' +
    '5. 如果仍需等待外部构建/CI，必须发出合法 ```relay-wait 块（check/interval/timeout/after/resume）或保留 ```relay-contract 未闭环项，禁止只写 prose 就结束回合。';
  const html = fmtBody(body);
  assert.deepEqual(lintRenderedMarkdown(html), []);
  assert.match(html, /<ol class="md-steps">/);
  assert.equal((html.match(/<li>/g) || []).length, 5, 'all five numbered steps stay list items');
  assert.ok(!/data-lang="sh"/.test(html), 'inline triple backticks must not open a fake shell fence');
  assert.ok(!/<pre><code>\s*\n?1\. 查询/.test(html), 'numbered steps must not be swallowed into a code block');
  assert.match(html, /data-directive="relay-wait"/);
  assert.match(html, /data-directive="relay-contract"/);
  assert.match(html, /<span class="mention task-ref" data-m="#61666"[^>]*>#61666<\/span>/);
  assert.ok(html.includes('successor_id'));
  assert.ok(html.includes('check/interval/timeout/after/resume'));

  const unclosedCode = fmtBody('```rust\nfn main() {\n    let x = 1;\n}');
  assert.match(unclosedCode, /data-lang="rust"/);
  assert.match(unclosedCode, /fn<\/span> main/);
  const unclosedProse = fmtBody('```text\nThis is ordinary prose that should not become a code box.\nSecond line remains visible.');
  assert.match(unclosedProse, /^<p>/);
  assert.ok(!/<figure/.test(unclosedProse));
  const tilde = fmtBody('~~~js\nconst x = 1;\n~~~');
  assert.match(tilde, /data-lang="js"/);
  const inlinePair = fmtBody('Use ```foo``` or ```bar baz``` here.');
  assert.match(inlinePair, /<code>foo<\/code>/);
  assert.match(inlinePair, /<code>bar baz<\/code>/);
  assert.ok(!/```/.test(inlinePair));
});

test('checklist cards expose progress and a working done-filter control hook', () => {
  const html = fmtBody('- [x] one\n- [x] two\n- [ ] three');
  assert.match(html, /class="aui-checklist-wrap"/);
  assert.match(html, /2\/3 done/);
  assert.match(html, /role="progressbar"[^>]*aria-valuenow="67"/);
  assert.match(html, /data-aui-check-toggle/);
  assert.match(html, /class="aui-checklist"/);
});

test('every Auto-UI label has its own lossless renderer surface', () => {
  const cases = [
    ['prose', 'The gateway keeps stale requests until the next snapshot completes.', /<p>/],
    ['table', '| name | score |\n| --- | --- |\n| foo | 12 |\n| bar | 7 |', /class="md-table"/],
    ['code', 'function parse(input) {\n  const rows = input.split("\\n");\n  return rows.filter(Boolean);\n}', /<figure class="code"/],
    ['diff', '--- a/f.c\n+++ b/f.c\n@@ -1,2 +1,2 @@\n-old_call();\n+new_call();', /class="code diff"/],
    ['log', '2026-12-25T10:00:00Z ERROR worker failed\n2026-12-25T10:00:01Z INFO retry ok', /class="code log[^"]*"/],
    ['diagram', '┌─────┐\n│ api │──▶ db\n└─────┘', /class="code diagram"/],
    ['kv', 'HOST=db.local\nPORT=5432\nMODE=strict', /class="aui-kv"/],
    ['checklist', '✓ wrote model\n○ add tests\n○ deploy', /class="aui-checklist-wrap"/],
    ['callout', '> [!WARNING]\n> careful change\n> verify first', /class="aui-callout aui-callout-warning"/],
    ['chart-data', '{"type":"bar","title":"Latency","unit":"ms","labels":["alpha","beta"],"series":[{"name":"p95","values":[10,20]}]}', /class="rc-card"/],
    ['json', '{"ok":true,"n":3,"nested":{"items":[1,2]}}', /class="aui-json"/],
    ['trace-noise', '[12:00:01] • step 1/4 waiting (3s)\n[12:00:04] • step 2/4 polling (2s)\n[12:00:07] • step 3/4 syncing (2s)', /class="md-details aui-noise"/],
  ];
  assert.equal(cases.length, AUTO_UI_LABELS.length);
  assert.deepEqual(cases.map(c => c[0]).sort(), [...AUTO_UI_LABELS].sort());
  for (const [label, text, selector] of cases) {
    const pred = classifyAutoUiBlock(text);
    assert.equal(pred.label, label, `classifier mismatch for ${label}: got ${pred.label} (${pred.confidence})`);
    const html = fmtBody(text);
    assert.match(html, selector, `${label} renderer missing expected surface`);
    assert.deepEqual(lintRenderedMarkdown(html), [], `${label} renderer failed lint`);
    const schemaKeys = new Set(['type','title','unit','labels','series','name','values','true','false','null']);
    const wordsSrc = words(text).filter(w => w.length > 2 && !schemaKeys.has(w));
    const visible = (label === 'chart-data' ? html : plainText(html)).toLowerCase();
    for (const w of wordsSrc) assert.ok(visible.includes(w), `${label} renderer lost token: ${w}`);
  }
});

test('dedicated callout and JSON renderers stay interactive and lossless', () => {
  const callout = fmtBody('> [!TIP]\n> Prefer **relay-wait** for external builds.');
  assert.match(callout, /class="aui-callout aui-callout-tip"/);
  assert.match(callout, /class="aui-callout-title">Tip</);
  assert.match(callout, /<strong>relay-wait<\/strong>/);

  const json = fmtBody('{"status":"ok","count":42,"flags":{"safe":true}}');
  assert.match(json, /class="aui-json"/);
  assert.match(json, /class="aui-json-tag">JSON</);
  assert.match(json, /data-json-toggle/);
  assert.match(json, /class="jv-key">status</);
  assert.match(json, /class="jv-val jv-str">"ok"/);
  assert.match(json, /class="jv-val jv-num">42</);
  assert.match(json, /class="jv-val jv-bool">true</);
  assert.match(json, /data-code="c\d+"/);
  assert.ok(json.includes('3 keys'));
});

test('predictions expose calibrated margin and normalized entropy, and AutoUiMetrics tracks retraining telemetry', () => {
  const pred = classifyAutoUiBlock('{"status":"ok","count":42}');
  assert.ok(pred.margin >= 0 && pred.margin <= 1, `margin out of range: ${pred.margin}`);
  assert.ok(pred.entropy >= 0 && pred.entropy <= 1, `entropy out of range: ${pred.entropy}`);

  const lpred = classifyCodeLanguage('import java.util.List;\npublic class Demo {\n  @Override\n  public String toString() { return "ok"; }\n}');
  assert.equal(lpred.lang, 'java');
  assert.ok(lpred.margin >= 0 && lpred.margin <= 1);

  const metrics = new AutoUiMetrics();
  setAutoUiMetricsObserver((ev) => {
    if (ev.kind === 'block') metrics.recordBlock(ev.pred, !!ev.rejected);
    else metrics.recordLang(ev.pred);
  });
  try {
    fmtBody('{"status":"ok","count":42}');
    metrics.recordBlock({ label: 'kv', confidence: 0.61, margin: 0.12, features: pred.features }, true);
    metrics.recordOverride('doc_source_view');
  } finally {
    setAutoUiMetricsObserver(null);
  }
  const s = metrics.summary();
  assert.ok(s.blockTotal >= 2);
  assert.equal(s.rejectedByLabel.kv, 1);
  assert.equal(s.overrides.doc_source_view, 1);
  assert.ok(s.retrainCandidateCount >= 1);
  const jsonl = metrics.exportJsonl();
  const row = JSON.parse(jsonl.split('\n')[0]);
  assert.equal(row.k, 'b');
  assert.equal(row.reason, 'validator_reject');
  assert.equal(Buffer.from(row.x, 'base64').length, AUTO_UI_FEATURES.length);
});
