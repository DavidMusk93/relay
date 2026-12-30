#!/usr/bin/env node
/**
 * Zero-dependency training pipeline for the Relay Todo-Value small model.
 *
 * Trains an L2-regularized logistic regression classifier separating genuine
 * actionable Todos (label=1) from fabricated / already-closed / duplicate /
 * wait-covered noise (label=0), then emits `web/src/lib/todo-model.ts`.
 *
 * Usage:
 *   node web/auto-ui/train-todo.mjs          # train and write web/src/lib/todo-model.ts
 *   node web/auto-ui/train-todo.mjs --check  # verify accuracy & drift without writing
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '..', '..');
const outPath = path.join(root, 'web', 'src', 'lib', 'todo-model.ts');
const checkOnly = process.argv.includes('--check');
const withFeedback = process.argv.includes('--with-feedback');
const fbIdx = process.argv.indexOf('--feedback');
const feedbackPath = fbIdx >= 0 && process.argv[fbIdx + 1]
  ? path.resolve(process.argv[fbIdx + 1])
  : path.join(root, '.tmp', 'todo-feedback-dataset.jsonl');

export const FEATURE_NAMES = [
  'is_p0',
  'is_p1',
  'is_p2',
  'has_hard_blocker',
  'has_explicit_closure',
  'has_active_wait',
  'is_readonly_recheck',
  'has_merged_mr',
  'has_scheduler_loop',
  'has_nmem_sedimented',
  'has_real_pending_action',
  'high_report_churn',
  'is_past_or_quoted_evidence',
];

/**
 * Curated training dataset grounded in Relay production incidents:
 * - label 1: genuine actionable Todo
 * - label 0: false positive / already closed / parked on wait / duplicate scheduler loop
 */
const DATASET = [
  // --- Actionable (label = 1) ---
  { label: 1, x: [1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0], note: 'P0 403 permission denied blocker' },
  { label: 1, x: [1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0], note: 'P0 authority_owner pending approval' },
  { label: 1, x: [1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0], note: 'P0 pre-merge CI red / failed' },
  { label: 1, x: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0], note: 'P0 CI pending acceptance, MR open' },
  { label: 1, x: [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0], note: 'P1 E2E requested in prompt, not run yet' },
  { label: 1, x: [0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0], note: 'P1 seed rollout not deployed, no wait' },
  { label: 1, x: [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0], note: 'P1 continuation prose wait without relay-wait' },
  { label: 1, x: [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0], note: 'P1 context_drift multi-requirement Lark thread' },
  { label: 1, x: [0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0], note: 'P2 knowledge nmem=0 on complete uncut reports' },
  { label: 1, x: [0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0], note: 'P2 repeated gate failures -> harness feedback' },
  { label: 1, x: [1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 1, 0], note: 'P0 persistent permission blocker across turns' },
  { label: 1, x: [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], note: 'P1 clean unclosed e2e/seed/drift item' },
  { label: 1, x: [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], note: 'P1 clean pending continuation without closure or quote' },
  { label: 1, x: [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0], note: 'P1 live present-tense waiting for CI/deploy' },

  // --- Noise / Already Closed / Loop (label = 0) ---
  { label: 0, x: [1, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0], note: '#95398 MR !1695 already merged -> false ci_mr' },
  { label: 0, x: [1, 0, 0, 0, 1, 0, 0, 1, 0, 0, 1, 0, 0], note: 'MR merged with post-merge note -> false ci_mr' },
  { label: 0, x: [0, 1, 0, 0, 0, 1, 1, 0, 1, 0, 0, 1, 0], note: '#88078 seed_rollout read-only recheck + relay-wait loop' },
  { label: 0, x: [0, 1, 0, 0, 0, 1, 1, 0, 0, 0, 0, 1, 0], note: '#94601 seed_rollout parked on relay-wait' },
  { label: 0, x: [0, 1, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0, 0], note: 'Scheduler loop while relay-wait active' },
  { label: 0, x: [0, 0, 1, 0, 1, 0, 0, 0, 1, 1, 0, 1, 0], note: '#93861 duplicate knowledge todo after nmem written' },
  { label: 0, x: [0, 0, 1, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0], note: 'Knowledge todo when narrative cites nmem memory id' },
  { label: 0, x: [0, 1, 0, 0, 1, 0, 1, 0, 1, 0, 0, 1, 0], note: 'Read-only recheck already closed with no code diff' },
  { label: 0, x: [0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0], note: 'Explicitly closed/completed report' },
  { label: 0, x: [0, 1, 0, 0, 0, 0, 1, 0, 1, 0, 0, 1, 0], note: 'High-churn scheduler re-dispatch of read-only check' },
  { label: 0, x: [1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0], note: 'Closed permission/CI report' },
  { label: 0, x: [0, 0, 1, 0, 0, 1, 1, 0, 1, 0, 0, 1, 0], note: 'Knowledge noise on wait-loop thread' },
  { label: 0, x: [0, 1, 0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 1], note: '#112346/#113248 PR merged+deployed with quoted historical awaiting' },
  { label: 0, x: [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1], note: 'Retrospective past-tense/quoted wait sentence without real blocker' },
  { label: 0, x: [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1], note: 'Retrospective quoted pending phrase in postmortem section' },
];

function sigmoid(z) {
  return 1 / (1 + Math.exp(-z));
}

function trainLogistic(data, epochs = 1500, lr = 0.25, l2 = 0.005) {
  const dim = FEATURE_NAMES.length;
  const w = new Array(dim).fill(0);
  let b = 0;

  for (let ep = 0; ep < epochs; ep++) {
    const gw = new Array(dim).fill(0);
    let gb = 0;
    for (const row of data) {
      let z = b;
      for (let i = 0; i < dim; i++) z += w[i] * row.x[i];
      const err = sigmoid(z) - row.label;
      gb += err;
      for (let i = 0; i < dim; i++) gw[i] += err * row.x[i];
    }
    const n = data.length;
    b -= lr * (gb / n);
    for (let i = 0; i < dim; i++) {
      w[i] -= lr * (gw[i] / n + l2 * w[i]);
    }
  }
  return {
    bias: Number(b.toFixed(4)),
    weights: w.map(v => Number(v.toFixed(4))),
  };
}

function loadFeedbackDataset(filePath) {
  if (!withFeedback || !fs.existsSync(filePath)) return [];
  const rows = [];
  for (const line of fs.readFileSync(filePath, 'utf8').split('\n')) {
    const t = line.trim();
    if (!t) continue;
    try {
      const r = JSON.parse(t);
      if (r && (r.label === 0 || r.label === 1) && Array.isArray(r.x) && r.x.length === FEATURE_NAMES.length) {
        rows.push({ label: r.label, x: r.x.map(Number), note: `feedback:${r.category || 'unknown'}:${r.reason || ''}` });
      }
    } catch { /* ignore malformed feedback line */ }
  }
  return rows;
}

const feedbackRows = loadFeedbackDataset(feedbackPath);
const trainData = [...DATASET, ...feedbackRows];
const model = trainLogistic(trainData);
const threshold = 0.50;

// Evaluate curated invariants separately (TLA+ promotion gate: zero regressions on curated set).
let tp = 0, fp = 0, tn = 0, fn = 0;
for (const row of DATASET) {
  let z = model.bias;
  for (let i = 0; i < FEATURE_NAMES.length; i++) z += model.weights[i] * row.x[i];
  const p = sigmoid(z);
  const pred = p >= threshold ? 1 : 0;
  if (pred === 1 && row.label === 1) tp++;
  else if (pred === 1 && row.label === 0) fp++;
  else if (pred === 0 && row.label === 0) tn++;
  else fn++;
}
let allCorrect = 0;
for (const row of trainData) {
  let z = model.bias;
  for (let i = 0; i < FEATURE_NAMES.length; i++) z += model.weights[i] * row.x[i];
  const pred = sigmoid(z) >= threshold ? 1 : 0;
  if (pred === row.label) allCorrect++;
}
const acc = (tp + tn) / DATASET.length;
const totalAcc = allCorrect / trainData.length;
console.log(`todo-value model: curated_acc=${(acc * 100).toFixed(1)}% (tp=${tp} fp=${fp} tn=${tn} fn=${fn}) total_acc=${(totalAcc * 100).toFixed(1)}% (feedback=${feedbackRows.length}) bias=${model.bias}`);

if (acc < 0.95 || fp > 0 || fn > 0 || totalAcc < 0.92) {
  console.error('todo-value model failed TLA+ promotion gate (require curated acc>=95%, fp==0, fn==0, total_acc>=92%); keeping previous model');
  process.exit(1);
}

const tsSource = `// Auto-generated by web/auto-ui/train-todo.mjs — do not hand-edit weights.
// Lightweight logistic regression classifier that gates heuristic Auto-Todo
// candidates so already-closed, wait-covered, or loop-amplified noise is
// suppressed before reaching the Attention bar or todo-scheduler.

export const TODO_VALUE_MODEL = {
  version: 1,
  threshold: ${threshold},
  bias: ${model.bias},
  features: ${JSON.stringify(FEATURE_NAMES)},
  weights: ${JSON.stringify(model.weights)},
} as const;

export interface TodoValueContext {
  category: string;
  priority: 'P0' | 'P1' | 'P2';
  evidence: string;
  latestNarrative: string;
  reportCount: number;
  hasActiveRelayWait: boolean;
  hasSchedulerLoop: boolean;
}

export interface TodoValueVerdict {
  prob: number;
  actionable: boolean;
  reason: string;
}

export function extractTodoFeatures(ctx: TodoValueContext): number[] {
  const nar = String(ctx.latestNarrative || '').toLowerCase();
  const ev = String(ctx.evidence || '').toLowerCase();
  const combined = nar + '\\n' + ev;

  const isP0 = ctx.priority === 'P0' ? 1 : 0;
  const isP1 = ctx.priority === 'P1' ? 1 : 0;
  const isP2 = ctx.priority === 'P2' ? 1 : 0;

  const hasLivePendingCi = /(?:pre-merge|java_ut|jenkins|coverage gate|\\bci\\b|\\bcheck\\b)[^\\n。；;]{0,50}(?:仍在运行|still running|failed|red|未通过|失败)|(?:仍在运行|still running)/.test(nar);
  const hasHardBlocker = /(403\\b|permission denied|authority_owner|build_failed|execution gate failed|code-lint fail|pre-merge[^.\\n]{0,30}(?:fail|red)|(?:门禁|构建|测试|编译|部署|ci|check)失败|无权限|权限阻塞)/.test(combined) ? 1 : 0;
  const hasExplicitClosure = !hasLivePendingCi && /(已合并|已合入|merged into|merged and deployed|is merged\\b|merged as\\b|status:\\s*merged|已闭环|已完成收口|待办已完成|已验收收口|all[_ ]passed|全部通过|deployed and verified)/.test(nar) ? 1 : 0;
  const hasActiveWait = ctx.hasActiveRelayWait ? 1 : 0;
  const isReadonlyRecheck = /(只读复核|只读读回|只读探测|只读核对|无代码改动|无新部署|无\\s*commit|read-only\\s+(?:recheck|review))/.test(nar) ? 1 : 0;
  const hasMergedMr = !hasLivePendingCi && /(?:(?:mr|pr)\\s*[!#]?\\d+[^。\\n]{0,40}(?:已合并|已合入|merged)|(?:已合并|已合入|merged)\\s*(?:mr|pr)\\s*[!#]?\\d+)/i.test(nar) ? 1 : 0;
  const hasSchedulerLoop = ctx.hasSchedulerLoop ? 1 : 0;
  const hasNmemSedimented = (ctx.category === 'knowledge' && /(?:已写入\\s*nmem|nmem\\s+memory\\s+[0-9a-f]{8}|已沉淀到\\s*nmem|memory\\s*\`[0-9a-f]{8})/i.test(nar)) ? 1 : 0;
  const hasRealPendingAction = /(待跟进|待补齐|未通过|待合入|待批|下一步|继续|missing|pending|未执行|暂缓|未部署|nmem=0|门禁失败)/.test(ev) ? 1 : 0;
  const highReportChurn = ctx.reportCount >= 4 ? 1 : 0;
  const isPastOrQuotedEvidence = /(?:previous\\s+session|report\\s+ended|went\\s+idle|was\\s+interrupted|why\\s+execution\\s+was\\s+interrupted|previously\\b|ended\\s+["“「]|["“「][^"”」]{0,120}(?:awaiting|waiting|pending)|上轮|此前|复盘)/.test(ev) ? 1 : 0;

  return [
    isP0,
    isP1,
    isP2,
    hasHardBlocker,
    hasExplicitClosure,
    hasActiveWait,
    isReadonlyRecheck,
    hasMergedMr,
    hasSchedulerLoop,
    hasNmemSedimented,
    hasRealPendingAction,
    highReportChurn,
    isPastOrQuotedEvidence,
  ];
}

export function scoreTodoValue(ctx: TodoValueContext): TodoValueVerdict {
  // Authoritative structured state machines always pass.
  if (ctx.category === 'contract' || ctx.category === 'review_sla') {
    return { prob: 1.0, actionable: true, reason: 'authoritative_category' };
  }
  const x = extractTodoFeatures(ctx);
  // Convergence guard: read-only rechecks without a hard blocker that are already
  // part of a scheduler loop, high report churn, or seed_rollout observation never
  // converge if re-dispatched as new Todos.
  if (x[6] && !x[3] && (ctx.category === 'seed_rollout' || x[8] || x[11])) {
    return { prob: 0.12, actionable: false, reason: 'readonly_recheck_converged' };
  }
  let z: number = TODO_VALUE_MODEL.bias;
  for (let i = 0; i < TODO_VALUE_MODEL.weights.length; i++) {
    z += TODO_VALUE_MODEL.weights[i] * x[i];
  }
  const prob = 1 / (1 + Math.exp(-z));
  const actionable = prob >= TODO_VALUE_MODEL.threshold;
  let reason = actionable ? 'model_accept' : 'model_suppress';
  if (!actionable) {
    if (x[5]) reason = 'active_relay_wait';
    else if (x[12]) reason = 'past_or_quoted_evidence';
    else if (x[7]) reason = 'mr_already_merged';
    else if (x[9]) reason = 'nmem_already_sedimented';
    else if (x[8] && x[6]) reason = 'readonly_scheduler_loop';
    else if (x[4]) reason = 'explicit_closure';
  }
  return { prob: Number(prob.toFixed(4)), actionable, reason };
}
`;

if (checkOnly) {
  const existing = fs.existsSync(outPath) ? fs.readFileSync(outPath, 'utf8') : '';
  if (existing !== tsSource) {
    console.error('web/src/lib/todo-model.ts is out of date; run: node web/auto-ui/train-todo.mjs');
    process.exit(1);
  }
  console.log('todo-model.ts matches trained weights.');
} else {
  fs.writeFileSync(outPath, tsSource, 'utf8');
  console.log(`wrote ${outPath}`);
}
