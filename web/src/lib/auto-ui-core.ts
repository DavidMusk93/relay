// Auto-UI runtime: text sanitization + quantized decision-tree inference.
//
// Two committed model artifacts are produced by web/auto-ui/train.mjs from the
// shared 113-feature extractor in auto-ui-features.ts:
//   - auto-ui-model.ts      12-class block/UI router
//   - auto-ui-lang-model.ts 11-class code-language detector
// Inference is integer-only until the final softmax (plus a calibrated
// temperature), so it is deterministic and tiny. Rendering stays in
// markdown.ts: this module only answers "what kind of block is this, how sure
// am I, and which code language does it look like?" — callers must still
// validate structure and fall back losslessly when a renderer cannot preserve
// the source.

import {
  extractAutoUiFeatures,
  AUTO_UI_LABELS,
  AUTO_UI_FEATURES,
  AUTO_UI_CODE_LANGS,
  AUTO_UI_WORD_HASH_START,
  type AutoUiLabel,
  type AutoUiCodeLang,
} from './auto-ui-features.js';
// @ts-ignore - generated TS module without literal tuple narrowing
import { AUTO_UI_MODEL } from './auto-ui-model.js';
// @ts-ignore - generated TS module without literal tuple narrowing
import { AUTO_UI_LANG_MODEL } from './auto-ui-lang-model.js';

type TreeNode = number[] | [number, number, TreeNode, TreeNode];

const MODEL: any = AUTO_UI_MODEL;
const LANG_MODEL: any = AUTO_UI_LANG_MODEL;
const LABELS: readonly AutoUiLabel[] = AUTO_UI_LABELS;
const LANG_LABELS: readonly AutoUiCodeLang[] = AUTO_UI_CODE_LANGS;
const LEAF_SCALE: number = Number(MODEL.leafScale) || 32;
const TEMPERATURE: number = Number(MODEL.temperature) || 1;
const LANG_LEAF_SCALE: number = Number(LANG_MODEL.leafScale) || 32;
const LANG_TEMPERATURE: number = Number(LANG_MODEL.temperature) || 1;
const TREES: TreeNode[][] = MODEL.trees;
const LANG_TREES: TreeNode[][] = LANG_MODEL.trees;

export type AutoUiPrediction = {
  label: AutoUiLabel;
  confidence: number;
  /** Top-1 minus top-2 calibrated softmax probability (decision margin). */
  margin: number;
  /** Normalized Shannon entropy in [0, 1] (0 = certain, 1 = uniform). */
  entropy: number;
  /** Raw softmax probabilities for every label, rounded to 4 decimals. */
  scores: Record<string, number>;
  /** Quantized integer feature vector, exposed for diagnostics and tests. */
  features: number[];
};

function walkTree(tree: TreeNode, x: number[]): number {
  let node: any = tree;
  while (node.length === 4) {
    node = x[node[0]] <= node[1] ? node[2] : node[3];
  }
  return node[0] as number;
}

function predict(model: any, labels: readonly string[], text: string, maskWordHash = false): { label: string; confidence: number; margin: number; entropy: number; scores: Record<string, number>; features: number[] } {
  const features = extractAutoUiFeatures(text);
  if (maskWordHash) {
    for (let i = AUTO_UI_WORD_HASH_START; i < features.length; i++) features[i] = 0;
  }
  const trees: TreeNode[][] = model.trees;
  const scale = Number(model.leafScale) || 32;
  const temperature = Number(model.temperature) || 1;
  const rawScores = new Array<number>(labels.length);
  for (let k = 0; k < labels.length; k++) {
    let sum = 0;
    const classTrees = trees[k] || [];
    for (let t = 0; t < classTrees.length; t++) sum += walkTree(classTrees[t], features);
    rawScores[k] = sum;
  }
  let max = -Infinity;
  for (let k = 0; k < rawScores.length; k++) if (rawScores[k] > max) max = rawScores[k];
  const denom = scale * temperature;
  const exps = rawScores.map((v) => Math.exp((v - max) / denom));
  const total = exps.reduce((a, b) => a + b, 0) || 1;
  let best = 0;
  let secondProb = 0;
  let h = 0;
  const probs = new Array<number>(labels.length);
  for (let k = 0; k < exps.length; k++) {
    const p = exps[k] / total;
    probs[k] = p;
    if (p > 1e-12) h -= p * Math.log(p);
    if (p > probs[best]) best = k;
  }
  for (let k = 0; k < probs.length; k++) {
    if (k !== best && probs[k] > secondProb) secondProb = probs[k];
  }
  const maxH = Math.log(Math.max(2, labels.length));
  const scores: Record<string, number> = {};
  for (let k = 0; k < labels.length; k++) scores[labels[k]] = Math.round(probs[k] * 10000) / 10000;
  return {
    label: labels[best],
    confidence: Math.round(probs[best] * 10000) / 10000,
    margin: Math.round(Math.max(0, probs[best] - secondProb) * 10000) / 10000,
    entropy: Math.round(Math.min(1, Math.max(0, h / maxH)) * 10000) / 10000,
    scores,
    features,
  };
}

/**
 * Sanitize raw user/model text before rendering: strip ANSI escape sequences,
 * C0 control bytes, zero-width/bidi controls, normalize CR/CRLF, trim trailing
 * spaces and collapse 3+ blank lines. Visible content is never altered.
 */
export function sanitizeAutoUiText(raw: unknown): string {
  let s = String(raw ?? '');
  if (!s) return '';
  // OSC / DCS / CSI escape sequences (colors, hyperlinks, terminal titles).
  s = s.replace(/\x1b\][^\x07\x1b]{0,2048}(?:\x07|\x1b\\)/g, '');
  s = s.replace(/\x1b\[[0-9;?]*[ -/]*[@-~]/g, '');
  s = s.replace(/\x1b[@-_]/g, '');
  // Remaining C0 controls except tab/newline; plus DEL and C1 controls.
  s = s.replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f\x85]/g, '');
  // Zero-width and bidi override characters.
  s = s.replace(/[\u200b-\u200f\u202a-\u202e\u2060-\u2064\ufeff]/g, '');
  // Normalize line endings; a bare CR is a terminal progress overwrite: keep all segments visible.
  s = s.replace(/\r\n?/g, '\n');
  s = s
    .split('\n')
    .map((line) => line.replace(/[ \t]+$/g, ''))
    .join('\n')
    .replace(/\n{3,}/g, '\n\n');
  return s;
}

/**
 * Classify one raw block into the Auto-UI taxonomy. Pure and deterministic.
 * The returned confidence is the temperature-calibrated softmax probability.
 */
export function classifyAutoUiBlock(raw: unknown): AutoUiPrediction {
  const result = predict(MODEL, LABELS, String(raw ?? ''));
  return result as AutoUiPrediction;
}

/** Classify the code language of a code-like block (11 languages). */
export function classifyCodeLanguage(raw: unknown): { lang: AutoUiCodeLang; confidence: number; margin: number; entropy: number; scores: Record<string, number>; features: number[] } {
  const result = predict(LANG_MODEL, LANG_LABELS, String(raw ?? ''), true);
  return { lang: result.label as AutoUiCodeLang, confidence: result.confidence, margin: result.margin, entropy: result.entropy, scores: result.scores, features: result.features };
}

export function autoUiModelInfo(): {
  version: number; labels: string[]; features: string[]; treeCount: number; leafScale: number; temperature: number;
  langLabels: string[]; langTreeCount: number; langTemperature: number;
} {
  return {
    version: Number(MODEL.version) || 0,
    labels: LABELS.slice(),
    features: AUTO_UI_FEATURES.slice(),
    treeCount: TREES.reduce((n, ts) => n + ts.length, 0),
    leafScale: LEAF_SCALE,
    temperature: TEMPERATURE,
    langLabels: LANG_LABELS.slice(),
    langTreeCount: LANG_TREES.reduce((n, ts) => n + ts.length, 0),
    langTemperature: LANG_TEMPERATURE,
  };
}
