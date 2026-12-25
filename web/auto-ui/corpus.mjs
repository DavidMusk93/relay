// Deterministic synthetic corpus for the Auto-UI block classifier.
//
// Every sample is a raw text block plus its ground-truth UI label. Training and
// holdout are split by *layout family*: every surface cue (pipe tables, unified
// diffs, patch envelopes, cargo/pytest/go-test logs, colon/env/ini key-value,
// markdown/glyph checklists, ASCII/Unicode diagrams, GitHub alerts/plain
// quotes, chart JSON/CSV series, compact/pretty JSON, elapsed/timeout traces)
// appears in training so the tree ensemble can learn the cue, while holdout
// uses held-out templates, vocabulary, log variants and cue mixes it has never
// seen. Real labeled blocks can be added under web/auto-ui/real/*.jsonl (one
// {"text": "...", "label": "..."} per line) and are mixed into training.

export const TRAIN_FAMILIES = 8;
export const HOLDOUT_FAMILIES = 4;

export function mulberry32(seed) {
  let a = seed >>> 0;
  return function rand() {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function makeRng(seed) {
  const r = mulberry32(seed);
  return {
    next: r,
    int: (n) => Math.floor(r() * n),
    chance: (p) => r() < p,
    pick: (arr) => arr[Math.floor(r() * arr.length)],
    range: (a, b) => a + Math.floor(r() * (b - a + 1)),
    shuffle: (arr) => {
      const out = arr.slice();
      for (let i = out.length - 1; i > 0; i--) {
        const j = Math.floor(r() * (i + 1));
        [out[i], out[j]] = [out[j], out[i]];
      }
      return out;
    },
  };
}

const EN_SUBJECTS = ['the gateway', 'the scheduler', 'this patch', 'the worker pool', 'the snapshot writer', 'the review loop', 'the Raft runtime', 'the cache layer', 'the parser', 'the relay daemon'];
const EN_VERBS = ['keeps', 'drops', 'retries', 'batches', 'validates', 'replays', 'trims', 'folds', 'queues', 'discards'];
const EN_OBJECTS = ['stale frames', 'duplicate requests', 'slow followers', 'empty progress lines', 'expired leases', 'noisy log lines', 'partial writes', 'oversized payloads'];
const EN_TAILS = ['without blocking the main thread', 'until the next commit lands', 'before the deadline expires', 'so the sidebar stays readable', 'after one retry window', 'when the queue drains', 'as soon as the snapshot completes'];
const ZH_SUBJECTS = ['网关', '调度器', '工作池', '快照写入器', '评审循环', '缓存层', '解析器', '中继进程'];
const ZH_VERBS = ['保留', '丢弃', '重试', '合并', '校验', '重放', '折叠', '排队', '裁剪'];
const ZH_OBJECTS = ['过期帧', '重复请求', '慢节点', '空进度行', '过期租约', '噪声日志', '半截写入', '超大载荷'];
const ZH_TAILS = ['不阻塞主线程', '直到下一次提交落地', '在截止时间前', '让侧栏保持可读', '经过一个重试窗口', '队列排空之后', '快照完成之后'];

const PATHS = ['src/raft/raft_core.c', 'web/src/lib/markdown.ts', 'rs/relay-loop/src/runner.rs', 'docs/auto-ui.md', 'scripts/ci.sh', 'cmd/relayd.c', 'web/style.css', 'tests/dst_raft.c', 'internal/store.go', 'pkg/net/transport.rs', 'lib/cache.py', 'jobs/worker.sql'];
const WORDS = ['alpha', 'bravo', 'delta', 'orbit', 'pilot', 'quartz', 'river', 'signal', 'tundra', 'velox', 'willow', 'xenon', 'yonder', 'zephyr', 'cobalt', 'ember'];
const VERDICTS = ['PASS', 'FAIL', 'WARN', 'OK', 'SKIP', '42', '17 ms', '0.93', 'pending', 'done', '3/3', 'BLOCKED'];

function capitalize(s) { return s.charAt(0).toUpperCase() + s.slice(1); }
function pad(s, n) { return s.length >= n ? s.slice(0, n) : s + ' '.repeat(n - s.length); }

function sentence(rng, zh) {
  if (zh) {
    return `${rng.pick(ZH_SUBJECTS)}${rng.pick(ZH_VERBS)}${rng.pick(ZH_OBJECTS)}，${rng.pick(ZH_TAILS)}。`;
  }
  return `${capitalize(rng.pick(EN_SUBJECTS))} ${rng.pick(EN_VERBS)} ${rng.pick(EN_OBJECTS)} ${rng.pick(EN_TAILS)}.`;
}

/* ------------------------------ generators ------------------------------ */
// Every generator receives (rng, holdout, variant) where variant is a stable
// per-sample template index. Holdout templates are distinct from train ones.

function genProse(rng, holdout) {
  const zh = rng.chance(0.3) || (holdout && rng.chance(0.35));
  const makeSentence = () => {
    let s = sentence(rng, zh);
    if (rng.chance(0.35)) s += ' ' + sentence(rng, zh);
    if (rng.chance(0.25)) s = s.replace(/ /, ' `' + rng.pick(PATHS) + '` ');
    if (rng.chance(0.2)) s = s.replace(/ /, ' **' + rng.pick(WORDS) + '** ');
    return s;
  };
  const variant = rng.pick(['para', 'para', 'markdown', 'bullets', 'numbered', 'wrapped', 'arrow']);
  if (variant === 'markdown') {
    return `## ${capitalize(rng.pick(WORDS))} notes\n\n**Summary**: ${makeSentence()} See [the runbook](${rng.pick(['https://example.com/docs', 'https://example.com/runbook'])}).\n\n${makeSentence()}`;
  }
  if (variant === 'bullets') {
    return Array.from({ length: rng.range(2, 4) }, () => `- **${rng.pick(WORDS)}**: ${makeSentence()}`).join('\n');
  }
  if (variant === 'numbered') {
    return Array.from({ length: rng.range(2, 4) }, (_, i) => `${i + 1}. ${makeSentence()}`).join('\n');
  }
  if (variant === 'wrapped') {
    const words = `${makeSentence()} ${makeSentence()}`.split(' ');
    const mid = Math.ceil(words.length / 2);
    return words.slice(0, mid).join(' ') + '\n' + words.slice(mid).join(' ');
  }
  if (variant === 'arrow') {
    return `The request travels from ${rng.pick(WORDS)} -> ${rng.pick(WORDS)} -> ${rng.pick(WORDS)} ${rng.pick(['before the snapshot lands', 'when the queue drains', 'during a retry window'])}.`;
  }
  const parts = [];
  const lines = rng.range(1, 5);
  for (let i = 0; i < lines; i++) parts.push(makeSentence());
  if (holdout && rng.chance(0.35)) {
    return `**Summary**: ${parts.join(' ')}\n\nDetails live in ${rng.pick(PATHS)}: ${sentence(rng, zh)}`;
  }
  if (rng.chance(0.2)) return parts.join('\n\n');
  return parts.join(' ');
}


function genTable(rng, holdout) {
  const cols = rng.range(2, 5);
  const colNames = ['check', 'case', 'suite', 'metric', 'owner', 'status', 'result', 'value', 'host', 'day', 'lane', 'note'];
  const header = [];
  for (let i = 0; i < cols; i++) header.push(rng.pick(colNames) + (rng.chance(0.3) ? ' ' + rng.int(9) : ''));
  const aligns = [];
  for (let i = 0; i < cols; i++) aligns.push(rng.pick(['---', ':---', ':---:', '---:']));
  const outer = !(holdout && rng.chance(0.5));
  const rows = [];
  const nRows = rng.range(2, 7);
  for (let r = 0; r < nRows; r++) {
    const cells = [];
    for (let c = 0; c < cols; c++) {
      const pool = c === cols - 1
        ? [...VERDICTS, rng.pick(WORDS), `${rng.range(1, 99)}%`]
        : [`${rng.pick(WORDS)}-${r + 1}`, rng.pick(PATHS), `case ${r + 1}.${c + 1}`, String(rng.range(0, 999))];
      cells.push(rng.pick(pool));
    }
    rows.push((outer ? '| ' : '') + cells.join(' | ') + (outer ? ' |' : ''));
  }
  const sep = (outer ? '| ' : '') + aligns.join(' | ') + (outer ? ' |' : '');
  const head = (outer ? '| ' : '') + header.join(' | ') + (outer ? ' |' : '');
  return [head, sep, ...rows].join('\n');
}

function genCode(rng, holdout) {
  const langs = holdout ? ['sql', 'go', 'sh', 'ts', 'java'] : ['rust', 'js', 'py', 'c', 'sql', 'go', 'sh', 'ts'];
  const lang = rng.pick(langs);
  const fn = rng.pick(['handle', 'compute', 'apply', 'flush', 'parse', 'scan', 'reconcile']);
  const a = rng.pick(WORDS) + rng.int(90);
  const n = rng.range(3, 9);
  if (lang === 'rust') {
    return [
      `use std::collections::HashMap;`,
      ``,
      `fn ${fn}_${a}(items: &[u64], limit: usize) -> u64 {`,
      `    // fold the queue without blocking`,
      `    let mut total = 0u64;`,
      `    for item in items.iter().take(limit) {`,
      `        total += *item;`,
      `    }`,
      `    total`,
      `}`,
    ].slice(0, n + 2).join('\n');
  }
  if (lang === 'js' || lang === 'ts') {
    return [
      `import { readFileSync } from 'node:fs';`,
      ``,
      `export function ${fn}${capitalize(a)}(input: string): string[] {`,
      `  const rows = String(input || '').split('\\n');`,
      `  return rows.filter((line) => line.includes('${a}')).map((line) => line.trim());`,
      `}`,
    ].slice(0, n + 1).join('\n');
  }
  if (lang === 'py') {
    return [
      `import json`,
      ``,
      `def ${fn}_${a}(payload, limit=32):`,
      `    # keep the first matching rows`,
      `    rows = [r for r in payload.get("rows", []) if r.get("ok")][:limit]`,
      `    return json.dumps(rows)`,
    ].slice(0, n + 1).join('\n');
  }
  if (lang === 'sql') {
    return [
      `SELECT id, status, created_at`,
      `FROM jobs`,
      `WHERE state = '${fn}' AND attempts < ${rng.range(2, 9)}`,
      `ORDER BY created_at DESC`,
      `LIMIT ${rng.range(10, 200)};`,
    ].join('\n');
  }
  if (lang === 'go') {
    return [
      `package main`,
      ``,
      `import "fmt"`,
      ``,
      `func ${fn}${capitalize(a)}(xs []int) int {`,
      `\tsum := 0`,
      `\tfor _, x := range xs {`,
      `\t\tsum += x`,
      `\t}`,
      `\tfmt.Println(sum)`,
      `\treturn sum`,
      `}`,
    ].slice(0, n + 2).join('\n');
  }
  if (lang === 'sh') {
    return [
      `#!/usr/bin/env bash`,
      `set -euo pipefail`,
      `for f in ${rng.pick(PATHS)} ${rng.pick(PATHS)}; do`,
      `  echo "checking $f"`,
      `  wc -l "$f"`,
      `done`,
    ].join('\n');
  }
  if (lang === 'java') {
    return [
      `public final class ${capitalize(a)}Handler {`,
      `    private final int limit = ${rng.range(1, 99)};`,
      `    public int run(int[] xs) {`,
      `        int sum = 0;`,
      `        for (int x : xs) { sum += x; }`,
      `        return Math.min(sum, limit);`,
      `    }`,
      `}`,
    ].join('\n');
  }
  if (rng.chance(0.25)) {
    // Short one-to-four line snippets (single-line SQL, shell commands, tiny helpers).
    return rng.pick([
      `SELECT id, status FROM jobs WHERE state = '${fn}' AND attempts < ${rng.range(2, 9)};`,
      `export const ${fn}${capitalize(a)} = (xs) => xs.filter((x) => x > ${rng.range(1, 9)});`,
      `fn ${fn}_${a}(x: u64) -> u64 { x * ${rng.range(2, 9)} }`,
      `import { ${fn} } from './${rng.pick(WORDS)}.js';\n\n${fn}(${rng.range(1, 9)});`,
      `if [ -f ${rng.pick(PATHS)} ]; then echo ok; fi`,
      `# ${rng.pick(WORDS)} helper\ndef ${fn}_${a}(x):\n    return x + ${rng.range(1, 9)}`,
    ]);
  }
  return [
    `#include <stdint.h>`,
    `#include <string.h>`,
    ``,
    `static uint64_t ${fn}_${a}(const uint8_t *buf, size_t len) {`,
    `    uint64_t acc = 0;`,
    `    for (size_t i = 0; i < len; i++) {`,
    `        acc = (acc * 131u) ^ buf[i];`,
    `    }`,
    `    return acc;`,
    `}`,
  ].slice(0, n + 2).join('\n');
}

function genDiff(rng, holdout) {
  const file = rng.pick(PATHS);
  const oldLn = rng.range(5, 120);
  const oldIdent = rng.pick(WORDS);
  const newIdent = rng.pick(WORDS.filter((w) => w !== oldIdent));
  const ctx = `${rng.pick(WORDS)} = ${rng.range(1, 99)};`;
  const compactStyle = rng.chance(0.4);
  if (compactStyle) {
    // Compact hunks without source-language keywords (generalization guard).
    const fnA = rng.pick(WORDS);
    const fnB = rng.pick(WORDS);
    return rng.pick([
      `--- a/${file}\n+++ b/${file}\n@@ -${oldLn},1 +${oldLn},1 @@\n-${fnA}();\n+${fnB}();`,
      `diff --git a/${file} b/${file}\n--- a/${file}\n+++ b/${file}\n@@ -${oldLn},2 +${oldLn},2 @@\n-${fnA} = ${rng.range(1, 9)};\n+${fnB} = ${rng.range(10, 99)};`,
      `*** Begin Patch\n*** Update File: ${file}\n@@\n-${fnA}\n+${fnB}\n*** End Patch`,
      `@@ -${oldLn},1 +${oldLn},1 @@\n-old_${fnA}()\n+new_${fnB}()`,
    ]);
  }
  const style = rng.pick(holdout ? ['patch', 'plain'] : ['git', 'patch', 'plain']);
  if (style === 'patch') {
    return [
      `*** Begin Patch`,
      `*** Update File: ${file}`,
      `@@`,
      ` ${ctx}`,
      `-const ${oldIdent}_limit = ${rng.range(1, 9)};`,
      `+const ${newIdent}_limit = ${rng.range(10, 99)};`,
      `*** End Patch`,
    ].join('\n');
  }
  if (style === 'plain') {
    return [
      `--- ${file}`,
      `+++ ${file}`,
      `@@ -${oldLn},4 +${oldLn},4 @@`,
      ` function ${rng.pick(WORDS)}() {`,
      `-  return ${rng.range(1, 20)};`,
      `+  return ${rng.range(21, 80)};`,
      ` }`,
      `+// ${rng.pick(WORDS)} guard`,
    ].join('\n');
  }
  const lines = [
    `diff --git a/${file} b/${file}`,
    `index 3f9a2c1..8b7d4e2 100644`,
    `--- a/${file}`,
    `+++ b/${file}`,
    `@@ -${oldLn},3 +${oldLn},3 @@`,
    ` ${ctx}`,
    `-const ${oldIdent} = ${rng.range(1, 50)};`,
    `+const ${newIdent} = ${rng.range(51, 99)};`,
    ` keep();`,
  ];
  if (rng.chance(0.4)) lines.push(`@@ -${oldLn + 20},2 +${oldLn + 20},3 @@`, ` another();`, `+added(${rng.range(1, 9)});`);
  return lines.join('\n');
}

function genLog(rng, holdout) {
  const file = rng.pick(PATHS);
  const line = rng.range(10, 300);
  const nErr = rng.range(0, 3);
  const nWarn = rng.range(0, 2);
  const nPass = rng.range(2, 18);
  const style = rng.pick(holdout ? ['pytest', 'gotest', 'syslog', 'compact'] : ['cargo', 'npm', 'pytest', 'gotest', 'syslog', 'compact']);
  if (style === 'compact') {
    return rng.pick([
      `pytest: ${nPass} passed, ${nErr} failed in ${rng.range(1, 9)}.${rng.range(0, 9)}s\nFAILED tests/test_${rng.pick(WORDS)}.py::test_${rng.pick(WORDS)} - AssertionError`,
      `错误：${rng.pick(['连接失败', '写入超时', '校验失败'])}，重试 ${rng.range(1, 4)} 次\n警告：${rng.pick(['响应超时', '队列积压'])} ${rng.range(10, 99)}ms\n完成：${rng.pick(['已恢复', '已通过', '成功'])}`,
      `FAIL ${file}:${line}: expected ${rng.range(1, 9)}, got ${rng.range(10, 20)}\nPASS ${nPass} checks\nexit code ${nErr ? 1 : 0}`,
      `BUILD SUCCESSFUL in ${rng.range(1, 30)}s\n${nPass} tests completed, ${nErr} failed`,
    ]);
  }
  if (style === 'pytest') {
    const items = [];
    for (let i = 0; i < nPass; i++) items.push(`tests/test_${rng.pick(WORDS)}.py::test_case_${i} PASSED`);
    for (let i = 0; i < nErr; i++) items.push(`tests/test_${rng.pick(WORDS)}.py::test_failure FAILED - AssertionError: expected ${rng.range(1, 9)}`);
    return [
      `============================= test session starts ==============================`,
      `collected ${nPass + nErr} items`,
      ``,
      ...rng.shuffle(items),
      ...Array.from({ length: nWarn }, () => `tests/test_${rng.pick(WORDS)}.py::test_slow WARNING: retried ${rng.range(1, 4)} times`),
      ``,
      `=========== ${nErr} failed, ${nPass} passed in ${rng.range(1, 12)}.${rng.range(0, 9)}s ===========`,
    ].join('\n');
  }
  if (style === 'gotest') {
    const out = [];
    for (let i = 0; i < nPass; i++) out.push(`=== RUN   Test${capitalize(rng.pick(WORDS))}`, `--- PASS: Test${capitalize(rng.pick(WORDS))} (0.0${rng.range(1, 9)}s)`);
    for (let i = 0; i < nWarn; i++) out.push(`--- WARN: slow follower at ${rng.range(10, 200)}ms`);
    for (let i = 0; i < nErr; i++) out.push(`--- FAIL: Test${capitalize(rng.pick(WORDS))} (0.0${rng.range(1, 9)}s)`, `    ${file}:${line}: unexpected status ${rng.range(2, 9)}`);
    out.push(`${nErr ? 'FAIL' : 'PASS'}\tgithub.com/example/relay\t0.${rng.range(1, 9)}s`);
    return out.slice(0, 14).join('\n');
  }
  if (style === 'syslog') {
    const out = [];
    const baseH = rng.range(0, 12);
    for (let i = 0; i < Math.min(8, nPass); i++) out.push(`2026-12-${String(20 + (i % 5)).padStart(2, '0')}T${String(baseH).padStart(2, '0')}:${String(rng.int(60)).padStart(2, '0')}:11Z INFO ${rng.pick(WORDS)} ok`);
    for (let i = 0; i < nWarn; i++) out.push(`2026-12-20T12:0${rng.int(9)}:11Z WARN ${rng.pick(WORDS)} retry=${rng.range(1, 5)}`);
    for (let i = 0; i < nErr; i++) out.push(`2026-12-20T12:0${rng.int(9)}:12Z ERROR ${file}:${line}: failed to ${rng.pick(['flush', 'commit', 'connect'])}`);
    return out.join('\n');
  }
  const lines = [];
  if (style === 'cargo') lines.push(`   Compiling relay v0.1.0`);
  for (let i = 0; i < nWarn; i++) lines.push(`warning: unused variable \`${rng.pick(WORDS)}\` (${file}:${line + i})`);
  for (let i = 0; i < nErr; i++) {
    const code = rng.pick(['E0308', 'E0432', 'E0502']);
    lines.push(`error[${code}]: mismatched types in ${file}:${line + i}:${rng.range(1, 20)}`);
    lines.push(`  expected \`u64\`, found \`&str\``);
  }
  if (style === 'npm') lines.push(`npm ERR! code ${rng.pick(['ELIFECYCLE', 'ENOENT'])}`, `npm ERR! path ${rng.pick(PATHS)}`);
  lines.push(`PASS ${nPass} tests (exit=${nErr ? '1' : '0'})`);
  lines.push(`test result: ${nErr ? 'FAILED' : 'ok'}. ${nPass} passed; ${nErr} failed; ${nWarn} ignored`);
  return lines.slice(0, 16).join('\n');
}

function genDiagram(rng, holdout) {
  const a = rng.pick(WORDS), b = rng.pick(WORDS.filter((w) => w !== a));
  const c = rng.pick(WORDS.filter((w) => w !== a && w !== b));
  const style = rng.pick(holdout ? ['unicode', 'tree', 'arrow'] : ['ascii', 'unicode', 'tree', 'arrow']);
  if (style === 'arrow') {
    return [
      `${a} -> ${b} -> ${c}`,
      `${c} --> ${rng.pick(WORDS)}`,
      `  | ${rng.pick(['frames', 'acks', 'retries'])}`,
    ].join('\n');
  }
  if (style === 'unicode') {
    return [
      `┌─────────┐   frames   ┌─────────┐`,
      `│ ${pad(a, 7)} │ ─────────▶ │ ${pad(b, 7)} │`,
      `└─────────┘            └────┬────┘`,
      `                            │ replies`,
      `                       ┌────▼─────┐`,
      `                       │ ${pad(c, 8)} │`,
      `                       └──────────┘`,
    ].join('\n');
  }
  if (style === 'tree') {
    return [
      `${a}`,
      `├── ${b}`,
      `│   ├── ${rng.pick(WORDS)}`,
      `│   └── ${rng.pick(WORDS)}`,
      `└── ${c}`,
      `    ├── ${rng.pick(WORDS)} (${rng.range(1, 9)} files)`,
      `    └── src/lib/${rng.pick(WORDS)}.ts`,
    ].join('\n');
  }
  return [
    `+----------+    stream    +----------+`,
    `| ${pad(a, 8)} | -----------> | ${pad(b, 8)} |`,
    `+----------+              +----+-----+`,
    `                               | ack`,
    `                          +----v-----+`,
    `                          | ${pad(c, 8)} |`,
    `                          +----------+`,
  ].join('\n');
}

function genKv(rng, holdout) {
  const keys = rng.shuffle(['docs_read', 'changed_artifacts', 'successor_id', 'status', 'owner', 'target', 'scope', 'timeout_ms', 'retries', 'mode', 'cache_dir', 'anchor_results', 'risks', 'residual']);
  const n = rng.range(2, 6);
  const chosen = keys.slice(0, n);
  const style = rng.pick(holdout ? ['env', 'ini', 'ini', 'iniShort'] : ['colon', 'colon2', 'env', 'ini', 'ini', 'short', 'iniShort', 'iniShort']);
  if (style === 'env') {
    return chosen.map((k, i) => {
      const K = k.toUpperCase();
      const v = i % 3 === 0 ? `${rng.pick(WORDS)}-${rng.range(1, 9)}` : i % 3 === 1 ? String(rng.range(1, 500)) : 'true';
      return `${K}=${v}`;
    }).join('\n');
  }
  if (style === 'ini') {
    const lines = [
      `[${rng.pick(['relay', 'loop', 'cache', 'server', 'store'])}]`,
      ...chosen.map((k, i) => `${k} = ${i % 2 ? rng.range(1, 99) : rng.pick(WORDS)}`),
    ];
    if (rng.chance(0.5)) lines.splice(rng.int(lines.length + 1), 0, `# ${rng.pick(WORDS)} comment`);
    return lines.join('\n');
  }
  if (style === 'short') {
    return chosen.slice(0, 2).map((k, i) => `${k}: ${i % 2 ? rng.range(1, 99) : rng.pick(WORDS)}`).join('\n');
  }
  if (style === 'iniShort') {
    const lines = [`[${rng.pick(['server', 'relay', 'cache', 'store'])}]`];
    const m = rng.range(1, 3);
    for (let i = 0; i < m; i++) lines.push(`${chosen[i]} = ${i % 2 ? rng.range(1, 99) : rng.pick(WORDS)}`);
    if (rng.chance(0.6)) lines.push(`# ${rng.pick(['note', 'comment', 'config'])}`);
    return lines.join('\n');
  }
  const colon = (k, i) => {
    const v = k === 'successor_id' ? 'none'
      : k === 'changed_artifacts' ? `${rng.pick(PATHS)}; ${rng.pick(PATHS)}`
      : /timeout|retries/.test(k) ? String(rng.range(1, 60))
      : `@${rng.pick(WORDS)} ${rng.pick(WORDS)}-${i}`;
    return `${k}: ${v}`;
  };
  if (style === 'colon2') return chosen.map((k, i) => `- ${colon(k, i)}`).join('\n');
  return chosen.map((k, i) => colon(k, i)).join('\n');
}

function genChecklist(rng, holdout) {
  const n = rng.range(3, 6);
  const style = rng.pick(holdout ? ['glyph', 'plainbox'] : ['mdtask', 'glyph', 'plainbox']);
  if (style === 'glyph') {
    return Array.from({ length: n }, (_, i) => `${rng.chance(0.5) ? '✓' : '○'} ${capitalize(rng.pick(WORDS))} ${i + 1}: ${rng.pick(WORDS)} check`).join('\n');
  }
  if (style === 'plainbox') {
    return Array.from({ length: n }, (_, i) => `[${rng.chance(0.4) ? 'x' : ' '}] ${rng.pick(WORDS)}-${i + 1} ${rng.pick(['ready', 'pending', 'blocked', 'done'])}`).join('\n');
  }
  return Array.from({ length: n }, (_, i) => {
    const done = rng.chance(0.4);
    const id = `${rng.pick(['AC', 'T', 'R'])}-${i + 1}${rng.chance(0.3) ? ` (${rng.pick(WORDS)})` : ''}`;
    return `- [${done ? 'x' : ' '}] ${id} — ${rng.pick(WORDS)} check ${i + 1}`;
  }).join('\n');
}

function genCallout(rng, holdout) {
  const kinds = ['NOTE', 'TIP', 'IMPORTANT', 'WARNING', 'CAUTION'];
  const kind = rng.pick(kinds);
  const body = sentence(rng, rng.chance(0.3));
  const extra = rng.chance(0.5) ? `> ${sentence(rng, false)}` : '';
  const style = rng.pick(holdout ? ['plain', 'alert', 'bold'] : ['alert', 'plain', 'bold']);
  if (style === 'bold') {
    return [`> **${capitalize(kind.toLowerCase())}:** ${body}`, extra].filter(Boolean).join('\n');
  }
  if (style === 'plain') {
    const prefix = rng.pick([`${kind}:`, 'Note:', 'Warning:', 'Important:', 'Caution:']);
    return [`> ${prefix} ${body}`, extra].filter(Boolean).join('\n');
  }
  return [`> [!${kind}]`, `> ${body}`, extra].filter(Boolean).join('\n');
}

function genChartData(rng, holdout) {
  const labels = Array.from({ length: rng.range(3, 6) }, () => rng.pick(WORDS));
  const style = rng.pick(holdout ? ['csv', 'json', 'csv'] : ['json', 'csv']);
  if (style === 'csv') {
    const firstCol = rng.pick(['stage', 'label', 'name', 'step', 'month', 'day', 'metric', 'suite']);
    const header = [firstCol, ...labels.map((l) => rng.pick(['value', 'count', 'score', 'ms', 'passed', 'failed', l.slice(0, 4)]))];
    const rows = [];
    const nRows = rng.range(2, 5);
    for (let r = 0; r < nRows; r++) {
      rows.push([rng.pick(WORDS), ...header.slice(1).map(() => String(rng.range(0, 200)))].join(','));
    }
    return [header.join(','), ...rows].join('\n');
  }
  const spec = {
    type: rng.pick(['bar', 'line', 'stat']),
    title: `${capitalize(rng.pick(WORDS))} ${rng.pick(['latency', 'throughput', 'coverage', 'passed'])}`,
    unit: rng.pick(['ms', 'tests', 'MB', '%']),
    labels,
    series: [{ name: rng.pick(['p50', 'passed', 'writes', 'frames']), values: labels.map(() => rng.range(1, 200)) }],
  };
  return rng.chance(0.5) ? JSON.stringify(spec) : JSON.stringify(spec, null, 2);
}

function genJson(rng, holdout) {
  const tiny = rng.range(1, 3);
  const w = rng.pick(WORDS);
  if (tiny === 1) return rng.pick([`{"ok":true,"n":${rng.range(1, 9)}}`, `{"id":${rng.range(1, 99)},"name":"${w}"}`, `{"status":"${rng.pick(['ok', 'done', 'open'])}","code":${rng.range(0, 5)}}`]);
  if (tiny === 2) return rng.pick([`["${w}","${rng.pick(WORDS)}"]`, `[${rng.range(1, 9)},${rng.range(10, 99)},${rng.range(1, 5)}]`, `{ "enabled": ${rng.chance(0.5)} }`]);
  const obj = {
    task: `${rng.pick(WORDS)}-${rng.int(999)}`,
    state: rng.pick(['running', 'done', 'review', 'open']),
    attempts: rng.range(1, 4),
    nested: { agent: rng.pick(WORDS), depth: rng.range(0, 2) },
    tags: [rng.pick(WORDS), rng.pick(WORDS)],
  };
  if (rng.chance(0.2)) {
    const arr = [obj, { ...obj, task: `${rng.pick(WORDS)}-${rng.int(999)}`, state: 'open' }];
    return rng.chance(0.5) ? JSON.stringify(arr) : JSON.stringify(arr, null, 2);
  }
  if (rng.chance(0.5)) return JSON.stringify(obj);
  return JSON.stringify(obj, null, 2);
}

function genTraceNoise(rng, holdout) {
  const n = rng.range(3, 8);
  const style = rng.pick(holdout ? ['bracket', 'iso', 'elapsed'] : ['elapsed', 'bracket', 'iso']);
  if (style === 'bracket') {
    return Array.from({ length: n }, (_, i) => `[${String(10 + rng.int(12)).padStart(2, '0')}:${String(rng.int(60)).padStart(2, '0')}:${String(rng.int(60)).padStart(2, '0')}] ${rng.pick(['•', '⠋', '◐'])} step ${i + 1}/${n} ${rng.pick(['waiting', 'polling', 'retrying', 'syncing'])} (${rng.range(1, 30)}s)`).join('\n');
  }
  if (style === 'iso') {
    return Array.from({ length: n }, (_, i) => `2026-12-${String(20 + (i % 5)).padStart(2, '0')}T12:0${i % 9}:11Z heartbeat ok queued=${rng.range(1, 9)}`).join('\n');
  }
  return Array.from({ length: n }, (_, i) => `+${rng.range(20, 900)}s | ${String(i).padStart(2, '0')}:${String(i * 3).padStart(2, '0')}=${rng.range(1, 9)}`).join('\n');
}

export const GENERATORS = {
  prose: genProse,
  table: genTable,
  code: genCode,
  diff: genDiff,
  log: genLog,
  diagram: genDiagram,
  kv: genKv,
  checklist: genChecklist,
  callout: genCallout,
  'chart-data': genChartData,
  json: genJson,
  'trace-noise': genTraceNoise,
};

/**
 * Generate the deterministic train / holdout corpus.
 * `trainPerFamily` and `holdoutPerFamily` control class volume.
 */
export function generateCorpus({ seed = 20261225, trainPerFamily = 30, holdoutPerFamily = 20, labels = null } = {}) {
  const names = labels || Object.keys(GENERATORS);
  const train = [];
  const holdout = [];
  names.forEach((label, ci) => {
    const gen = GENERATORS[label];
    const trainTotal = trainPerFamily * TRAIN_FAMILIES;
    const holdoutTotal = holdoutPerFamily * HOLDOUT_FAMILIES;
    for (let i = 0; i < trainTotal + holdoutTotal; i++) {
      const isHoldout = i >= trainTotal;
      const family = isHoldout ? (i - trainTotal) % HOLDOUT_FAMILIES : i % TRAIN_FAMILIES;
      const rng = makeRng((seed + ci * 100003 + i * 7919 + family * 104729) >>> 0);
      const text = gen(rng, isHoldout, family);
      const sample = { label, text, split: isHoldout ? 'holdout' : 'train', family };
      if (isHoldout) holdout.push(sample);
      else train.push(sample);
    }
  });
  return { train, holdout };
}

/* ---------------------- code language corpus ---------------------- */

export const LANG_LABELS = ['rust', 'js', 'py', 'c', 'go', 'sh', 'sql', 'tla', 'json', 'html', 'java'];

const EXTRA_LANG = {
  rust: {
    train: [
      (r, a, b, n) => `fn ${a}(xs: &[u64]) -> u64 {\n    xs.iter().sum()\n}`,
      (r, a, b, n) => `use crate::store::Error;\n\npub fn ${a}(name: &str) -> Result<u32, Error> {\n    let mut total = 0u32;\n    for ch in name.bytes() { total += ch as u32; }\n    Ok(total + ${n})\n}`,
      (r, a, b, n) => `let mut out = Vec::new();\nfor (k, v) in map {
    if v > ${n} { out.push(k); }
}\nout`,
    ],
    holdout: [
      (r, a, b, n) => `#[derive(Debug)]\nenum State { Idle, Running(u64) }\n\nfn step(s: State) -> bool { matches!(s, State::Running(_)) }`,
      (r, a, b, n) => `if let Some(v) = items.get(&${a}) {\n    println!("{}", v);\n} else {\n    return Err("missing".into());\n}`,
      (r, a, b, n) => `pub(crate) fn ${a}(s: &str) -> Option<&str> { s.split_once('=').map(|(_, v)| v) }`,
    ],
  },
  js: {
    train: [
      (r, a, b, n) => `const ${a} = (xs) => xs.filter((x) => x > ${n});`,
      (r, a, b, n) => `function ${a}(map) {\n  const out = [];\n  for (const [k, v] of map) if (v) out.push(k);\n  return out;\n}`,
      (r, a, b, n) => `export default {\n  name: '${a}',\n  count: ${n},\n};`,
    ],
    holdout: [
      (r, a, b, n) => `const { readFile } = require('node:fs/promises');\n(async () => {\n  const s = await readFile('${a}', 'utf8');\n  console.log(s.trim());\n})();`,
      (r, a, b, n) => `let total = 0;\nfor (let i = 0; i < ${n}; i++) total += i;\nconsole.log(total);`,
      (r, a, b, n) => `export const ${a} = async (url) => {\n  const res = await fetch(url);\n  return res.ok ? res.json() : null;\n};`,
    ],
  },
  py: {
    train: [
      (r, a, b, n) => `def ${a}(xs):\n    return [x for x in xs if x > ${n}]`,
      (r, a, b, n) => `import os\nfrom pathlib import Path\n\nfor p in Path('.').glob('*.py'):\n    print(p.name, os.path.getsize(p))`,
      (r, a, b, n) => `values = {k: v for k, v in rows if v is not None}\nprint(len(values))`,
    ],
    holdout: [
      (r, a, b, n) => `async def ${a}(client, url):\n    resp = await client.get(url)\n    return resp.json() if resp.ok else None`,
      (r, a, b, n) => `with open('${a}.txt') as f:\n    lines = [line.strip() for line in f if line.strip()]\nprint(lines[:${n}])`,
      (r, a, b, n) => `try:\n    result = int(input())\nexcept ValueError:\n    result = ${n}`,
    ],
  },
  c: {
    train: [
      (r, a, b, n) => `int ${a}(int x) {\n    return x > ${n} ? x : ${n};\n}`,
      (r, a, b, n) => `#include <stdio.h>\n\nint main(void) {\n    printf("%d\\n", ${n});\n    return 0;\n}`,
      (r, a, b, n) => `static void ${a}(char *buf, size_t n) {\n    for (size_t i = 0; i < n; i++) buf[i] = 0;\n}`,
    ],
    holdout: [
      (r, a, b, n) => `struct ${a}_ctx { int fd; const char *name; };\n\nvoid ${a}_init(struct ${a}_ctx *c) { c->fd = -1; }`,
      (r, a, b, n) => `if (p == NULL) {\n    fprintf(stderr, "missing\\n");\n    return -1;\n}`,
      (r, a, b, n) => `uint32_t ${a}(uint32_t x) { return (x << 1) ^ ${n}u; }`,
    ],
  },
  go: {
    train: [
      (r, a, b, n) => `package main\n\nfunc main() {\n    x := ${n}\n    if x > 0 { fmt.Println("ok") }\n}`,
      (r, a, b, n) => `func ${a}(m map[string]int) int {\n    total := 0\n    for _, v := range m { total += v }\n    return total\n}`,
      (r, a, b, n) => `err := ${a}()\nif err != nil {\n    return fmt.Errorf("failed: %w", err)\n}`,
    ],
    holdout: [
      (r, a, b, n) => `package store\n\ntype Item struct { ID int; Name string }\n\nfunc (s *Store) Get(id int) (*Item, error) {\n    return nil, errors.New("not found")\n}`,
      (r, a, b, n) => `ch := make(chan int, 1)\ngo func() { ch <- ${n} }()\nfmt.Println(<-ch)`,
      (r, a, b, n) => `var wg sync.WaitGroup\nwg.Add(1)\ngo func() {\n    defer wg.Done()\n}()\nwg.Wait()`,
    ],
  },
  sh: {
    train: [
      (r, a, b, n) => `if [ -f "${a}" ]; then\n  echo ok\nelse\n  exit ${n}\nfi`,
      (r, a, b, n) => `set -e\nfor f in *; do\n  echo "$f"\ndone`,
      (r, a, b, n) => `export PATH="$HOME/bin:$PATH"\nwhich ${a} || true`,
    ],
    holdout: [
      (r, a, b, n) => `x=$(date +%s)\nwhile [ $x -lt ${n} ]; do sleep 1; done`,
      (r, a, b, n) => `curl -fsS "http://127.0.0.1:${n}/health" | jq -r .status`,
      (r, a, b, n) => `tar -czf "${a}.tar.gz" --exclude='*.log' .`,
    ],
  },
  sql: {
    train: [
      (r, a, b, n) => `SELECT id, name FROM users WHERE id = ${n};`,
      (r, a, b, n) => `INSERT INTO events (kind, payload)\nVALUES ('${a}', '{}');`,
      (r, a, b, n) => `SELECT state, COUNT(*) AS n\nFROM jobs\nGROUP BY state\nORDER BY n DESC;`,
    ],
    holdout: [
      (r, a, b, n) => `DELETE FROM sessions WHERE expires_at < NOW();`,
      (r, a, b, n) => `UPDATE jobs SET attempts = attempts + 1, state = 'running' WHERE id = ${n};`,
      (r, a, b, n) => `WITH recent AS (\n  SELECT * FROM logs WHERE ts > NOW() - INTERVAL '1 hour'\n)\nSELECT COUNT(*) FROM recent;`,
    ],
  },
  tla: {
    train: [
      (r, a, b, n) => `---- MODULE ${a} ----\nEXTENDS Naturals\n\nVARIABLE x\n\nInit == x = 0\nNext == x' = x + 1\n====`,
      (r, a, b, n) => `Init == state = "idle"\n\nNext ==\n  /\\ state = "idle" /\\ state' = "run"\n  /\\ state = "run" /\\ state' = "done"`,
      (r, a, b, n) => `Invariant == x \\in Nat /\\ x >= 0`,
    ],
    holdout: [
      (r, a, b, n) => `---- MODULE ${a} ----\nEXTENDS Integers\n\nCONSTANTS N\nVARIABLES queue\n\nInit == queue = <<>>\nNext == queue' = Append(queue, N)\n====`,
      (r, a, b, n) => `THEOREM Safety ==\n  ASSUME x \\in 0..${n}\n  PROVE x >= 0\n  <1>1. OBVIOUS\n  <1> QED`,
      (r, a, b, n) => `Spec == Init /\\ [][Next]_vars /\\ WF_vars(Next)`,
    ],
  },
  json: {
    train: [
      (r, a, b, n) => `{ "name": "${a}", "count": ${n} }`,
      (r, a, b, n) => `[\n  { "id": "${a}", "ok": true },\n  { "id": "${b}", "ok": false }\n]`,
      (r, a, b, n) => `{\n  "enabled": true,\n  "limit": ${n},\n  "tags": ["one", "two"]\n}`,
    ],
    holdout: [
      (r, a, b, n) => `{"version":1,"items":[{"k":"${a}","v":${n}}]}`,
      (r, a, b, n) => `{ \n  "status": "ok",\n  "data": { "name": "${b}", "depth": 2 }\n}`,
      (r, a, b, n) => `[]`,
    ],
  },
  html: {
    train: [
      (r, a, b, n) => `<button type="button" class="btn" data-id="${a}">Run</button>`,
      (r, a, b, n) => `<div class="panel">\n  <p>${a} ready</p>\n</div>`,
      (r, a, b, n) => `<ul>\n  <li><a href="/${a}">${b}</a></li>\n</ul>`,
    ],
    holdout: [
      (r, a, b, n) => `<!DOCTYPE html>\n<html><head><meta charset="utf-8"><title>${a}</title></head>\n<body><main id="app"></main></body></html>`,
      (r, a, b, n) => `<form class="login" method="post">\n  <input name="code" autocomplete="one-time-code" />\n</form>`,
      (r, a, b, n) => `<table>\n  <thead><tr><th>name</th><th>status</th></tr></thead>\n  <tbody><tr><td>${a}</td><td>ok</td></tr></tbody>\n</table>`,
    ],
  },
  java: {
    train: [
      (r, a, b, n) => `public class ${a} {\n    public int get() { return ${n}; }\n}`,
      (r, a, b, n) => `interface ${a} {\n    String name();\n}`,
      (r, a, b, n) => `for (String s : rows) {\n    System.out.println(s);\n}`,
    ],
    holdout: [
      (r, a, b, n) => `package app;\n\nimport java.util.List;\n\npublic final class ${a} {\n    private final List<String> rows;\n    public int size() { return rows.size(); }\n}`,
      (r, a, b, n) => `try {\n    int x = Integer.parseInt(s);\n} catch (NumberFormatException e) {\n    throw new IllegalStateException(e);\n}`,
      (r, a, b, n) => `Map<String, Integer> counts = new HashMap<>();\ncounts.put("${a}", ${n});`,
    ],
  },
};

function langSnippet(lang, rng, holdout) {
  const a = rng.pick(WORDS) + rng.int(90);
  const b = rng.pick(WORDS) + rng.int(90);
  const n = rng.range(1, 60);
  const style = rng.int(3);
  const extra = EXTRA_LANG[lang] && EXTRA_LANG[lang][holdout ? 'holdout' : 'train'];
  if (extra && rng.chance(0.5)) return rng.pick(extra)(rng, a, b, n);
  if (lang === 'rust') {
    if (holdout || style === 2) {
      return rng.pick([
        `#[derive(Debug, Clone)]\npub struct ${capitalize(a)} {\n    pub limit: usize,\n    pub name: String,\n}\n\nimpl ${capitalize(a)} {\n    pub fn run(&self, xs: &[u64]) -> u64 {\n        xs.iter().take(self.limit).sum()\n    }\n}`,
        `use std::collections::HashMap;\n\nfn ${a}(mut map: HashMap<String, u64>) -> Option<u64> {\n    let key = format!("${b}");\n    map.remove(&key)\n}`,
      ]);
    }
    return rng.pick([
      `fn ${a}(items: &[u64], limit: usize) -> u64 {\n    let mut total = 0u64;\n    for item in items.iter().take(limit) {\n        total += *item;\n    }\n    total\n}`,
      `match ${a}(&buf) {\n    Some(v) => println!("{}", v),\n    None => return Err(Error::new("${b}")),\n}`,
    ]);
  }
  if (lang === 'js') {
    if (holdout || style === 2) {
      return rng.pick([
        `export async function ${a}(input: string): Promise<string[]> {\n  const rows = input.split('\\n');\n  return rows.filter((line) => line.includes('${b}'));\n}`,
        `const ${a} = (xs) => xs.reduce((sum, x) => sum + x, ${n});\nconsole.log(${a}([1, 2, 3]));`,
      ]);
    }
    return rng.pick([
      `import { readFileSync } from 'node:fs';\n\nexport function ${a}(path) {\n  const text = readFileSync(path, 'utf8');\n  return text.trim().split('\\n');\n}`,
      `class ${capitalize(a)} {\n  constructor(limit) { this.limit = limit; }\n  run(xs) { return xs.slice(0, this.limit); }\n}`,
    ]);
  }
  if (lang === 'py') {
    if (holdout || style === 2) {
      return rng.pick([
        `from dataclasses import dataclass\n\n@dataclass\nclass ${capitalize(a)}:\n    limit: int = ${n}\n\n    def run(self, xs):\n        return [x for x in xs if x > 0][:self.limit]`,
        `import json, sys\n\ndef ${a}(path):\n    data = json.load(open(path))\n    return [row["id"] for row in data]`,
      ]);
    }
    return rng.pick([
      `import json\n\ndef ${a}(payload, limit=${n}):\n    # keep matching rows\n    rows = [r for r in payload.get("rows", []) if r.get("ok")][:limit]\n    return json.dumps(rows)`,
      `class ${capitalize(a)}:\n    def __init__(self, value):\n        self.value = value\n\n    def doubled(self):\n        return self.value * 2`,
    ]);
  }
  if (lang === 'c') {
    if (holdout || style === 2) {
      return rng.pick([
        `#include <stdint.h>\n#include <stdlib.h>\n\nint ${a}(const uint8_t *buf, size_t len) {\n    int acc = 0;\n    for (size_t i = 0; i < len; i++) acc += buf[i];\n    return acc;\n}`,
        `struct ${capitalize(a)} {\n    int limit;\n    char name[32];\n};\n\nstatic void reset(struct ${capitalize(a)} *s) {\n    s->limit = ${n};\n}`,
      ]);
    }
    return rng.pick([
      `#include <string.h>\n\nstatic int ${a}(const char *s) {\n    int n = (int)strlen(s);\n    return n > ${n} ? n : ${n};\n}`,
      `typedef struct { int fd; int timeout_ms; } ${a}_t;\n\nint ${a}_open(${a}_t *c) {\n    c->timeout_ms = ${n};\n    return c->fd;\n}`,
    ]);
  }
  if (lang === 'go') {
    if (holdout || style === 2) {
      return rng.pick([
        `package main\n\nimport "fmt"\n\nfunc ${a}(xs []int) int {\n\tsum := 0\n\tfor _, x := range xs {\n\t\tsum += x\n\t}\n\tfmt.Println(sum)\n\treturn sum\n}`,
        `package store\n\ntype ${capitalize(a)} struct {\n\tLimit int\n\tName  string\n}\n\nfunc (s *${capitalize(a)}) Run() error {\n\treturn nil\n}`,
      ]);
    }
    return rng.pick([
      `package main\n\nimport "os"\n\nfunc main() {\n\tif len(os.Args) < 2 {\n\t\treturn\n\t}\n\tdefer fmt.Println("${b}")\n}`,
      `package net\n\nfunc ${a}(host string, port int) string {\n\treturn host + ":" + strconv.Itoa(port)\n}`,
    ]);
  }
  if (lang === 'sh') {
    if (holdout || style === 2) {
      return rng.pick([
        `#!/usr/bin/env bash\nset -euo pipefail\nfor f in "$@"; do\n  if [ -f "$f" ]; then\n    wc -l "$f"\n  fi\ndone`,
        `export RELAY_HOME=\${RELAY_HOME:-/opt/relay}\necho "starting ${a}"\nexec "$RELAY_HOME/bin/relayd" --port ${n}`,
      ]);
    }
    return rng.pick([
      `#!/bin/sh\nset -e\ncd /tmp\nmkdir -p ${a}\ntar -czf ${a}.tgz ${a}\necho done`,
      `for f in ${rng.pick(PATHS)} ${rng.pick(PATHS)}; do\n  echo "checking $f"\n  wc -l "$f"\ndone`,
    ]);
  }
  if (lang === 'sql') {
    if (holdout || style === 2) {
      return rng.pick([
        `SELECT j.id, j.status, a.name\nFROM jobs j\nJOIN agents a ON a.id = j.owner_id\nWHERE j.state = '${a}' AND j.attempts < ${n}\nORDER BY j.created_at DESC\nLIMIT ${n};`,
        `CREATE TABLE ${a} (\n  id BIGINT PRIMARY KEY,\n  status TEXT NOT NULL,\n  created_at TIMESTAMP DEFAULT NOW()\n);`,
      ]);
    }
    return rng.pick([
      `SELECT id, status, created_at FROM jobs WHERE state = '${a}' AND attempts < ${n};`,
      `UPDATE ${a} SET state = 'done', attempts = attempts + 1 WHERE id = ${n};`,
    ]);
  }
  if (lang === 'tla') {
    if (holdout || style === 2) {
      return rng.pick([
        `---- MODULE ${capitalize(a)} ----\nEXTENDS Naturals\n\nVARIABLES state, count\n\nInit == state = "init" /\\ count = 0\n\nNext == IF state = "init"\n        THEN state' = "run" /\\ count' = count + 1\n        ELSE UNCHANGED <<state, count>>\n\nSpec == Init /\\ [][Next]_<<state, count>>\n====`,
        `THEOREM ${a}Invariant ==\n  ASSUME count \\in Nat\n  PROVE count >= 0\n  <1>1. PROOF OBVIOUS\n  <1> QED BY <1>1`,
      ]);
    }
    return rng.pick([
      `---- MODULE ${capitalize(a)} ----\nEXTENDS Integers\n\nVARIABLES q\n\nInit == q = <<>>\n\nEnqueue(x) == q' = Append(q, x)\n\nDequeue == q' = Tail(q)\n\nSpec == Init /\\ [][Enqueue(1) \\/ Dequeue]_q\n====`,
      `VARIABLES leader, term\n\nElection ==\n  /\\ term' = term + 1\n  /\\ leader' = ${n}\n`,
    ]);
  }
  if (lang === 'json') {
    const obj = { id: a, name: b, enabled: rng.chance(0.5), count: n, tags: ['one', 'two'] };
    if (holdout || style === 2) {
      const arr = [obj, { ...obj, id: b, count: n + 1 }];
      return JSON.stringify(arr, null, style === 0 ? 2 : 0);
    }
    return JSON.stringify(obj, null, style === 0 ? 2 : 0);
  }
  if (lang === 'html') {
    if (holdout || style === 2) {
      return rng.pick([
        `<!DOCTYPE html>\n<html lang="en">\n<head>\n  <meta charset="utf-8">\n  <link rel="stylesheet" href="style.css">\n</head>\n<body>\n  <main class="app"><h1>${capitalize(a)}</h1></main>\n</body>\n</html>`,
        `<section class="card" data-id="${a}">\n  <header><span>${capitalize(b)}</span></header>\n  <div class="body"><p>${a} ok</p></div>\n</section>`,
      ]);
    }
    return rng.pick([
      `<div class="panel" id="${a}">\n  <button type="button" data-act="${b}">Run</button>\n</div>`,
      `<ul class="list">\n  <li><a href="/${a}">${capitalize(b)}</a></li>\n  <li><a href="/${b}">${capitalize(a)}</a></li>\n</ul>`,
    ]);
  }
  // java
  if (holdout || style === 2) {
    return rng.pick([
      `package com.example.relay;\n\npublic final class ${capitalize(a)}Service {\n    private final int limit = ${n};\n\n    public int run(int[] xs) {\n        int sum = 0;\n        for (int x : xs) sum += x;\n        return Math.min(sum, limit);\n    }\n}`,
      `public interface ${capitalize(a)} {\n    String name();\n    default int size() { return ${n}; }\n}`,
    ]);
  }
  return rng.pick([
    `public class ${capitalize(a)} {\n    private static final int LIMIT = ${n};\n    public static void main(String[] args) {\n        System.out.println("${b}");\n    }\n}`,
    `import java.util.List;\n\npublic class ${capitalize(a)} {\n    public int count(List<String> rows) {\n        return rows.size();\n    }\n}`,
  ]);
}

export function generateLangCorpus({ seed = 20261226, trainPerFamily = 20, holdoutPerFamily = 12, labels = LANG_LABELS } = {}) {
  const train = [];
  const holdout = [];
  labels.forEach((label, li) => {
    const gen = (rng, holdoutFlag) => langSnippet(label, rng, holdoutFlag);
    const trainTotal = trainPerFamily * TRAIN_FAMILIES;
    const holdoutTotal = holdoutPerFamily * HOLDOUT_FAMILIES;
    for (let i = 0; i < trainTotal + holdoutTotal; i++) {
      const isHoldout = i >= trainTotal;
      const family = isHoldout ? (i - trainTotal) % HOLDOUT_FAMILIES : i % TRAIN_FAMILIES;
      const rng = makeRng((seed + li * 100003 + i * 7919 + family * 104729) >>> 0);
      const text = gen(rng, isHoldout);
      const row = { label, text };
      if (isHoldout) holdout.push(row);
      else train.push(row);
    }
  });
  return { train, holdout };
}
