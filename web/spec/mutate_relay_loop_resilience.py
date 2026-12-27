#!/usr/bin/env python3
"""Mutation harness for web/spec/relay_loop_resilience.ts.

Each mutation re-introduces one runner-classification defect the fix removed and
must make `tla web/spec/relay_loop_resilience.ts` report an invariant violation.
A spec that catches nothing is decorative: this proves the warning-vs-failure
partitioning invariants are reachable and non-vacuous (#46658).
"""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / 'web/spec/relay_loop_resilience.ts'
OUT = ROOT / '.tmp/spec-mut'
LOCAL_TLA = ROOT / '.tmp/toolchain/tla-ts/node_modules/.bin/tla'
TLA = os.environ.get('TLA') or (str(LOCAL_TLA) if LOCAL_TLA.exists() else 'tla')
SRC = SPEC.read_text()

MUTATIONS = {
    # #46658 proper: a non-fatal warning is written into the failure input and a
    # completed turn no longer retires it, so `error_detail` stays non-empty on a
    # successful run and both the human-authorization and the clean-incomplete
    # gate read the run as failed.
    'warningdetail': [
        ('''export function nonFatalWarningArrives() {
  if (runnerPhase !== "running") return;
  warningSeen = true;
}''', '''export function nonFatalWarningArrives() {
  if (runnerPhase !== "running") return;
  warningSeen = true;
  failureSeen = true; // re-introduced #46658: the warning becomes the failure input
}'''),
        ('''  if (runnerPhase !== "running") return;
  failureSeen = false;
  runnerPhase = "completed";''', '''  if (runnerPhase !== "running") return;
  runnerPhase = "completed"; // re-introduced #46658: a completed turn keeps the failure'''),
    ],
    # Bound obligations escalate anyway: the report whose items all wait on the
    # operator still opens a review.
    'boundescalates': [
        ('''  if (humanAuthGateActive()) {
    // Every open item waits on the operator: note it, open no review.''',
         '''  if (false && humanAuthGateActive()) {
    // re-introduced: bound obligations escalate anyway'''),
    ],
    # A real failure stops escalating: the opposite direction of the same gate.
    'failurequiet': [
        ('''    // Unblocked items and real failures both need a reviewer.
    operatorGateNoted = false;
    reportEscalated = true;''', '''    // re-introduced: a real failure never escalates
    operatorGateNoted = false;
    reportEscalated = false;'''),
    ],
}

expected = {
    'warningdetail': 'invWarningIsNeverFailureDetail',
    'boundescalates': 'invBoundObligationsNeverEscalate',
    'failurequiet': 'invRealFailureAlwaysEscalates',
}

OUT.mkdir(parents=True, exist_ok=True)
failures = 0
for name, patches in MUTATIONS.items():
    mutated = SRC
    for old, new in patches:
        if old not in mutated:
            print(f'ERROR {name}: anchor not found'); failures += 1; break
        mutated = mutated.replace(old, new, 1)
    else:
        path = OUT / f'relay-loop-{name}.ts'
        path.write_text(mutated)
        res = subprocess.run(['timeout', '240', TLA, str(path)], capture_output=True, text=True)
        out = res.stdout + res.stderr
        hit = re.search(r'Error: Invariant (\w+) is violated', out)
        ok = bool(hit) and hit.group(1) == expected[name]
        print(f'{"caught " if ok else "MISSED "} {name:16s} -> {hit.group(1) if hit else "no violation"} (expected {expected[name]})')
        if not ok:
            failures += 1
            OUT.joinpath(f'relay-loop-{name}.log').write_text(out)
print('mutations caught:', len(MUTATIONS) - failures, '/', len(MUTATIONS))
sys.exit(1 if failures else 0)
