#!/usr/bin/env python3
"""Mutation harness for web/spec/budget_tree.ts.

Proves that removing the thread exhaustion guard or the wrap-up dispatch guard
causes TLC to violate the matching invariant.
"""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / 'web/spec/budget_tree.ts'
OUT = ROOT / '.tmp/spec-mut'
LOCAL_TLA = ROOT / '.tmp/toolchain/tla-ts/node_modules/.bin/tla'
TLA = os.environ.get('TLA') or (str(LOCAL_TLA) if LOCAL_TLA.exists() else 'tla')
SRC = SPEC.read_text()

MUTATIONS = {
    'run_over_cap': (
        '''  if (threadSpent >= THREAD_CAP) {
    phase = "exhausted";
    return;
  }''',
        '''  // mutated: skip thread cap check before starting turn
  if (threadSpent >= THREAD_CAP) {
    phase = "running";
    return;
  }''',
    ),
    'dispatch_over_cap': (
        '''  if (overBudget) {
    dispatchAttemptedOverCap = true;
    // Guard: reject dispatch when in wrap-up or exhausted state.
    return;
  }''',
        '''  if (overBudget) {
    dispatchAttemptedOverCap = true;
    dispatchExecutedOverCap = true;
    depth = depth + 1;
    dispatchesIssued = dispatchesIssued + 1;
    return;
  }''',
    ),
}

expected = {
    'run_over_cap': ['invNoRunWhenExhausted'],
    'dispatch_over_cap': ['invNoDispatchOverCap'],
}

OUT.mkdir(parents=True, exist_ok=True)
failures = 0
for name, (old, new) in MUTATIONS.items():
    if old not in SRC:
        print(f'ERROR {name}: anchor not found')
        failures += 1
        continue
    path = OUT / f'{name}-budget.ts'
    path.write_text(SRC.replace(old, new, 1))
    res = subprocess.run(['timeout', '120', TLA, str(path)], capture_output=True, text=True)
    out = res.stdout + res.stderr
    hit = re.search(r'Error: Invariant (\w+) is violated', out)
    ok = bool(hit) and hit.group(1) in expected[name]
    print(f'{"caught " if ok else "MISSED "} {name:18s} -> {hit.group(1) if hit else "no violation"} (expected {expected[name]})')
    if not ok:
        failures += 1
        OUT.joinpath(f'{name}-budget.log').write_text(out)
print('budget_tree mutations caught:', len(MUTATIONS) - failures, '/', len(MUTATIONS))
sys.exit(1 if failures else 0)
