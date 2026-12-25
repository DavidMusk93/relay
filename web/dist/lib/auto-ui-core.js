// Auto-UI runtime: text sanitization + quantized decision-tree inference.
//
// Two committed model artifacts are produced by web/auto-ui/train.mjs from the
// shared 92-feature extractor in auto-ui-features.ts:
//   - auto-ui-model.ts      12-class block/UI router
//   - auto-ui-lang-model.ts 11-class code-language detector
// Inference is integer-only until the final softmax (plus a calibrated
// temperature), so it is deterministic and tiny. Rendering stays in
// markdown.ts: this module only answers "what kind of block is this, how sure
// am I, and which code language does it look like?" — callers must still
// validate structure and fall back losslessly when a renderer cannot preserve
// the source.
import { extractAutoUiFeatures, AUTO_UI_LABELS, AUTO_UI_FEATURES, AUTO_UI_CODE_LANGS, AUTO_UI_WORD_HASH_START, } from './auto-ui-features.js?v=9df9b309';
// @ts-ignore - generated TS module without literal tuple narrowing
import { AUTO_UI_MODEL } from './auto-ui-model.js?v=26d6000f';
// @ts-ignore - generated TS module without literal tuple narrowing
import { AUTO_UI_LANG_MODEL } from './auto-ui-lang-model.js?v=b19c5d77';
const MODEL = AUTO_UI_MODEL;
const LANG_MODEL = AUTO_UI_LANG_MODEL;
const LABELS = AUTO_UI_LABELS;
const LANG_LABELS = AUTO_UI_CODE_LANGS;
const LEAF_SCALE = Number(MODEL.leafScale) || 32;
const TEMPERATURE = Number(MODEL.temperature) || 1;
const LANG_LEAF_SCALE = Number(LANG_MODEL.leafScale) || 32;
const LANG_TEMPERATURE = Number(LANG_MODEL.temperature) || 1;
const TREES = MODEL.trees;
const LANG_TREES = LANG_MODEL.trees;
function walkTree(tree, x) {
    let node = tree;
    while (node.length === 4) {
        node = x[node[0]] <= node[1] ? node[2] : node[3];
    }
    return node[0];
}
function predict(model, labels, text, maskWordHash = false) {
    const features = extractAutoUiFeatures(text);
    if (maskWordHash) {
        for (let i = AUTO_UI_WORD_HASH_START; i < features.length; i++)
            features[i] = 0;
    }
    const trees = model.trees;
    const scale = Number(model.leafScale) || 32;
    const temperature = Number(model.temperature) || 1;
    const rawScores = new Array(labels.length);
    for (let k = 0; k < labels.length; k++) {
        let sum = 0;
        const classTrees = trees[k] || [];
        for (let t = 0; t < classTrees.length; t++)
            sum += walkTree(classTrees[t], features);
        rawScores[k] = sum;
    }
    let max = -Infinity;
    for (let k = 0; k < rawScores.length; k++)
        if (rawScores[k] > max)
            max = rawScores[k];
    const denom = scale * temperature;
    const exps = rawScores.map((v) => Math.exp((v - max) / denom));
    const total = exps.reduce((a, b) => a + b, 0) || 1;
    let best = 0;
    for (let k = 1; k < exps.length; k++)
        if (exps[k] > exps[best])
            best = k;
    const scores = {};
    for (let k = 0; k < labels.length; k++)
        scores[labels[k]] = Math.round((exps[k] / total) * 10000) / 10000;
    return {
        label: labels[best],
        confidence: Math.round((exps[best] / total) * 10000) / 10000,
        scores,
        features,
    };
}
/**
 * Sanitize raw user/model text before rendering: strip ANSI escape sequences,
 * C0 control bytes, zero-width/bidi controls, normalize CR/CRLF, trim trailing
 * spaces and collapse 3+ blank lines. Visible content is never altered.
 */
export function sanitizeAutoUiText(raw) {
    let s = String(raw ?? '');
    if (!s)
        return '';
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
export function classifyAutoUiBlock(raw) {
    const result = predict(MODEL, LABELS, String(raw ?? ''));
    return result;
}
/** Classify the code language of a code-like block (11 languages). */
export function classifyCodeLanguage(raw) {
    const result = predict(LANG_MODEL, LANG_LABELS, String(raw ?? ''), true);
    return { lang: result.label, confidence: result.confidence, scores: result.scores };
}
export function autoUiModelInfo() {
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
