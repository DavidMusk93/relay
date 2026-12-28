#!/usr/bin/env node
// Auto-UI real-data harvester.
//
// Reads local corpora that must stay out of git:
//   - relay repo Markdown: README.md, AGENTS.md, docs/, feedback/, examples/
//   - relay live state / message bodies: .tmp/relay-bodies.jsonl.gz or .tmp/relay-state.json
//   - nmem memory export: .tmp/nmem-memories.jsonl (one {"body": "..."} per line)
//
// Splits Markdown into blocks, assigns labels using explicit fence tags or the
// shared structural validators (same lossless contract as the renderer), then
// writes ONLY quantized feature vectors + labels to
// src/lib/auto-ui/train/data/real-features.jsonl.gz (submodule, no raw text, no IDs).
// Raw blocks are written to .tmp/auto-ui/real-blocks.jsonl for local review.
//
// Usage: node web/auto-ui/harvest.mjs [--repo DIR] [--state FILE] [--messages FILE]
//                                    [--nmem FILE] [--out-features FILE] [--out-blocks FILE]
// Requires `npm run build` in web/ first.

import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gunzipSync, gzipSync } from 'node:zlib';
import { marked } from '../dist/vendor/marked.esm.js';
import { extractAutoUiFeatures, AUTO_UI_LABELS, AUTO_UI_CODE_LANGS } from '../dist/lib/auto-ui/auto-ui-features.js';
import { autoUiValidateBlock } from '../dist/lib/markdown.js';
import { sanitizeAutoUiText } from '../dist/lib/auto-ui/auto-ui-core.js';
import { unwrapNestedReportJson } from '../dist/lib/report.js';

const here = dirname(fileURLToPath(import.meta.url));
const webRoot = join(here, '..');
const repoRoot = join(webRoot, '..');

function arg(name, fallback) {
  const i = process.argv.indexOf(name);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : fallback;
}
const REPO_DIR = arg('--repo', repoRoot);
const STATE_FILE = arg('--state', join(repoRoot, '.tmp', 'relay-state.json'));
const MESSAGES_FILE = arg('--messages', join(repoRoot, '.tmp', 'relay-bodies.jsonl.gz'));
const NMEM_FILE = arg('--nmem', join(repoRoot, '.tmp', 'nmem-memories.jsonl'));
const OUT_FEATURES = arg('--out-features', join(webRoot, 'src', 'lib', 'auto-ui', 'train', 'data', 'real-features.jsonl.gz'));
const OUT_BLOCKS = arg('--out-blocks', join(repoRoot, '.tmp', 'auto-ui', 'real-blocks.jsonl'));

const LANG_MAP = {
  rust: 'rust', rs: 'rust',
  js: 'js', jsx: 'js', javascript: 'js', mjs: 'js', cjs: 'js', ts: 'js', tsx: 'js', typescript: 'js',
  py: 'py', python: 'py',
  c: 'c', h: 'c', cc: 'c', cpp: 'c', cxx: 'c', hpp: 'c', 'c++': 'c', zig: 'c',
  go: 'go', golang: 'go',
  sh: 'sh', bash: 'sh', zsh: 'sh', shell: 'sh', console: 'sh',
  sql: 'sql', postgres: 'sql', postgresql: 'sql', sqlite: 'sql',
  tla: 'tla', 'tla+': 'tla', tlaplus: 'tla',
  json: 'json', jsonc: 'json',
  html: 'html', xml: 'html', svg: 'html', css: 'html', scss: 'html',
  java: 'java',
};
const CODE_LANGS = new Set(['rust', 'js', 'py', 'c', 'go', 'sh', 'sql', 'tla', 'json', 'html', 'java']);
const LANG_LABELS = new Set([...AUTO_UI_CODE_LANGS]);

function hash32(s) {
  let h = 0x811c9dc5;
  for (let i = 0; i < s.length; i++) { h ^= s.charCodeAt(i); h = Math.imul(h, 0x01000193); }
  return h >>> 0;
}
function sha(s) { return createHash('sha256').update(s).digest('hex'); }

const LOG_LINE_RE = /\b(?:ERROR|FATAL|PANIC|FAIL(?:ED|URE)?|BLOCKED|CRITICAL|WARN(?:ING)?|SKIP(?:PED)?|FLAKY|PASS(?:ED)?|OK|SUCCESS|INFO|DEBUG|TRACE|NOTICE)\b|error(?:\[[A-Z0-9]+\])?:|warning(?:\[[^\]]+\])?:|^\s*\[?(?:INFO|DEBUG|TRACE|WARN(?:ING)?|ERROR|FATAL)\]?[:\]\s]|^\s*[✓✔✗✘✖]\s|\b[\w./-]+\.(?:rs|ts|tsx|js|mjs|py|c|cc|cpp|h|hpp|go|sql|tla|md|json|toml|ya?ml):\d+|错误|警告|通过|失败|致命/;

function looksLikeLogText(t) {
  const lines = t.split('\n').filter((l) => l.trim());
  if (!lines.length) return false;
  const hits = lines.filter((l) => LOG_LINE_RE.test(l.trim())).length;
  if (lines.length <= 2) return hits >= 1;
  return hits >= Math.ceil(lines.length * 0.25);
}

function pickByValidators(text) {
  const t = sanitizeAutoUiText(text).trim();
  if (!t) return null;
  if (/^[{\[]/.test(t)) {
    try {
      JSON.parse(t);
      if (/"series"\s*:/.test(t) && /"(?:values|labels)"\s*:/.test(t)) return 'chart-data';
      return 'json';
    } catch {}
  }
  for (const label of ['diff', 'chart-data', 'table', 'checklist', 'diagram', 'kv', 'log', 'trace-noise']) {
    if (autoUiValidateBlock(t, label)) {
      // Weak-label guardrails so prose paragraphs are not over-labeled.
      if (label === 'log' && (t.split('\n').filter((l) => l.trim()).length < 2 || !looksLikeLogText(t))) continue;
      if (label === 'trace-noise' && t.split('\n').filter((l) => l.trim()).length < 3) continue;
      if (label === 'diff' && !/@\@|diff --git|\*\*\* (?:Begin Patch|Update File)/.test(t)) continue;
      if (label === 'checklist' && !/\[[ xX]\]|[✓✔○]/.test(t)) continue;
      if (label === 'kv' && t.split('\n').filter((l) => /^\s*(?:[-*]\s+)?[A-Za-z_][\w.-]{0,40}\s*[:=]/.test(l)).length < 2) continue;
      return label;
    }
  }
  return 'prose';
}

function fenceLabel(langRaw, text) {
  const raw = String(langRaw || '').trim().toLowerCase();
  const lang = raw.split(/\s+/)[0];
  if (lang.startsWith('relay-')) return null;
  if (!lang || /^(text|txt|plain|ascii|diagram)$/.test(lang)) {
    const picked = pickByValidators(text);
    return picked ? { block: picked, lang: null } : null;
  }
  if (/^(diff|patch)$/.test(lang)) return { block: 'diff', lang: null };
  if (lang === 'json' || lang === 'jsonc') {
    const block = /"series"\s*:/.test(text) && /"(?:values|labels)"\s*:/.test(text) ? 'chart-data' : 'json';
    return { block, lang: 'json' };
  }
  if (/^(lint|log|ci|output|diag|diagnostics)$/.test(lang)) return { block: 'log', lang: null };
  if (/^(yaml|yml|toml|ini|conf)$/.test(lang)) return { block: 'kv', lang: null };
  if (LANG_MAP[lang]) {
    const ll = LANG_MAP[lang];
    return { block: 'code', lang: ll };
  }
  // Unknown explicit tag: use the structural validators, else code.
  const picked = pickByValidators(text);
  if (picked && picked !== 'prose') return { block: picked, lang: null };
  return { block: 'code', lang: null };
}

function paragraphLabel(text) {
  const t = String(text || '').trim();
  if (!t) return null;
  if (/^[{\[]/.test(t)) {
    try {
      JSON.parse(t);
      return /"series"\s*:/.test(t) && /"(?:values|labels)"\s*:/.test(t) ? 'chart-data' : 'json';
    } catch {}
  }
  const lines = t.split('\n').filter((l) => l.trim());
  if (lines.length >= 2) {
    if (autoUiValidateBlock(t, 'diff') && /^@@ |diff --git|--- |\+\+\+ /m.test(t)) return 'diff';
    if (autoUiValidateBlock(t, 'diagram')) return 'diagram';
    if (autoUiValidateBlock(t, 'log') && looksLikeLogText(t)) return 'log';
    if (autoUiValidateBlock(t, 'kv') && !/^\s*[-*]\s+/m.test(t) && !/^#{1,6}\s/m.test(t)) return 'kv';
    if (autoUiValidateBlock(t, 'checklist')) return 'checklist';
    if (autoUiValidateBlock(t, 'trace-noise')) return 'trace-noise';
    if (autoUiValidateBlock(t, 'table')) return 'table';
  }
  return 'prose';
}

function blocksFromMarkdown(source, groupKey) {
  const out = [];
  const clean = sanitizeAutoUiText(source);
  if (!clean.trim()) return out;
  const groups = source.split(/\n{2,}/).length;
  let tokens;
  try { tokens = marked.lexer(clean, { gfm: true }); } catch { return out; }
  void groups;
  const emit = (text, blockLabel, langLabel) => {
    const t = sanitizeAutoUiText(text).trim();
    if (!t || t.length < 8) return;
    if (!AUTO_UI_LABELS.includes(blockLabel)) return;
    out.push({ text: t, label: blockLabel, lang: langLabel && LANG_LABELS.has(langLabel) ? langLabel : null, group: groupKey });
  };
  for (const tok of tokens) {
    if (!tok || tok.type === 'space' || tok.type === 'hr' || tok.type === 'def') continue;
    const raw = String(tok.raw || tok.text || '');
    if (!raw.trim()) continue;
    if (tok.type === 'code') {
      const res = fenceLabel(tok.lang, tok.text || raw);
      if (!res) continue;
      emit(tok.text || raw, res.block, res.lang);
      continue;
    }
    if (tok.type === 'table') {
      emit(raw, 'table', null);
      continue;
    }
    if (tok.type === 'blockquote') {
      emit(raw, 'callout', null);
      continue;
    }
    if (tok.type === 'list') {
      const items = Array.isArray(tok.items) ? tok.items : [];
      if (items.some((it) => it.task)) emit(raw, 'checklist', null);
      else emit(raw, 'prose', null);
      continue;
    }
    if (tok.type === 'heading' || tok.type === 'text' || tok.type === 'paragraph') {
      emit(raw, 'prose', null);
      continue;
    }
    if (tok.type === 'html') {
      // Keep simple HTML prose, skip large raw embeds.
      if (raw.length < 4000) emit(raw, 'prose', null);
      continue;
    }
  }
  return out;
}

function collectRepoMarkdown() {
  const files = [];
  const add = (p) => { if (existsSync(p)) files.push(p); };
  add(join(REPO_DIR, 'README.md'));
  add(join(REPO_DIR, 'AGENTS.md'));
  for (const dir of ['docs', 'feedback', 'examples']) {
    const base = join(REPO_DIR, dir);
    if (!existsSync(base)) continue;
    const walk = (d) => {
      for (const ent of readdirSync(d, { withFileTypes: true })) {
        const p = join(d, ent.name);
        if (ent.isDirectory()) walk(p);
        else if (ent.name.endsWith('.md')) files.push(p);
      }
    };
    walk(base);
  }
  return files;
}

const SRC_EXT_LANG = {
  '.rs': 'rust', '.ts': 'js', '.tsx': 'js', '.mjs': 'js', '.js': 'js',
  '.py': 'py', '.c': 'c', '.h': 'c', '.cc': 'c', '.cpp': 'c', '.hpp': 'c',
  '.go': 'go', '.sh': 'sh', '.sql': 'sql', '.tla': 'tla',
  '.json': 'json', '.html': 'html', '.css': 'html', '.xml': 'html', '.java': 'java',
};

function collectSourceChunks() {
  const out = [];
  const dirs = ['src', 'include', 'cmd', 'rs', 'scripts', 'tests', 'web/src', 'web/test', 'web/spec', 'examples'];
  const skip = /(?:^|\/)(?:node_modules|dist|build|target|vendor|fonts)(?:\/|$)/;
  const walk = (dir) => {
    if (!existsSync(dir)) return;
    for (const ent of readdirSync(dir, { withFileTypes: true })) {
      const p = join(dir, ent.name);
      if (skip.test(p.slice(REPO_DIR.length + 1))) continue;
      if (ent.isDirectory()) { walk(p); continue; }
      const dot = ent.name.lastIndexOf('.');
      const ext = dot >= 0 ? ent.name.slice(dot) : '';
      const lang = SRC_EXT_LANG[ext];
      if (!lang) continue;
      let st;
      try { st = readFileSync(p, 'utf8'); } catch { continue; }
      if (st.length > 240000 || st.length < 80) continue;
      if (ext === '.json' && /package-lock|tsconfig|font|manifest/i.test(ent.name)) continue;
      const rel = p.slice(REPO_DIR.length + 1);
      const lines = st.split('\n');
      // Chunk into ~12-28 line slices aligned to blank lines where possible.
      for (let start = 0; start < lines.length; start += 24) {
        let end = Math.min(lines.length, start + 24);
        for (let e = end; e > start + 8; e--) {
          if (!lines[e - 1].trim()) { end = e; break; }
        }
        const chunk = lines.slice(start, end).join('\n').trim();
        if (chunk.length < 60) continue;
        out.push({ text: chunk.slice(0, 3500), label: lang === 'json' ? 'json' : 'code', lang, source: 'r', group: 'src:' + rel });
      }
    }
  };
  for (const d of dirs) walk(join(REPO_DIR, d));
  return out;
}

function loadMessages() {
  const rows = [];
  if (existsSync(MESSAGES_FILE)) {
    let text;
    try {
      const buf = readFileSync(MESSAGES_FILE);
      text = MESSAGES_FILE.endsWith('.gz') ? gunzipSync(buf).toString('utf8') : buf.toString('utf8');
    } catch { text = ''; }
    for (const line of text.split('\n')) {
      if (!line.trim()) continue;
      try {
        const o = JSON.parse(line);
        if (o.body) rows.push({ id: String(o.id || rows.length), body: String(o.body), from: o.from || '', kind: o.kind || '' });
      } catch {}
    }
  }
  if (!rows.length && existsSync(STATE_FILE)) {
    try {
      const d = JSON.parse(readFileSync(STATE_FILE, 'utf8'));
      for (const m of d.messages || []) if (m.body) rows.push({ id: String(m.id || rows.length), body: String(m.body), from: m.from || '', kind: m.kind || '' });
      for (const lp of d.live_progress || []) if (lp.body) rows.push({ id: 'lp-' + String(lp.task_id || rows.length), body: String(lp.body), from: lp.from || '', kind: 'progress' });
    } catch {}
  }
  return rows;
}

function loadNmem() {
  const rows = [];
  if (!existsSync(NMEM_FILE)) return rows;
  for (const line of readFileSync(NMEM_FILE, 'utf8').split('\n')) {
    if (!line.trim()) continue;
    try {
      const o = JSON.parse(line);
      if (o.body) rows.push({ id: String(o.id || rows.length), body: String(o.body), title: o.title || '' });
    } catch {}
  }
  return rows;
}

function splitFor(groupKey) {
  return (hash32(groupKey) % 100) < 18 ? 1 : 0;
}

function main() {
  const groupRows = [];
  // 1. relay repo markdown
  const repoFiles = collectRepoMarkdown();
  for (const f of repoFiles) {
    const rel = f.slice(REPO_DIR.length + 1);
    const blocks = blocksFromMarkdown(readFileSync(f, 'utf8'), 'repo:' + rel);
    for (const b of blocks) groupRows.push({ ...b, source: 'r', group: 'repo:' + rel });
  }
  const repoMdCount = groupRows.length;
  const srcChunks = collectSourceChunks();
  for (const c of srcChunks) groupRows.push(c);
  console.log(`repo: ${repoFiles.length} md files -> ${repoMdCount} blocks; source chunks -> ${srcChunks.length}`);

  // 2. relay live messages
  const msgs = loadMessages();
  let msgBlocks = 0;
  for (const m of msgs) {
    const groupKey = 'msg:' + m.id;
    const isTrace = /^#\d+ · \d+s|\n\+\d+s \|/.test(m.body) && /\+\d+s \|/.test(m.body) && !/"narrative"\s*:/.test(m.body.slice(0, 120));
    if (isTrace) {
      const t = sanitizeAutoUiText(m.body).trim();
      if (t.length >= 8) {
        groupRows.push({ text: t.slice(0, 20000), label: 'trace-noise', lang: null, source: 'm', group: groupKey });
        msgBlocks++;
      }
      continue;
    }
    let parsed = null;
    try { if (m.body.trimStart().startsWith('{')) parsed = JSON.parse(m.body); } catch {}
    if (parsed && typeof parsed === 'object' && typeof parsed.narrative === 'string') {
      const blocks = blocksFromMarkdown(parsed.narrative, groupKey);
      for (const b of blocks) { groupRows.push({ ...b, source: 'm', group: groupKey }); msgBlocks++; }
      if (parsed.diff && typeof parsed.diff.patch === 'string' && parsed.diff.patch.length > 20) {
        groupRows.push({ text: parsed.diff.patch.slice(0, 8000), label: 'diff', lang: null, source: 'm', group: groupKey + ':diff' });
        msgBlocks++;
      }
      if (Array.isArray(parsed.docs)) {
        parsed.docs.forEach((d, di) => {
          if (d && typeof d.content === 'string' && d.content.length > 40) {
            for (const b of blocksFromMarkdown(d.content, groupKey + ':doc' + di)) {
              groupRows.push({ ...b, source: 'm', group: groupKey + ':doc' + di });
              msgBlocks++;
            }
          }
        });
      }
      if (Array.isArray(parsed.trace) && parsed.trace.length >= 2) {
        const tr = parsed.trace.filter((x) => typeof x === 'string').join('\n');
        if (tr.length >= 20 && /\+\d+(?:\.\d+)?s \|/.test(tr)) {
          groupRows.push({ text: tr.slice(0, 12000), label: 'trace-noise', lang: null, source: 'm', group: groupKey + ':trace' });
          msgBlocks++;
        }
      }
      continue;
    }
    const body = unwrapNestedReportJson(m.body);
    const blocks = blocksFromMarkdown(body, groupKey);
    for (const b of blocks) { groupRows.push({ ...b, source: 'm', group: groupKey }); msgBlocks++; }
  }
  console.log(`relay state: ${msgs.length} bodies -> ${msgBlocks} blocks`);

  // 3. nmem memories subset
  const memories = loadNmem();
  let memBlocks = 0;
  for (const m of memories) {
    const body = unwrapNestedReportJson(m.body);
    const blocks = blocksFromMarkdown(body, 'nm:' + m.id);
    for (const b of blocks) { groupRows.push({ ...b, source: 'n', group: 'nm:' + m.id }); memBlocks++; }
  }
  console.log(`nmem: ${memories.length} memories -> ${memBlocks} blocks`);

  // Deduplicate by (label, normalized text hash); remember source/split/group.
  const seen = new Set();
  const deduped = [];
  for (const row of groupRows) {
    const key = row.label + ':' + row.group + ':' + sha(row.text);
    const global = row.label + ':' + sha(row.text);
    if (seen.has(global)) continue;
    seen.add(global);
    deduped.push({ ...row, split: splitFor(row.group) });
  }
  console.log(`deduped blocks: ${deduped.length}`);

  // Cap per (source, label, split) to keep the committed feature file compact
  // and the class balance sane.
  const caps = new Map();
  const kept = [];
  const langRows = [];
  const langCaps = new Map();
  deduped.sort((a, b) => a.group.localeCompare(b.group) || a.label.localeCompare(b.label));
  for (const row of deduped) {
    const capKey = `${row.source}:${row.label}:${row.split}`;
    const used = caps.get(capKey) || 0;
    const isCode = row.label === 'code';
    const limit = isCode ? (row.split ? 100 : 300) : (row.split ? 60 : 180);
    if (used >= limit) continue;
    caps.set(capKey, used + 1);
    kept.push(row);
    if (row.lang) {
      const lk = `${row.source}:${row.lang}:${row.split}`;
      const lu = langCaps.get(lk) || 0;
      const llim = row.split ? 45 : 140;
      if (lu < llim) {
        langCaps.set(lk, lu + 1);
        langRows.push(row);
      }
    }
  }
  console.log(`kept blocks: ${kept.length} (lang-labeled: ${langRows.length})`);

  const byteLen = extractAutoUiFeatures('x').length;
  const encode = (text) => Buffer.from(Uint8Array.from(extractAutoUiFeatures(text).map((v) => Math.max(0, Math.min(255, Math.round(v)))))).toString('base64');
  const featureLines = [];
  for (const row of kept) {
    featureLines.push(JSON.stringify({ k: 'b', y: row.label, h: row.split, s: row.source, x: encode(row.text) }));
  }
  for (const row of langRows) {
    featureLines.push(JSON.stringify({ k: 'l', y: row.lang, h: row.split, s: row.source, x: encode(row.text) }));
  }
  mkdirSync(dirname(OUT_FEATURES), { recursive: true });
  mkdirSync(dirname(OUT_BLOCKS), { recursive: true });
  const gz = gzipSync(Buffer.from(featureLines.join('\n') + '\n', 'utf8'), { level: 9 });
  writeFileSync(OUT_FEATURES, gz);
  writeFileSync(OUT_BLOCKS, kept.map((r) => JSON.stringify({ label: r.label, lang: r.lang, source: r.source, split: r.split, text: r.text })).join('\n') + '\n');

  const summary = {};
  for (const row of kept) {
    const k = `${row.source}:${row.split ? 'hold' : 'train'}:${row.label}`;
    summary[k] = (summary[k] || 0) + 1;
  }
  console.log(`wrote ${OUT_FEATURES} (${gz.length} bytes, ${featureLines.length} rows, ${byteLen} features)`);
  console.log(`wrote ${OUT_BLOCKS} (raw, gitignored)`);
  const labels = [...AUTO_UI_LABELS];
  for (const label of labels) {
    const parts = ['r', 'm', 'n'].map((s) => `${s}:${summary[`${s}:train:${label}`] || 0}/${summary[`${s}:hold:${label}`] || 0}`);
    console.log(`  ${label.padEnd(12)} ${parts.join('  ')}`);
  }
}

main();
