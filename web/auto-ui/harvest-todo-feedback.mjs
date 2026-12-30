#!/usr/bin/env node
/**
 * Payload-feedback harvester for Relay's self-evolving `todo-value` small model.
 *
 * Reads a `/v1/state` JSON snapshot (from stdin or `--state FILE`), pairs each
 * `[relay-todo-scheduler id=<root>:<cat> ref=#<ref> priority=<P>]` task with
 * its settled report reply, derives a ground-truth outcome label (0 = false
 * positive / read-only no-op / already closed; 1 = real code/fix/MR/deploy
 * delivery), and appends ONLY anonymized 13-dim feature vectors + labels
 * (no raw text, no PII) to `.tmp/todo-feedback-dataset.jsonl` (bounded to 500).
 *
 * Usage:
 *   node web/auto-ui/harvest-todo-feedback.mjs [--state FILE] [--out FILE]
 */
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(here, '..', '..');

function arg(name, fallback) {
  const i = process.argv.indexOf(name);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : fallback;
}

const STATE_FILE = arg('--state', '');
const OUT_FILE = arg('--out', path.join(repoRoot, '.tmp', 'todo-feedback-dataset.jsonl'));
const MAX_ROWS = 500;

const modelMod = await import(pathToFileURL(path.join(repoRoot, 'web', 'dist', 'lib', 'todo-model.js')).href);
const extractTodoFeatures = modelMod.extractTodoFeatures;
if (typeof extractTodoFeatures !== 'function') {
  console.error('harvest-todo-feedback: todo-model.js missing extractTodoFeatures (run make web-build)');
  process.exit(2);
}

export function classifyOutcomePayload(reportBody) {
  let narrative = String(reportBody || '');
  let status = 'ok';
  try {
    const parsed = JSON.parse(narrative);
    if (parsed && typeof parsed === 'object') {
      narrative = String(parsed.narrative || narrative);
      status = String(parsed.status || 'ok').toLowerCase();
    }
  } catch { /* plain text report */ }
  const low = narrative.toLowerCase();

  // Explicit false-positive or zero-change read-only recheck => label 0.
  if (/(假阳性|false\s+positive|误触|无未完成工作|没有新代码改动|无代码改动|no\s+code\s+changes|无新部署|already\s+(?:merged|closed|done)|此前已合并|已合并无需)/.test(low)) {
    return { label: 0, reason: 'fp_or_noop_recheck' };
  }
  if (/(只读复核|只读读回|只读核对|read-only\s+(?:recheck|review))/.test(low)
      && !/(commit|merged|pr\s*#?\d+|mr\s*!?\d+|已修复|已提交|已推送|已部署|deployed)/.test(low)) {
    return { label: 0, reason: 'readonly_no_delivery' };
  }
  // Concrete code/MR/deploy/fix delivery => label 1.
  if (status === 'ok' && /(已修复|已提交|已推送|已合入|已合并|已部署|fixed|committed|pushed|merged|deployed|pass(?:ed)?\b)/.test(low)) {
    return { label: 1, reason: 'concrete_delivery' };
  }
  return null;
}

export function harvestStateFeedback(state) {
  const msgs = Array.isArray(state && state.messages) ? state.messages : [];
  const byId = new Map();
  for (const m of msgs) if (m && m.id) byId.set(Number(m.id), m);

  const reportsByReply = new Map();
  for (const m of msgs) {
    if (!m || m.kind !== 'report' || !m.reply_to) continue;
    const rid = Number(m.reply_to);
    const prev = reportsByReply.get(rid);
    if (!prev || Number(m.id) > Number(prev.id)) reportsByReply.set(rid, m);
  }

  const tagRe = /\[relay-todo-scheduler\s+id=(\d+):([a-z_]+)\s+ref=#(\d+)\s+priority=(P[012])\]/;
  const harvested = [];
  for (const m of msgs) {
    if (!m || m.kind !== 'task') continue;
    const match = tagRe.exec(String(m.body || ''));
    if (!match) continue;
    const [, rootStr, category, refStr, priority] = match;
    const settled = reportsByReply.get(Number(m.id));
    if (!settled) continue;

    const outcome = classifyOutcomePayload(settled.body);
    if (!outcome) continue;

    const refMsg = byId.get(Number(refStr));
    let refNarrative = String(refMsg?.body || '');
    try {
      const parsed = JSON.parse(refNarrative);
      if (parsed && typeof parsed.narrative === 'string') refNarrative = parsed.narrative;
    } catch { /* plain text */ }

    const features = extractTodoFeatures({
      category,
      priority,
      evidence: String(m.body || '').slice(0, 240),
      latestNarrative: refNarrative,
      reportCount: 2,
      hasActiveRelayWait: refNarrative.includes('```relay-wait'),
      hasSchedulerLoop: true,
    });

    const key = crypto
      .createHash('sha256')
      .update(`${rootStr}:${category}:${refStr}:${settled.id}`)
      .digest('hex')
      .slice(0, 16);

    harvested.push({
      key,
      label: outcome.label,
      category,
      reason: outcome.reason,
      x: features,
      ts: Date.now(),
    });
  }
  return harvested;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const raw = STATE_FILE ? fs.readFileSync(STATE_FILE, 'utf8') : fs.readFileSync(0, 'utf8');
  const state = JSON.parse(raw || '{}');
  const fresh = harvestStateFeedback(state);

  const existing = new Map();
  if (fs.existsSync(OUT_FILE)) {
    for (const line of fs.readFileSync(OUT_FILE, 'utf8').split('\n')) {
      const t = line.trim();
      if (!t) continue;
      try {
        const row = JSON.parse(t);
        if (row && row.key && Array.isArray(row.x)) existing.set(row.key, row);
      } catch { /* ignore malformed line */ }
    }
  }
  let added = 0;
  for (const row of fresh) {
    if (!existing.has(row.key)) added++;
    existing.set(row.key, row);
  }
  const merged = [...existing.values()]
    .sort((a, b) => Number(a.ts || 0) - Number(b.ts || 0))
    .slice(-MAX_ROWS);

  fs.mkdirSync(path.dirname(OUT_FILE), { recursive: true });
  fs.writeFileSync(OUT_FILE, merged.map(r => JSON.stringify(r)).join('\n') + (merged.length ? '\n' : ''), 'utf8');
  process.stdout.write(JSON.stringify({ ok: true, added, total: merged.length }) + '\n');
}
