import test from 'node:test';
import assert from 'node:assert/strict';
import { classifyBlockByCode, classifyLangByCode } from '../dist/lib/code-policies.js';
import { generateCorpus, generateLangCorpus } from '../src/lib/auto-ui/train/corpus.mjs';

test('HL pure-code block policy achieves >= 99% on unseen auto-ui holdout families', () => {
  const { holdout } = generateCorpus({ seed: 20261226, trainPerFamily: 24, holdoutPerFamily: 16 });
  let ok = 0;
  for (const s of holdout) {
    if (classifyBlockByCode(s.text).label === s.label) ok++;
  }
  const acc = ok / holdout.length;
  assert.ok(acc >= 0.99, `expected >= 0.99 block holdout accuracy, got ${(acc * 100).toFixed(2)}%`);
});

test('HL pure-code lang policy beats 330-tree GBDT (>= 99% vs 93.32%) on unseen holdout families', () => {
  const { holdout } = generateLangCorpus({ seed: 20261227, trainPerFamily: 24, holdoutPerFamily: 16 });
  let ok = 0;
  for (const s of holdout) {
    if (classifyLangByCode(s.text).label === s.label) ok++;
  }
  const acc = ok / holdout.length;
  assert.ok(acc >= 0.99, `expected >= 0.99 lang holdout accuracy (beating 93.32% GBDT), got ${(acc * 100).toFixed(2)}%`);
});
