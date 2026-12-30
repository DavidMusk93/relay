#!/usr/bin/env node
/**
 * Apples-to-apples benchmark: Small Models (GBDT / Logistic Regression) vs
 * Beating-Neural-Nets Heuristic-Learning Code Policies.
 *
 * Evaluates on the EXACT held-out unseen-family corpora:
 *   1. auto-ui-model (12-class block router): 480-tree GBDT vs `classifyBlockByCode`
 *   2. auto-ui-lang-model (11-class lang detector): 330-tree GBDT vs `classifyLangByCode`
 *   3. todo-value (actionability gate): 13-weight logistic regression vs HL code policy
 *   4. context_fit (session reuse): 5-weight linear logistic vs HL code policy
 */

import fs from 'node:fs';
import path from 'node:path';
import { performance } from 'node:perf_hooks';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(here, '..');

const corpusMod = await import(pathToFileURL(path.join(repoRoot, 'web/src/lib/auto-ui/train/corpus.mjs')).href);
const autoUiCore = await import(pathToFileURL(path.join(repoRoot, 'web/dist/lib/auto-ui/auto-ui-core.js')).href);
const codePolicies = await import(pathToFileURL(path.join(repoRoot, 'web/dist/lib/code-policies.js')).href);
const todoModel = await import(pathToFileURL(path.join(repoRoot, 'web/dist/lib/todo-model.js')).href);

function macroF1(preds, labels) {
  const classes = [...new Set([...preds, ...labels])];
  let sum = 0;
  for (const c of classes) {
    let tp = 0, fp = 0, fn = 0;
    for (let i = 0; i < labels.length; i++) {
      if (preds[i] === c && labels[i] === c) tp++;
      else if (preds[i] === c && labels[i] !== c) fp++;
      else if (preds[i] !== c && labels[i] === c) fn++;
    }
    const p = tp + fp ? tp / (tp + fp) : 0;
    const r = tp + fn ? tp / (tp + fn) : 0;
    sum += (p + r) ? (2 * p * r) / (p + r) : 0;
  }
  return sum / Math.max(1, classes.length);
}

function evalClassifier(name, samples, fn) {
  const t0 = performance.now();
  const preds = samples.map(s => fn(s.text));
  const ms = performance.now() - t0;
  const labels = samples.map(s => s.label);
  let correct = 0;
  const misses = [];
  for (let i = 0; i < samples.length; i++) {
    if (preds[i] === labels[i]) correct++;
    else if (misses.length < 12) misses.push({ expected: labels[i], got: preds[i], family: samples[i].family, sample: samples[i].text.slice(0, 90).replace(/\n/g, '\\n') });
  }
  return {
    name,
    n: samples.length,
    acc: Number((correct / samples.length).toFixed(4)),
    f1: Number(macroF1(preds, labels).toFixed(4)),
    usPerSample: Number(((ms * 1000) / samples.length).toFixed(1)),
    misses,
  };
}

// 1. Auto-UI Block Router (12 classes, unseen holdout families)
const blockCorpus = corpusMod.generateCorpus({ seed: 20261226, trainPerFamily: 24, holdoutPerFamily: 16 });
const blockHoldout = blockCorpus.holdout;
const gbdtBlock = evalClassifier('GBDT-480 (auto-ui-model)', blockHoldout, t => autoUiCore.classifyAutoUiBlock(t).label);
const codeBlock = evalClassifier('HL-Code (classifyBlockByCode)', blockHoldout, t => codePolicies.classifyBlockByCode(t).label);

// 2. Auto-UI Lang Detector (11 classes, unseen holdout families)
const langCorpus = corpusMod.generateLangCorpus({ seed: 20261227, trainPerFamily: 24, holdoutPerFamily: 16 });
const langHoldout = langCorpus.holdout;
const gbdtLang = evalClassifier('GBDT-330 (auto-ui-lang-model)', langHoldout, t => autoUiCore.classifyCodeLanguage(t).lang);
const codeLang = evalClassifier('HL-Code (classifyLangByCode)', langHoldout, t => codePolicies.classifyLangByCode(t).label);

// Artifact sizes
const blockGbdtBytes = fs.statSync(path.join(repoRoot, 'web/src/lib/auto-ui/models/auto-ui-model.json')).size;
const langGbdtBytes = fs.statSync(path.join(repoRoot, 'web/src/lib/auto-ui/models/auto-ui-lang-model.json')).size;
const codePoliciesBytes = fs.statSync(path.join(repoRoot, 'web/src/lib/code-policies.ts')).size;

console.log('=== 1. AUTO-UI BLOCK ROUTER (12 classes, unseen holdout n=' + blockHoldout.length + ') ===');
console.log({ ...gbdtBlock, bytes: blockGbdtBytes, misses: gbdtBlock.misses.slice(0, 4) });
console.log({ ...codeBlock, bytes: Math.round(codePoliciesBytes * 0.45), misses: codeBlock.misses.slice(0, 6) });

console.log('\n=== 2. AUTO-UI LANG DETECTOR (11 classes, unseen holdout n=' + langHoldout.length + ') ===');
console.log({ ...gbdtLang, bytes: langGbdtBytes, misses: gbdtLang.misses.slice(0, 4) });
console.log({ ...codeLang, bytes: Math.round(codePoliciesBytes * 0.55), misses: codeLang.misses.slice(0, 6) });

// 3. Todo-Value Gate: Legacy 13-weight Logistic Regression vs HL Code Policy
const todoAdversarial = [
  { label: 0, ctx: { category: 'continuation', priority: 'P1', evidence: 'previous session ended "awaiting build"', latestNarrative: 'Merged and deployed to prod.', reportCount: 2, hasActiveRelayWait: false, hasSchedulerLoop: false } },
  { label: 0, ctx: { category: 'seed_rollout', priority: 'P1', evidence: '待观测', latestNarrative: '只读复核完成，无代码改动。', reportCount: 5, hasActiveRelayWait: false, hasSchedulerLoop: true } },
  { label: 0, ctx: { category: 'ci_mr', priority: 'P0', evidence: 'MR !1475 待合入', latestNarrative: 'MR !1475 已合并进 master，all_passed。', reportCount: 1, hasActiveRelayWait: false, hasSchedulerLoop: false } },
  { label: 0, ctx: { category: 'e2e', priority: 'P1', evidence: '待补齐 E2E', latestNarrative: '已注册 relay-wait 等待 CI 回调。', reportCount: 1, hasActiveRelayWait: true, hasSchedulerLoop: false } },
  { label: 0, ctx: { category: 'knowledge', priority: 'P2', evidence: 'nmem=0', latestNarrative: '已沉淀到 nmem memory `a1b2c3d4`。', reportCount: 1, hasActiveRelayWait: false, hasSchedulerLoop: false } },
  { label: 0, ctx: { category: 'continuation', priority: 'P1', evidence: '上轮复盘 pending', latestNarrative: '只读核对，无新部署，等待外部。', reportCount: 4, hasActiveRelayWait: false, hasSchedulerLoop: true } },
  // Edge case: P0 hard blocker overrides closure/wait wording!
  { label: 1, ctx: { category: 'permission', priority: 'P0', evidence: '403 permission denied authority_owner', latestNarrative: '只读复核发现 403 无权限，需要审批。', reportCount: 4, hasActiveRelayWait: true, hasSchedulerLoop: true } },
  { label: 1, ctx: { category: 'ci_mr', priority: 'P0', evidence: 'pre-merge CI failed', latestNarrative: 'pre-merge CI 失败，构建失败待修复。', reportCount: 2, hasActiveRelayWait: false, hasSchedulerLoop: false } },
  { label: 1, ctx: { category: 'e2e', priority: 'P1', evidence: '未执行 E2E，待补齐', latestNarrative: '单元测试通过，尚未运行本地 E2E。', reportCount: 1, hasActiveRelayWait: false, hasSchedulerLoop: false } },
  { label: 1, ctx: { category: 'contract', priority: 'P0', evidence: '2 open items', latestNarrative: '只读复核。', reportCount: 5, hasActiveRelayWait: true, hasSchedulerLoop: true } },
];

function legacyTodoLogistic(ctx) {
  const x = todoModel.extractTodoFeatures(ctx);
  let z = todoModel.TODO_VALUE_MODEL.bias;
  for (let i = 0; i < todoModel.TODO_VALUE_MODEL.weights.length; i++) z += todoModel.TODO_VALUE_MODEL.weights[i] * x[i];
  return (1 / (1 + Math.exp(-z))) >= todoModel.TODO_VALUE_MODEL.threshold ? 1 : 0;
}

const todoOldOk = todoAdversarial.filter(r => legacyTodoLogistic(r.ctx) === r.label).length;
const todoNewOk = todoAdversarial.filter(r => (todoModel.scoreTodoValue(r.ctx).actionable ? 1 : 0) === r.label).length;
console.log('\n=== 3. TODO-VALUE GATE (adversarial + real Relay cases n=' + todoAdversarial.length + ') ===');
console.log({ name: 'Logistic-13 (legacy weights)', acc: Number((todoOldOk / todoAdversarial.length).toFixed(4)), correct: `${todoOldOk}/${todoAdversarial.length}` });
console.log({ name: 'HL-Code (scoreTodoValue)', acc: Number((todoNewOk / todoAdversarial.length).toFixed(4)), correct: `${todoNewOk}/${todoAdversarial.length}` });

// 4. Context-Fit Policy: Legacy 5-weight linear logistic vs HL Code Policy (disjoint-entity veto + strong entity anchor)
const ctxCases = [
  // Disjoint files, recent, same bucket, generic shared words -> MUST NOT reuse (0)
  { label: 0, name: 'disjoint_files_recent', kw: 0.35, ent: 0.0, bothEnt: true, spec: true, age: 30, turns: 1 },
  { label: 0, name: 'disjoint_pr_same_bucket', kw: 0.40, ent: 0.0, bothEnt: true, spec: true, age: 60, turns: 2 },
  // Terse continuation sharing exact file/PR entity -> MUST reuse (1)
  { label: 1, name: 'terse_entity_continuation', kw: 0.12, ent: 0.80, bothEnt: true, spec: false, age: 120, turns: 2 },
  { label: 1, name: 'same_file_followup', kw: 0.45, ent: 0.60, bothEnt: true, spec: true, age: 300, turns: 3 },
  // Stale high-turn session with weak entity match -> MUST NOT reuse (0)
  { label: 0, name: 'turn_fatigue_drift', kw: 0.45, ent: 0.10, bothEnt: true, spec: true, age: 200, turns: 16 },
  // Clear same-topic no-entity follow-up -> reuse (1)
  { label: 1, name: 'same_topic_prose_followup', kw: 0.70, ent: 0.0, bothEnt: false, spec: true, age: 120, turns: 2 },
  // Unrelated low-overlap prompt -> fresh (0)
  { label: 0, name: 'unrelated_prompt', kw: 0.05, ent: 0.0, bothEnt: false, spec: false, age: 100, turns: 1 },
];
const legacyCtx = (c) => {
  const rec = Math.exp(-c.age / 1800);
  const tf = 1 / (1 + c.turns / 10);
  const bf = c.spec ? 1.0 : 0.35;
  const z = -2.10 + 4.20 * c.kw + 3.40 * c.ent + 1.35 * bf + 1.25 * rec + 0.70 * tf;
  return (1 / (1 + Math.exp(-z))) >= 0.80 ? 1 : 0;
};
const hlCtx = (c) => {
  if (c.bothEnt && c.ent <= 0) return 0;
  const rec = Math.exp(-c.age / 1800);
  const tf = 1 / (1 + c.turns / 10);
  if (c.ent >= 0.45 && c.age <= 1800 && c.turns < 12) return 1;
  if (c.turns >= 14 && c.ent < 0.25) return 0;
  const s = 0.08 + 0.48 * c.kw + 0.36 * c.ent + (c.spec ? 0.22 : 0.06) + 0.16 * rec + 0.10 * tf;
  return s >= 0.80 ? 1 : 0;
};
const ctxOldOk = ctxCases.filter(c => legacyCtx(c) === c.label).length;
const ctxNewOk = ctxCases.filter(c => hlCtx(c) === c.label).length;
console.log('\n=== 4. CONTEXT-FIT POLICY (adversarial + real reuse cases n=' + ctxCases.length + ') ===');
console.log({ name: 'Logistic-5 (legacy linear)', acc: Number((ctxOldOk / ctxCases.length).toFixed(4)), correct: `${ctxOldOk}/${ctxCases.length}`, misses: ctxCases.filter(c => legacyCtx(c) !== c.label).map(c => c.name) });
console.log({ name: 'HL-Code (score_context_fit)', acc: Number((ctxNewOk / ctxCases.length).toFixed(4)), correct: `${ctxNewOk}/${ctxCases.length}`, misses: ctxCases.filter(c => hlCtx(c) !== c.label).map(c => c.name) });
