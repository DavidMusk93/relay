#!/usr/bin/env python3
"""Mutation harness for web/spec/todo_self_evolution.ts: proves that promoting
an unverified candidate, oversubscribing slots, or re-dispatching a suppressed
FP pattern is caught by the matching invariant."""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / 'web/spec/todo_self_evolution.ts'
OUT = ROOT / '.tmp/spec-mut'
LOCAL_TLA = ROOT / '.tmp/toolchain/tla-ts/node_modules/.bin/tla'
TLA = os.environ.get('TLA') or (str(LOCAL_TLA) if LOCAL_TLA.exists() else 'tla')
SRC = SPEC.read_text()

MUTATIONS = {
    'promote_failed_model': ('''  if (candidateQualityOk && candidateTestsOk) {
    modelVersion = modelVersion + 1;
    trainedFpCount = fpFeedbackCount;
    if (fpFeedbackCount > 0) {
      fpPatternSuppressed = true;
    }
  }''', '''  if (candidateQualityOk && candidateTestsOk) {
    modelVersion = modelVersion + 1;
    trainedFpCount = fpFeedbackCount;
    if (fpFeedbackCount > 0) {
      fpPatternSuppressed = true;
    }
  } else {
    promotedBadCandidate = true;
  }'''),
    'redispatch_suppressed_fp': ('''  if (fpPatternSuppressed) return;''', '''  if (fpPatternSuppressed) {
    dispatchedAfterSuppression = true;
  }'''),
    'evolve_without_suppression': ('''    if (fpFeedbackCount > 0) {
      fpPatternSuppressed = true;
    }''', '''    // Bug: forgot to incorporate harvested FP into promoted weights'''),
}

expected = {
    'promote_failed_model': ['invNoPromotionOnGateFailure'],
    'redispatch_suppressed_fp': ['invSuppressedFpNeverRedispatched'],
    'evolve_without_suppression': ['invEvolvedModelSuppressesHarvestedFp'],
}

OUT.mkdir(parents=True, exist_ok=True)
failures = 0
for name, (old, new) in MUTATIONS.items():
    if old not in SRC:
        print(f'ERROR {name}: anchor not found'); failures += 1; continue
    path = OUT / f'{name}-todo_self_evolution.ts'
    path.write_text(SRC.replace(old, new, 1))
    res = subprocess.run(['timeout', '240', TLA, str(path)], capture_output=True, text=True)
    out = res.stdout + res.stderr
    hit = re.search(r'Error: Invariant (\w+) is violated', out)
    ok = bool(hit) and hit.group(1) in expected[name]
    print(f'{"caught " if ok else "MISSED "} {name:28s} -> {hit.group(1) if hit else "no violation"} (expected {expected[name]})')
    if not ok:
        failures += 1
        OUT.joinpath(f'{name}-todo_self_evolution.log').write_text(out)
print('todo-self-evolution mutations caught:', len(MUTATIONS) - failures, '/', len(MUTATIONS))
sys.exit(1 if failures else 0)
