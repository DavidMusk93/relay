#!/usr/bin/env python3
"""Mutation harness for web/spec/branch_race.ts."""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / 'web/spec/branch_race.ts'
OUT = ROOT / '.tmp/spec-mut'
LOCAL_TLA = ROOT / '.tmp/toolchain/tla-ts/node_modules/.bin/tla'
TLA = os.environ.get('TLA') or (str(LOCAL_TLA) if LOCAL_TLA.exists() else 'tla')
SRC = SPEC.read_text()

MUTATIONS = {
    'double_promote': (
        '''  b1 = "promoted";
  if (b2 === "scored") b2 = "killed";''',
        '''  b1 = "promoted";
  if (b2 === "scored") b2 = "promoted";''',
    ),
    'orphan_loser': (
        '''  if (b2 === "scored") b2 = "killed";
  if (b3 === "scored") b3 = "killed";''',
        '''  // mutated: forget to kill loser b2
  if (b3 === "scored") b3 = "killed";''',
    ),
    'budget_overrun': (
        '''  if (b1Spent >= BRANCH_CAP) {
    b1 = "scored";
    return;
  }
  b1Spent = b1Spent + 1;
  totalSpent = totalSpent + 1;
  if (b1Spent >= BRANCH_CAP) {
    b1 = "scored";
  }''',
        '''  // mutated: allow spending past BRANCH_CAP
  b1Spent = b1Spent + 2;
  totalSpent = totalSpent + 2;''',
    ),
}

expected = {
    'double_promote': ['invAtMostOnePromoted'],
    'orphan_loser': ['invNoOrphanAfterDecided'],
    'budget_overrun': ['invBranchMicroBudgetBounded'],
}

OUT.mkdir(parents=True, exist_ok=True)
failures = 0
for name, (old, new) in MUTATIONS.items():
    if old not in SRC:
        print(f'ERROR {name}: anchor not found')
        failures += 1
        continue
    path = OUT / f'{name}-race.ts'
    path.write_text(SRC.replace(old, new, 1))
    res = subprocess.run(['timeout', '120', TLA, str(path)], capture_output=True, text=True)
    out = res.stdout + res.stderr
    hit = re.search(r'Error: Invariant (\w+) is violated', out)
    ok = bool(hit) and hit.group(1) in expected[name]
    print(f'{"caught " if ok else "MISSED "} {name:16s} -> {hit.group(1) if hit else "no violation"} (expected {expected[name]})')
    if not ok:
        failures += 1
        OUT.joinpath(f'{name}-race.log').write_text(out)
print('branch_race mutations caught:', len(MUTATIONS) - failures, '/', len(MUTATIONS))
sys.exit(1 if failures else 0)
