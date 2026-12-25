#!/usr/bin/env node
// Auto-UI offline training pipeline.
//
//   synthetic corpus (corpus.mjs)  +  anonymized real feature rows
//   (web/auto-ui/data/real-features.jsonl.gz, built by harvest.mjs)
//                     |
//                     v
//   92 quantized integer features (auto-ui-features.ts)
//                     |
//                     v
//   two gradient-boosted tree ensembles (12-class block router + 11-class
//   code-language detector), integer thresholds, int32 leaves, temperature
//   calibration on holdout
//                     |
//                     v
//   web/src/lib/auto-ui-model.ts + auto-ui-lang-model.ts
//
// Usage:
//   node web/auto-ui/train.mjs            # train + write models + metrics
//   node web/auto-ui/train.mjs --check    # verify committed models reproduce
//
// Requires `npm run build` in web/ first (imports dist/lib/auto-ui-features.js).

import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gunzipSync } from 'node:zlib';
import { generateCorpus, generateLangCorpus } from './corpus.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const webRoot = join(here, '..');
const distFeatures = join(webRoot, 'dist', 'lib', 'auto-ui-features.js');
if (!existsSync(distFeatures)) {
  console.error(`missing ${distFeatures}: run "npm run build" in web/ first`);
  process.exit(2);
}
const featuresMod = await import(distFeatures);
const { extractAutoUiFeatures, AUTO_UI_LABELS, AUTO_UI_FEATURES, AUTO_UI_CODE_LANGS, AUTO_UI_WORD_HASH_START } = featuresMod;
const K = AUTO_UI_LABELS.length;
const LK = AUTO_UI_CODE_LANGS.length;
const F = AUTO_UI_FEATURES.length;

const MODEL_PATH = join(webRoot, 'src', 'lib', 'auto-ui-model.ts');
const LANG_MODEL_PATH = join(webRoot, 'src', 'lib', 'auto-ui-lang-model.ts');
const METRICS_PATH = join(here, 'metrics.json');
const REAL_FEATURES_PATH = join(here, 'data', 'real-features.jsonl.gz');
const CHECK = process.argv.includes('--check');

const BLOCK_PARAMS = {
  seed: 20261226,
  trainPerFamily: 24,
  holdoutPerFamily: 16,
  rounds: 40,
  depth: 4,
  lr: 0.17,
  lambda: 2.0,
  minLeaf: 10,
  bins: 16,
  leafScale: 32,
  maxLeaf: 1024,
};
const LANG_PARAMS = {
  seed: 20261227,
  trainPerFamily: 24,
  holdoutPerFamily: 16,
  rounds: 30,
  depth: 4,
  lr: 0.18,
  lambda: 1.5,
  minLeaf: 8,
  bins: 16,
  leafScale: 32,
  maxLeaf: 1024,
};

const round4 = (v) => Math.round(v * 10000) / 10000;

function encodeFeatures(vec) {
  return Buffer.from(Uint8Array.from(vec.map((v) => Math.max(0, Math.min(255, Math.round(v)))))).toString('base64');
}
function decodeFeatures(b64) {
  const buf = Buffer.from(b64, 'base64');
  return Uint8Array.from(buf);
}

function loadRealFeatures() {
  if (!existsSync(REAL_FEATURES_PATH)) return { rows: [], sha: '' };
  const gz = readFileSync(REAL_FEATURES_PATH);
  const text = gunzipSync(gz).toString('utf8');
  const rows = [];
  for (const line of text.split('\n')) {
    if (!line.trim()) continue;
    const row = JSON.parse(line);
    const bytes = decodeFeatures(row.x);
    if (bytes.length !== F) throw new Error(`real feature row length ${bytes.length} != ${F}`);
    rows.push({ ...row, bytes });
  }
  const sha = createHash('sha256').update(gz).digest('hex').slice(0, 16);
  return { rows, sha };
}

function buildMatrix(samples, maskWordHash = false) {
  const n = samples.length;
  const X = new Uint8Array(n * F);
  const y = new Uint8Array(n);
  for (let i = 0; i < n; i++) {
    const s = samples[i];
    const vec = s.bytes || extractAutoUiFeatures(s.text);
    if (vec.length !== F) throw new Error(`feature vector length ${vec.length} != ${F}`);
    for (let j = 0; j < F; j++) X[i * F + j] = maskWordHash && j >= AUTO_UI_WORD_HASH_START ? 0 : vec[j];
    y[i] = s.yIndex;
  }
  // Balanced class weights (inverse sqrt frequency), normalized to mean 1.
  const counts = new Array(16).fill(0);
  for (let i = 0; i < n; i++) counts[y[i]]++;
  const w = new Float64Array(n);
  let sum = 0;
  for (let i = 0; i < n; i++) {
    w[i] = 1 / Math.sqrt(Math.max(1, counts[y[i]]));
    sum += w[i];
  }
  const scale = n / Math.max(1, sum);
  for (let i = 0; i < n; i++) w[i] *= scale;
  return { n, X, y, w };
}

/* ------------------- quantized gradient-boosted trees ------------------- */

const BINS = 16;
const SHIFT = 4;

function fitTree(X, grad, hess, indices, depth, p, S) {
  const count = indices.length;
  let sumG = 0, sumH = 0;
  for (let i = 0; i < count; i++) {
    const idx = indices[i];
    sumG += grad[idx];
    sumH += hess[idx];
  }
  const makeLeaf = () => {
    let v = Math.round((p.lr * sumG) / (sumH + p.lambda) * p.leafScale);
    if (v > p.maxLeaf) v = p.maxLeaf;
    if (v < -p.maxLeaf) v = -p.maxLeaf;
    return [v];
  };
  if (depth >= p.depth || count < p.minLeaf * 2) return makeLeaf();

  const parentScore = (sumG * sumG) / (sumH + p.lambda);
  let bestGain = 1e-7;
  let bestF = -1, bestT = 0;
  const hG = new Float64Array(BINS);
  const hH = new Float64Array(BINS);
  const hC = new Int32Array(BINS);

  for (let f = 0; f < S; f++) {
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
      if (lC < p.minLeaf || rC < p.minLeaf) continue;
      const rG = sumG - lG;
      const rH = sumH - lH;
      const gain = (lG * lG) / (lH + p.lambda) + (rG * rG) / (rH + p.lambda) - parentScore;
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
  if (left.length < p.minLeaf || right.length < p.minLeaf) return makeLeaf();
  const lTree = fitTree(X, grad, hess, left, depth + 1, p, S);
  const rTree = fitTree(X, grad, hess, right, depth + 1, p, S);
  return [bestF, bestT, lTree, rTree];
}

function applyTree(tree, x, offset) {
  let node = tree;
  while (node.length === 4) node = x[offset + node[0]] <= node[1] ? node[2] : node[3];
  return node[0];
}

function trainEnsemble(matrix, numClasses, p, name) {
  const t0 = Date.now();
  const { n: N, X, y, w } = matrix;
  const logits = Array.from({ length: numClasses }, () => new Int32Array(N));
  const trees = Array.from({ length: numClasses }, () => []);
  const allIdx = Array.from({ length: N }, (_, i) => i);
  const grad = new Float64Array(N);
  const hess = new Float64Array(N);
  const probs = Array.from({ length: numClasses }, () => new Float64Array(N));
  const scale = p.leafScale;
  for (let round = 0; round < p.rounds; round++) {
    for (let i = 0; i < N; i++) {
      let mx = -1e18;
      for (let k = 0; k < numClasses; k++) if (logits[k][i] > mx) mx = logits[k][i];
      let z = 0;
      for (let k = 0; k < numClasses; k++) {
        const e = Math.exp((logits[k][i] - mx) / scale);
        probs[k][i] = e; z += e;
      }
      for (let k = 0; k < numClasses; k++) probs[k][i] /= z;
    }
    for (let k = 0; k < numClasses; k++) {
      const pk = probs[k];
      for (let i = 0; i < N; i++) {
        const prob = pk[i];
        grad[i] = w[i] * ((y[i] === k ? 1 : 0) - prob);
        hess[i] = w[i] * Math.max(prob * (1 - prob), 1e-5);
      }
      const tree = fitTree(X, grad, hess, allIdx, 0, p, F);
      trees[k].push(tree);
      const lk = logits[k];
      for (let i = 0; i < N; i++) lk[i] += applyTree(tree, X, i * F);
    }
    if ((round + 1) % 8 === 0 || round + 1 === p.rounds) {
      const elapsed = ((Date.now() - t0) / 1000).toFixed(1);
      console.log(`${name} round ${round + 1}/${p.rounds} elapsed=${elapsed}s`);
    }
  }
  return { trees, trainMs: Date.now() - t0 };
}

function computeRawScores(trees, X, i) {
  const raw = new Float64Array(trees.length);
  for (let k = 0; k < trees.length; k++) {
    let s = 0;
    for (const tree of trees[k]) s += applyTree(tree, X, i * F);
    raw[k] = s;
  }
  return raw;
}

function probsFromRaw(raw, scale, temperature) {
  const T = scale * temperature;
  let mx = -1e18;
  for (let k = 0; k < raw.length; k++) if (raw[k] > mx) mx = raw[k];
  let z = 0;
  const p = new Float64Array(raw.length);
  for (let k = 0; k < raw.length; k++) {
    const e = Math.exp((raw[k] - mx) / T);
    p[k] = e; z += e;
  }
  for (let k = 0; k < raw.length; k++) p[k] /= z;
  return p;
}

function calibrateTemperature(trees, matrix, scale) {
  const { n: N, X, y } = matrix;
  const raws = Array.from({ length: N }, (_, i) => computeRawScores(trees, X, i));
  let bestT = 1, bestNll = Infinity;
  for (let ti = 50; ti <= 300; ti += 5) {
    const T = ti / 100;
    let nll = 0;
    for (let i = 0; i < N; i++) {
      const p = probsFromRaw(raws[i], scale, T);
      nll -= Math.log(Math.max(1e-9, p[y[i]]));
    }
    nll /= Math.max(1, N);
    if (nll < bestNll - 1e-9) { bestNll = nll; bestT = T; }
  }
  return round2(bestT);
}
const round2 = (v) => Math.round(v * 100) / 100;

function evaluate(trees, matrix, labels, scale, temperature) {
  const { n: N, X, y } = matrix;
  const C = labels.length;
  const confusion = Array.from({ length: C }, () => new Array(C).fill(0));
  let correct = 0, nll = 0;
  const eceBins = Array.from({ length: 10 }, () => ({ n: 0, conf: 0, acc: 0 }));
  for (let i = 0; i < N; i++) {
    const raw = computeRawScores(trees, X, i);
    const p = probsFromRaw(raw, scale, temperature);
    let best = 0;
    for (let k = 1; k < C; k++) if (p[k] > p[best]) best = k;
    confusion[y[i]][best]++;
    if (best === y[i]) correct++;
    nll -= Math.log(Math.max(1e-9, p[y[i]]));
    const conf = p[best];
    const b = Math.min(9, Math.floor(conf * 10));
    eceBins[b].n++; eceBins[b].conf += conf; eceBins[b].acc += best === y[i] ? 1 : 0;
  }
  let ece = 0;
  for (const b of eceBins) if (b.n) ece += (b.n / N) * Math.abs(b.acc / b.n - b.conf / b.n);

  const perClass = {};
  let macroP = 0, macroR = 0, macroF1 = 0, supported = 0;
  labels.forEach((label, k) => {
    const tp = confusion[k][k];
    const pred = confusion.reduce((sum, row) => sum + row[k], 0);
    const actual = confusion[k].reduce((a, b) => a + b, 0);
    const precision = pred ? tp / pred : 0;
    const recall = actual ? tp / actual : 0;
    const f1 = precision + recall ? (2 * precision * recall) / (precision + recall) : 0;
    perClass[label] = { precision: round4(precision), recall: round4(recall), f1: round4(f1), support: actual };
    if (actual > 0) {
      supported++;
      macroP += precision; macroR += recall; macroF1 += f1;
    }
  });
  const denom = Math.max(1, supported);
  return {
    accuracy: round4(correct / Math.max(1, N)),
    macroPrecision: round4(macroP / denom),
    macroRecall: round4(macroR / denom),
    macroF1: round4(macroF1 / denom),
    logLoss: round4(nll / Math.max(1, N)),
    ece: round4(ece),
    perClass,
  };
}

function countNodes(tree) {
  return tree.length === 4 ? 1 + countNodes(tree[2]) + countNodes(tree[3]) : 1;
}
function countAllNodes(trees) {
  return trees.reduce((n, ts) => n + ts.reduce((m, t) => m + countNodes(t), 0), 0);
}

function writeModelSource(path, constName, trees, labels, temperature, meta) {
  const lines = [];
  lines.push(`// AUTO-GENERATED by web/auto-ui/${meta.script} — do not edit by hand.`);
  lines.push(`// Retrain with: make auto-ui-train.`);
  lines.push(`// ${meta.comment}`);
  lines.push(`// Node encoding: [feature, threshold, left, right] or leaf [score]; scores are scaled by leafScale, then divided by temperature in softmax.`);
  lines.push('');
  lines.push(`export const ${constName} = {`);
  lines.push(`  version: 2,`);
  lines.push(`  leafScale: 32,`);
  lines.push(`  temperature: ${temperature},`);
  lines.push(`  labels: ${JSON.stringify(labels)},`);
  lines.push(`  features: ${JSON.stringify(AUTO_UI_FEATURES)},`);
  lines.push('  trees: [');
  for (let k = 0; k < labels.length; k++) lines.push(`    ${JSON.stringify(trees[k])},`);
  lines.push('  ],');
  lines.push('} as const;');
  lines.push('');
  return lines.join('\n');
}

function capByLabel(rows, cap) {
  const counts = new Map();
  const out = [];
  for (const row of rows) {
    const key = `${row.k}:${row.s}:${row.y}`;
    const c = counts.get(key) || 0;
    if (c >= cap) continue;
    counts.set(key, c + 1);
    out.push(row);
  }
  return out;
}

async function main() {
  const tStart = Date.now();
  console.log(`auto-ui: features=${F} blockClasses=${K} langClasses=${LK}`);
  const blockSynth = generateCorpus({
    seed: BLOCK_PARAMS.seed,
    trainPerFamily: BLOCK_PARAMS.trainPerFamily,
    holdoutPerFamily: BLOCK_PARAMS.holdoutPerFamily,
    labels: AUTO_UI_LABELS,
  });
  const langSynth = generateLangCorpus({
    seed: LANG_PARAMS.seed,
    trainPerFamily: LANG_PARAMS.trainPerFamily,
    holdoutPerFamily: LANG_PARAMS.holdoutPerFamily,
    labels: AUTO_UI_CODE_LANGS,
  });

  const real = loadRealFeatures();
  const realBlock = real.rows.filter((r) => r.k === 'b');
  const realLang = real.rows.filter((r) => r.k === 'l');
  const blockRealTrain = capByLabel(realBlock.filter((r) => r.h === 0), 220);
  const blockRealHold = capByLabel(realBlock.filter((r) => r.h === 1), 160);
  const langRealTrain = capByLabel(realLang.filter((r) => r.h === 0), 140);
  const langRealHold = capByLabel(realLang.filter((r) => r.h === 1), 100);

  const blockTrainRows = [
    ...blockSynth.train.map((s) => ({ ...s, yIndex: AUTO_UI_LABELS.indexOf(s.label) })),
    ...blockRealTrain.map((r) => ({ bytes: r.bytes, yIndex: AUTO_UI_LABELS.indexOf(r.y) })),
  ];
  const blockHoldSynth = blockSynth.holdout.map((s) => ({ ...s, yIndex: AUTO_UI_LABELS.indexOf(s.label) }));
  const blockHoldReal = blockRealHold.map((r) => ({ bytes: r.bytes, yIndex: AUTO_UI_LABELS.indexOf(r.y) }));
  const blockHoldAll = [...blockHoldSynth, ...blockHoldReal];

  const langTrainRows = [
    ...langSynth.train.map((s) => ({ ...s, yIndex: AUTO_UI_CODE_LANGS.indexOf(s.label) })),
    ...langRealTrain.map((r) => ({ bytes: r.bytes, yIndex: AUTO_UI_CODE_LANGS.indexOf(r.y) })),
  ];
  const langHoldSynth = langSynth.holdout.map((s) => ({ ...s, yIndex: AUTO_UI_CODE_LANGS.indexOf(s.label) }));
  const langHoldReal = langRealHold.map((r) => ({ bytes: r.bytes, yIndex: AUTO_UI_CODE_LANGS.indexOf(r.y) }));
  const langHoldAll = [...langHoldSynth, ...langHoldReal];

  console.log(`real data: block rows=${realBlock.length} (train kept ${blockRealTrain.length}, holdout kept ${blockRealHold.length}), lang rows=${realLang.length} (train kept ${langRealTrain.length}, holdout kept ${langRealHold.length}) sha=${real.sha || 'none'}`);

  let blockMatrix, blockHoldSynthM, blockHoldRealM, blockHoldAllM;
  let langMatrix, langHoldSynthM, langHoldRealM, langHoldAllM;
  try {
    blockMatrix = buildMatrix(blockTrainRows);
    blockHoldSynthM = buildMatrix(blockHoldSynth);
    blockHoldRealM = buildMatrix(blockHoldReal.length ? blockHoldReal : blockHoldSynth);
    blockHoldAllM = buildMatrix(blockHoldAll.length ? blockHoldAll : blockHoldSynth);
    langMatrix = buildMatrix(langTrainRows, true);
    langHoldSynthM = buildMatrix(langHoldSynth, true);
    langHoldRealM = buildMatrix(langHoldReal.length ? langHoldReal : langHoldSynth, true);
    langHoldAllM = buildMatrix(langHoldAll.length ? langHoldAll : langHoldSynth, true);
  } catch (err) {
    console.error(err.message);
    process.exit(2);
  }

  console.log(`training block model: n=${blockMatrix.n} holdout(synth=${blockHoldSynthM.n} real=${blockHoldRealM.n})`);
  const blockTrained = trainEnsemble(blockMatrix, K, BLOCK_PARAMS, 'block');
  const blockT = calibrateTemperature(blockTrained.trees, blockHoldAllM, BLOCK_PARAMS.leafScale);
  console.log(`block temperature=${blockT}`);
  const blockMetricsSynth = evaluate(blockTrained.trees, blockHoldSynthM, AUTO_UI_LABELS, BLOCK_PARAMS.leafScale, blockT);
  const blockMetricsReal = evaluate(blockTrained.trees, blockHoldRealM, AUTO_UI_LABELS, BLOCK_PARAMS.leafScale, blockT);
  const blockMetricsAll = evaluate(blockTrained.trees, blockHoldAllM, AUTO_UI_LABELS, BLOCK_PARAMS.leafScale, blockT);
  const blockMetricsTrain = evaluate(blockTrained.trees, blockMatrix, AUTO_UI_LABELS, BLOCK_PARAMS.leafScale, blockT);

  console.log(`training language model: n=${langMatrix.n} holdout(synth=${langHoldSynthM.n} real=${langHoldRealM.n})`);
  const langTrained = trainEnsemble(langMatrix, LK, LANG_PARAMS, 'lang');
  const langT = calibrateTemperature(langTrained.trees, langHoldAllM, LANG_PARAMS.leafScale);
  console.log(`lang temperature=${langT}`);
  const langMetricsSynth = evaluate(langTrained.trees, langHoldSynthM, AUTO_UI_CODE_LANGS, LANG_PARAMS.leafScale, langT);
  const langMetricsReal = evaluate(langTrained.trees, langHoldRealM, AUTO_UI_CODE_LANGS, LANG_PARAMS.leafScale, langT);
  const langMetricsAll = evaluate(langTrained.trees, langHoldAllM, AUTO_UI_CODE_LANGS, LANG_PARAMS.leafScale, langT);
  const langMetricsTrain = evaluate(langTrained.trees, langMatrix, AUTO_UI_CODE_LANGS, LANG_PARAMS.leafScale, langT);

  const blockSrc = writeModelSource(MODEL_PATH, 'AUTO_UI_MODEL', blockTrained.trees, AUTO_UI_LABELS, blockT, {
    script: 'train.mjs',
    comment: `Quantized tree ensemble: ${K} classes x ${BLOCK_PARAMS.rounds} trees, depth <= ${BLOCK_PARAMS.depth}; holdout synth=${blockMetricsSynth.accuracy}, real=${blockMetricsReal.accuracy}.`,
  });
  const langSrc = writeModelSource(LANG_MODEL_PATH, 'AUTO_UI_LANG_MODEL', langTrained.trees, AUTO_UI_CODE_LANGS, langT, {
    script: 'train.mjs',
    comment: `Code language detector: ${LK} classes x ${LANG_PARAMS.rounds} trees, depth <= ${LANG_PARAMS.depth}; holdout synth=${langMetricsSynth.accuracy}, real=${langMetricsReal.accuracy}.`,
  });
  const blockBytes = Buffer.byteLength(blockSrc, 'utf8');
  const langBytes = Buffer.byteLength(langSrc, 'utf8');
  const blockHash = createHash('sha256').update(blockSrc).digest('hex').slice(0, 16);
  const langHash = createHash('sha256').update(langSrc).digest('hex').slice(0, 16);
  const blockNodes = countAllNodes(blockTrained.trees);
  const langNodes = countAllNodes(langTrained.trees);

  const gates = {
    blockSynthAccuracy: 0.92,
    blockSynthMacroF1: 0.88,
    blockRealAccuracy: 0.8,
    blockRealMacroF1: 0.65,
    langSynthAccuracy: 0.85,
    langRealAccuracy: 0.7,
    maxBlockModelBytes: 260 * 1024,
    maxLangModelBytes: 160 * 1024,
  };
  const gateFailures = [];
  if (blockMetricsSynth.accuracy < gates.blockSynthAccuracy) gateFailures.push(`block synth accuracy ${blockMetricsSynth.accuracy} < ${gates.blockSynthAccuracy}`);
  if (blockMetricsSynth.macroF1 < gates.blockSynthMacroF1) gateFailures.push(`block synth macroF1 ${blockMetricsSynth.macroF1} < ${gates.blockSynthMacroF1}`);
  if (realBlock.length && blockMetricsReal.accuracy < gates.blockRealAccuracy) gateFailures.push(`block real accuracy ${blockMetricsReal.accuracy} < ${gates.blockRealAccuracy}`);
  if (realBlock.length && blockMetricsReal.macroF1 < gates.blockRealMacroF1) gateFailures.push(`block real macroF1 ${blockMetricsReal.macroF1} < ${gates.blockRealMacroF1}`);
  if (langMetricsSynth.accuracy < gates.langSynthAccuracy) gateFailures.push(`lang synth accuracy ${langMetricsSynth.accuracy} < ${gates.langSynthAccuracy}`);
  if (realLang.length && langMetricsReal.accuracy < gates.langRealAccuracy) gateFailures.push(`lang real accuracy ${langMetricsReal.accuracy} < ${gates.langRealAccuracy}`);
  if (blockBytes > gates.maxBlockModelBytes) gateFailures.push(`block model ${blockBytes} bytes > ${gates.maxBlockModelBytes}`);
  if (langBytes > gates.maxLangModelBytes) gateFailures.push(`lang model ${langBytes} bytes > ${gates.maxLangModelBytes}`);

  const metrics = {
    version: 2,
    features: F,
    blockClasses: K,
    langClasses: LK,
    params: { block: BLOCK_PARAMS, lang: LANG_PARAMS },
    data: {
      block: { synthTrain: blockSynth.train.length, synthHoldout: blockSynth.holdout.length, realRows: realBlock.length, realTrainKept: blockRealTrain.length, realHoldoutKept: blockRealHold.length },
      lang: { synthTrain: langSynth.train.length, synthHoldout: langSynth.holdout.length, realRows: realLang.length, realTrainKept: langRealTrain.length, realHoldoutKept: langRealHold.length },
      realFeaturesSha: real.sha || null,
    },
    block: {
      nodes: blockNodes,
      modelBytes: blockBytes,
      modelHash: blockHash,
      temperature: blockT,
      trainMs: blockTrained.trainMs,
      train: blockMetricsTrain,
      holdoutSynth: blockMetricsSynth,
      holdoutReal: blockMetricsReal,
      holdoutAll: blockMetricsAll,
    },
    lang: {
      nodes: langNodes,
      modelBytes: langBytes,
      modelHash: langHash,
      temperature: langT,
      trainMs: langTrained.trainMs,
      train: langMetricsTrain,
      holdoutSynth: langMetricsSynth,
      holdoutReal: langMetricsReal,
      holdoutAll: langMetricsAll,
    },
    timing: new Date().toISOString(),
    trainMsTotal: Date.now() - tStart,
    gates,
    gateFailures,
  };

  const reportModel = (name, all, labels, holdSynth, holdReal) => {
    console.log(`${name}: synthAcc=${holdSynth.accuracy} realAcc=${holdReal.accuracy} allAcc=${all.accuracy} macroF1(real)=${holdReal.macroF1} logLoss=${holdReal.logLoss} ece=${holdReal.ece}`);
    for (const [label, s] of Object.entries(holdReal.perClass)) {
      if (s.support > 0) console.log(`  ${label.padEnd(12)} P=${s.precision.toFixed(3)} R=${s.recall.toFixed(3)} F1=${s.f1.toFixed(3)} n=${s.support}`);
    }
  };
  reportModel('block', blockMetricsAll, AUTO_UI_LABELS, blockMetricsSynth, blockMetricsReal);
  reportModel('lang', langMetricsAll, AUTO_UI_CODE_LANGS, langMetricsSynth, langMetricsReal);
  console.log(`models: block=${blockBytes}B/${blockNodes}nodes/${blockHash} lang=${langBytes}B/${langNodes}nodes/${langHash} totalMs=${Date.now() - tStart}`);

  if (CHECK) {
    const curBlock = existsSync(MODEL_PATH) ? readFileSync(MODEL_PATH, 'utf8') : '';
    const curLang = existsSync(LANG_MODEL_PATH) ? readFileSync(LANG_MODEL_PATH, 'utf8') : '';
    if (curBlock !== blockSrc || curLang !== langSrc) {
      console.error('auto-ui --check: committed model files do not match deterministic retraining');
      process.exit(1);
    }
    if (gateFailures.length) {
      console.error('auto-ui --check: quality gates failed: ' + gateFailures.join('; '));
      process.exit(1);
    }
    console.log('auto-ui --check: models reproducible and quality gates pass');
    return;
  }

  mkdirSync(dirname(MODEL_PATH), { recursive: true });
  mkdirSync(dirname(REAL_FEATURES_PATH), { recursive: true });
  writeFileSync(MODEL_PATH, blockSrc);
  writeFileSync(LANG_MODEL_PATH, langSrc);
  writeFileSync(METRICS_PATH, JSON.stringify(metrics, null, 2) + '\n');
  console.log(`wrote ${MODEL_PATH}`);
  console.log(`wrote ${LANG_MODEL_PATH}`);
  console.log(`wrote ${METRICS_PATH}`);
  if (gateFailures.length) {
    console.error('auto-ui: quality gate failure: ' + gateFailures.join('; '));
    process.exit(1);
  }
}

await main();
