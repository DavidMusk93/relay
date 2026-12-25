// Auto-UI runtime: text sanitization + quantized decision-tree inference.
//
// The model artifact (auto-ui-model.ts) is produced by web/auto-ui/train.mjs
// from the shared feature extractor in auto-ui-features.ts. Inference is
// integer-only until the final softmax, so it is deterministic and tiny.
// Rendering stays in markdown.ts: this module only answers "what kind of
// block is this, and how sure am I?" — callers must still validate structure
// and fall back losslessly when a renderer cannot preserve the source.

import { extractAutoUiFeatures, AUTO_UI_LABELS, AUTO_UI_FEATURES, type AutoUiLabel } from './auto-ui-features.js';
// @ts-ignore - generated TS module without literal tuple narrowing
import { AUTO_UI_MODEL } from './auto-ui-model.js';

type TreeNode = number[] | [number, number, TreeNode, TreeNode];

const MODEL: any = AUTO_UI_MODEL;
const LABELS: readonly AutoUiLabel[] = AUTO_UI_LABELS;
const LEAF_SCALE: number = Number(MODEL.leafScale) || 32;
const TREES: TreeNode[][] = MODEL.trees;

export type AutoUiPrediction = {
  label: AutoUiLabel;
  confidence: number;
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
 * The returned confidence is the softmax probability of the winning label.
 */
export function classifyAutoUiBlock(raw: unknown): AutoUiPrediction {
  const text = String(raw ?? '');
  const features = extractAutoUiFeatures(text);
  const rawScores = new Array<number>(LABELS.length);
  for (let k = 0; k < LABELS.length; k++) {
    let sum = 0;
    const classTrees = TREES[k] || [];
    for (let t = 0; t < classTrees.length; t++) sum += walkTree(classTrees[t], features);
    rawScores[k] = sum;
  }
  let max = -Infinity;
  for (let k = 0; k < rawScores.length; k++) if (rawScores[k] > max) max = rawScores[k];
  const exps = rawScores.map((v) => Math.exp((v - max) / LEAF_SCALE));
  const total = exps.reduce((a, b) => a + b, 0) || 1;
  let best = 0;
  for (let k = 1; k < exps.length; k++) if (exps[k] > exps[best]) best = k;
  const scores: Record<string, number> = {};
  for (let k = 0; k < LABELS.length; k++) scores[LABELS[k]] = Math.round((exps[k] / total) * 10000) / 10000;
  return {
    label: LABELS[best],
    confidence: Math.round((exps[best] / total) * 10000) / 10000,
    scores,
    features,
  };
}

export function autoUiModelInfo(): { version: number; labels: string[]; features: string[]; treeCount: number; leafScale: number } {
  return {
    version: Number(MODEL.version) || 0,
    labels: LABELS.slice(),
    features: AUTO_UI_FEATURES.slice(),
    treeCount: TREES.reduce((n, ts) => n + ts.length, 0),
    leafScale: LEAF_SCALE,
  };
}
