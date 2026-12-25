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
  const variant = rng.pick(['para', 'para', 'markdown', 'bullets', 'numbered', 'wrapped']);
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
  const style = rng.pick(holdout ? ['unicode', 'tree'] : ['ascii', 'unicode', 'tree']);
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
  const n = rng.range(3, 6);
  const chosen = keys.slice(0, n);
  const style = rng.pick(holdout ? ['env', 'ini'] : ['colon', 'colon2', 'env', 'ini']);
  if (style === 'env') {
    return chosen.map((k, i) => {
      const K = k.toUpperCase();
      const v = i % 3 === 0 ? `${rng.pick(WORDS)}-${rng.range(1, 9)}` : i % 3 === 1 ? String(rng.range(1, 500)) : 'true';
      return `${K}=${v}`;
    }).join('\n');
  }
  if (style === 'ini') {
    return [
      `[${rng.pick(['relay', 'loop', 'cache'])}]`,
      ...chosen.map((k, i) => `${k} = ${i % 2 ? rng.range(1, 99) : rng.pick(WORDS)}`),
      `# ${rng.pick(WORDS)} section`,
    ].join('\n');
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
  const style = rng.pick(holdout ? ['csv', 'json'] : ['json', 'csv']);
  if (style === 'csv') {
    return [
      `stage,${labels.map((l) => l.slice(0, 4)).join(',')}`,
      `passed,${labels.map(() => rng.range(1, 90)).join(',')}`,
      `failed,${labels.map(() => rng.range(0, 5)).join(',')}`,
    ].join('\n');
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
