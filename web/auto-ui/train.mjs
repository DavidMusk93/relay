#!/usr/bin/env node
// Auto-UI offline training pipeline.
//
//   corpus.mjs  ->  feature vectors  ->  multi-class gradient-boosted trees
//   (web/auto-ui)   (auto-ui-features)   (integer thresholds, int32 leaves)
//                                            |
//                                            v
//                         web/src/lib/auto-ui-model.ts  ->  browser inference
//
// Usage:
//   node web/auto-ui/train.mjs            # train + write model + metrics
//   node web/auto-ui/train.mjs --check    # verify committed model is reproducible
//
// Requires `npm run build` in web/ first (imports dist/lib/auto-ui-features.js).

import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { generateCorpus } from './corpus.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const webRoot = join(here, '..');
const distFeatures = join(webRoot, 'dist', 'lib', 'auto-ui-features.js');
if (!existsSync(distFeatures)) {
  console.error(`missing ${distFeatures}: run "npm run build" in web/ first`);
  process.exit(2);
}
const featuresMod = await import(distFeatures);
const { extractAutoUiFeatures, AUTO_UI_LABELS, AUTO_UI_FEATURES } = featuresMod;
const K = AUTO_UI_LABELS.length;
const F = AUTO_UI_FEATURES.length;

const MODEL_PATH = join(webRoot, 'src', 'lib', 'auto-ui-model.ts');
const METRICS_PATH = join(here, 'metrics.json');
const REAL_DIR = join(here, 'real');
const CHECK = process.argv.includes('--check');

const PARAMS = {
  seed: 20261225,
  trainPerFamily: 30,
  holdoutPerFamily: 20,
  rounds: 28,
  depth: 3,
  lr: 0.24,
  lambda: 1.5,
  minLeaf: 8,
  bins: 16, // 0..255 quantized features, bin = value >> 4
  leafScale: 32,
  maxLeaf: 1024,
};

function loadRealSamples() {
  const out = [];
  if (!existsSync(REAL_DIR)) return out;
  for (const name of readdirSync(REAL_DIR).filter((f) => f.endsWith('.jsonl')).sort()) {
    const lines = readFileSync(join(REAL_DIR, name), 'utf8').split('\n');
    for (const line of lines) {
      const t = line.trim();
      if (!t) continue;
      const obj = JSON.parse(t);
      if (!AUTO_UI_LABELS.includes(obj.label) || typeof obj.text !== 'string') {
        throw new Error(`${name}: invalid labeled row: ${t.slice(0, 80)}`);
      }
      out.push({ label: obj.label, text: obj.text });
    }
  }
  return out;
}

function buildMatrix(samples) {
  const n = samples.length;
  const X = new Uint8Array(n * F);
  const y = new Uint8Array(n);
  for (let i = 0; i < n; i++) {
    const s = samples[i];
    const vec = extractAutoUiFeatures(s.text);
    if (vec.length !== F) throw new Error(`feature vector length ${vec.length} != ${F}`);
    for (let j = 0; j < F; j++) X[i * F + j] = vec[j];
    y[i] = AUTO_UI_LABELS.indexOf(s.label);
  }
  return { n, X, y };
}

/* ------------------- quantized gradient-boosted trees ------------------- */

const BINS = PARAMS.bins;
const SHIFT = 4; // log2(BINS)

function fitTree(X, y, grad, hess, indices, depth, depthMax, minLeaf, lambda, lr, leafScale, maxLeaf) {
  const count = indices.length;
  let sumG = 0, sumH = 0;
  for (let i = 0; i < count; i++) { sumG += grad[indices[i]]; sumH += hess[indices[i]]; }

  const makeLeaf = () => {
    let v = Math.round((lr * sumG) / (sumH + lambda) * leafScale);
    if (v > maxLeaf) v = maxLeaf;
    if (v < -maxLeaf) v = -maxLeaf;
    return [v];
  };
  if (depth >= depthMax || count < minLeaf * 2) return makeLeaf();

  const parentScore = (sumG * sumG) / (sumH + lambda);
  let bestGain = 1e-7;
  let bestF = -1, bestT = 0;

  // Histograms per feature: sumG, sumH, count for each bin.
  const hG = new Float64Array(BINS);
  const hH = new Float64Array(BINS);
  const hC = new Int32Array(BINS);

  for (let f = 0; f < F; f++) {
    hG.fill(0); hH.fill(0); hC.fill(0);
    for (let i = 0; i < count; i++) {
      const idx = indices[i];
      const b = X[idx * F + f] >> SHIFT;
      hG[b] += grad[idx];
      hH[b] += hess[idx];
      hC[b]++;
    }
    let lG = 0, lH = 0, lC = 0;
    for (let b = 0; b < BINS - 1; b++) {
      lG += hG[b]; lH += hH[b]; lC += hC[b];
      const rC = count - lC;
      if (lC < minLeaf || rC < minLeaf) continue;
      const rG = sumG - lG;
      const rH = sumH - lH;
      const gain = (lG * lG) / (lH + lambda) + (rG * rG) / (rH + lambda) - parentScore;
      if (gain > bestGain + 1e-9) {
        bestGain = gain;
        bestF = f;
        bestT = (b << SHIFT) | ((1 << SHIFT) - 1);
      }
    }
  }
  if (bestF < 0) return makeLeaf();

  const left = [], right = [];
  for (let i = 0; i < count; i++) {
    const idx = indices[i];
    if (X[idx * F + bestF] <= bestT) left.push(idx);
    else right.push(idx);
  }
  if (left.length < minLeaf || right.length < minLeaf) return makeLeaf();

  const lTree = fitTree(X, y, grad, hess, left, depth + 1, depthMax, minLeaf, lambda, lr, leafScale, maxLeaf);
  const rTree = fitTree(X, y, grad, hess, right, depth + 1, depthMax, minLeaf, lambda, lr, leafScale, maxLeaf);
  return [bestF, bestT, lTree, rTree];
}

function applyTree(tree, x, offset) {
  let node = tree;
  while (node.length === 4) {
    node = x[offset + node[0]] <= node[1] ? node[2] : node[3];
  }
  return node[0]; // already scaled by leafScale
}

function trainTrees(trainSet) {
  const t0 = Date.now();
  const { n: N, X, y } = trainSet;
  const logits = Array.from({ length: K }, () => new Int32Array(N));
  const trees = Array.from({ length: K }, () => []);
  const allIdx = Array.from({ length: N }, (_, i) => i);
  const grad = new Float64Array(N);
  const hess = new Float64Array(N);
  const probs = Array.from({ length: K }, () => new Float64Array(N));
  const scale = PARAMS.leafScale;

  for (let round = 0; round < PARAMS.rounds; round++) {
    for (let i = 0; i < N; i++) {
      let mx = -1e18;
      for (let k = 0; k < K; k++) if (logits[k][i] > mx) mx = logits[k][i];
      let z = 0;
      for (let k = 0; k < K; k++) {
        const e = Math.exp((logits[k][i] - mx) / scale);
        probs[k][i] = e;
        z += e;
      }
      for (let k = 0; k < K; k++) probs[k][i] /= z;
    }
    for (let k = 0; k < K; k++) {
      const pk = probs[k];
      for (let i = 0; i < N; i++) {
        const p = pk[i];
        grad[i] = (y[i] === k ? 1 : 0) - p;
        hess[i] = Math.max(p * (1 - p), 1e-5);
      }
      const tree = fitTree(X, y, grad, hess, allIdx, 0, PARAMS.depth, PARAMS.minLeaf, PARAMS.lambda, PARAMS.lr, scale, PARAMS.maxLeaf);
      trees[k].push(tree);
      const lk = logits[k];
      for (let i = 0; i < N; i++) lk[i] += applyTree(tree, X, i * F);
    }
    const elapsed = ((Date.now() - t0) / 1000).toFixed(1);
    if ((round + 1) % 4 === 0 || round + 1 === PARAMS.rounds) {
      console.log(`train round ${round + 1}/${PARAMS.rounds} elapsed=${elapsed}s`);
    }
  }
  return { trees, trainMs: Date.now() - t0 };
}

function evaluate(trees, set) {
  const confusion = Array.from({ length: K }, () => new Array(K).fill(0));
  let correct = 0;
  const { n: N, X, y } = set;
  for (let i = 0; i < N; i++) {
    let best = 0, bestV = -1e18;
    for (let k = 0; k < K; k++) {
      let s = 0;
      for (const tree of trees[k]) s += applyTree(tree, X, i * F);
      if (s > bestV) { bestV = s; best = k; }
    }
    confusion[y[i]][best]++;
    if (best === y[i]) correct++;
  }
  const perClass = {};
  let macroP = 0, macroR = 0, macroF1 = 0;
  AUTO_UI_LABELS.forEach((label, k) => {
    const tp = confusion[k][k];
    const pred = confusion.reduce((sum, row) => sum + row[k], 0);
    const actual = confusion[k].reduce((a, b) => a + b, 0);
    const precision = pred ? tp / pred : 0;
    const recall = actual ? tp / actual : 0;
    const f1 = precision + recall ? (2 * precision * recall) / (precision + recall) : 0;
    perClass[label] = { precision: round4(precision), recall: round4(recall), f1: round4(f1), support: actual };
    macroP += precision; macroR += recall; macroF1 += f1;
  });
  return {
    accuracy: round4(correct / Math.max(1, N)),
    macroPrecision: round4(macroP / K),
    macroRecall: round4(macroR / K),
    macroF1: round4(macroF1 / K),
    perClass,
  };
}

const round4 = (v) => Math.round(v * 10000) / 10000;

function writeModelSource(trees, metrics) {
  const lines = [];
  lines.push('// AUTO-GENERATED by web/auto-ui/train.mjs — do not edit by hand.');
  lines.push('// Retrain with: make auto-ui-train (or node web/auto-ui/train.mjs).');
  lines.push(`// Quantized decision-tree ensemble: ${K} classes x ${PARAMS.rounds} trees, depth <= ${PARAMS.depth}, integer thresholds in [0,255].`);
  lines.push(`// Holdout accuracy ${metrics.holdout.accuracy} (macro F1 ${metrics.holdout.macroF1}) on ${metrics.counts.holdout} unseen-layout blocks.`);
  lines.push('// Node encoding: [feature, threshold, left, right] or leaf [score]; scores are scaled by leafScale.');
  lines.push('');
  lines.push('export const AUTO_UI_MODEL = {');
  lines.push('  version: 1,');
  lines.push(`  leafScale: ${PARAMS.leafScale},`);
  lines.push(`  labels: ${JSON.stringify(AUTO_UI_LABELS)},`);
  lines.push(`  features: ${JSON.stringify(AUTO_UI_FEATURES)},`);
  lines.push('  trees: [');
  for (let k = 0; k < K; k++) {
    lines.push(`    ${JSON.stringify(trees[k])},`);
  }
  lines.push('  ],');
  lines.push('} as const;');
  lines.push('');
  return lines.join('\n');
}

function countNodes(tree) {
  return tree.length === 4 ? 1 + countNodes(tree[2]) + countNodes(tree[3]) : 1;
}

async function main() {
  if (!CHECK) console.log(`auto-ui: generating corpus (seed=${PARAMS.seed})`);
  const corpus = generateCorpus({ seed: PARAMS.seed, trainPerFamily: PARAMS.trainPerFamily, holdoutPerFamily: PARAMS.holdoutPerFamily, labels: AUTO_UI_LABELS });
  const real = loadRealSamples();
  if (real.length) corpus.train = corpus.train.concat(real);

  const trainSet = buildMatrix(corpus.train);
  const holdoutSet = buildMatrix(corpus.holdout);
  console.log(`train=${trainSet.n} holdout=${holdoutSet.n} real=${real.length} features=${F} classes=${K}`);

  const { trees, trainMs } = trainTrees(trainSet);
  const trainMetrics = evaluate(trees, trainSet);
  const holdoutMetrics = evaluate(trees, holdoutSet);

  let nodeCount = 0;
  for (let k = 0; k < K; k++) for (const t of trees[k]) nodeCount += countNodes(t);

  const modelSrc = writeModelSource(trees, { holdout: holdoutMetrics, counts: { holdout: holdoutSet.n } });
  const modelBytes = Buffer.byteLength(modelSrc, 'utf8');
  const modelHash = createHash('sha256').update(modelSrc).digest('hex').slice(0, 16);

  const gates = {
    minHoldoutAccuracy: 0.9,
    minMacroF1: 0.88,
    minPerClassRecall: 0.65,
    maxModelBytes: 96 * 1024,
  };
  const worstRecallClass = Object.entries(holdoutMetrics.perClass).sort((a, b) => a[1].recall - b[1].recall)[0];
  const gateFailures = [];
  if (holdoutMetrics.accuracy < gates.minHoldoutAccuracy) gateFailures.push(`holdout accuracy ${holdoutMetrics.accuracy} < ${gates.minHoldoutAccuracy}`);
  if (holdoutMetrics.macroF1 < gates.minMacroF1) gateFailures.push(`macro F1 ${holdoutMetrics.macroF1} < ${gates.minMacroF1}`);
  if (worstRecallClass[1].recall < gates.minPerClassRecall) gateFailures.push(`class ${worstRecallClass[0]} recall ${worstRecallClass[1].recall} < ${gates.minPerClassRecall}`);
  if (modelBytes > gates.maxModelBytes) gateFailures.push(`model size ${modelBytes} > ${gates.maxModelBytes}`);

  const metrics = {
    version: 1,
    seed: PARAMS.seed,
    params: PARAMS,
    counts: { train: trainSet.n, holdout: holdoutSet.n, real: real.length },
    classes: K,
    features: F,
    nodeCount,
    modelBytes,
    modelHash,
    trainMs,
    timing: new Date().toISOString(),
    train: trainMetrics,
    holdout: holdoutMetrics,
    gates,
    gateFailures,
  };

  console.log(`holdout acc=${holdoutMetrics.accuracy} macroF1=${holdoutMetrics.macroF1} worst=${worstRecallClass[0]} recall=${worstRecallClass[1].recall}`);
  console.log(`model bytes=${modelBytes} nodes=${nodeCount} hash=${modelHash} trainMs=${trainMs}`);
  for (const [label, m] of Object.entries(holdoutMetrics.perClass)) {
    console.log(`  ${label.padEnd(12)} P=${m.precision.toFixed(3)} R=${m.recall.toFixed(3)} F1=${m.f1.toFixed(3)} n=${m.support}`);
  }

  if (CHECK) {
    const current = existsSync(MODEL_PATH) ? readFileSync(MODEL_PATH, 'utf8') : '';
    if (current !== modelSrc) {
      console.error('auto-ui --check: committed auto-ui-model.ts does not match deterministic retraining');
      process.exit(1);
    }
    if (gateFailures.length) {
      console.error('auto-ui --check: quality gates failed: ' + gateFailures.join('; '));
      process.exit(1);
    }
    console.log('auto-ui --check: model reproducible and quality gates pass');
    return;
  }

  mkdirSync(dirname(MODEL_PATH), { recursive: true });
  writeFileSync(MODEL_PATH, modelSrc);
  writeFileSync(METRICS_PATH, JSON.stringify(metrics, null, 2) + '\n');
  console.log(`wrote ${MODEL_PATH}`);
  console.log(`wrote ${METRICS_PATH}`);
  if (gateFailures.length) {
    console.error('auto-ui: quality gate failure: ' + gateFailures.join('; '));
    process.exit(1);
  }
}

await main();
