#!/usr/bin/env python3
"""Mutation harness for web/spec/event_attention.ts: each dropped-important /
noise-flood defect must be caught as the matching invariant violation."""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / 'web/spec/event_attention.ts'
OUT = ROOT / '.tmp/spec-mut'
LOCAL_TLA = ROOT / '.tmp/toolchain/tla-ts/node_modules/.bin/tla'
TLA = os.environ.get('TLA') or (str(LOCAL_TLA) if LOCAL_TLA.exists() else 'tla')
SRC = SPEC.read_text()

MUTATIONS = {
    # old newest-first window: noise evicts an already-admitted important event
    'newestfirst': ('''function admitNoise() {
  if (activeInWindow + importantInWindow + noiseInWindow < CAP) {
    noiseInWindow = noiseInWindow + 1;
  }
}''', '''function admitNoise() {
  if (activeInWindow + importantInWindow + noiseInWindow >= CAP) {
    importantInWindow = 0;
    activeInWindow = 0;
  }
  noiseInWindow = noiseInWindow + 1;
}'''),
    # old fail-closed value gate: an analytical answer without a commit marker
    # is classified status and never delivered
    'failclosed': ('''  if (analyticalPending) {
    analyticalPolled = true;
    analyticalPending = false;
    analyticalDelivered = true;
  }''', '''  if (analyticalPending) {
    analyticalPolled = true;
    analyticalPending = false;
    analyticalDelivered = false;
  }'''),
    # noise takes the thread cooldown claim, swallowing the next real delivery
    'noiseclaim': ('''  if (noisePending) {
    noisePolled = true;
    noisePending = false;
  }''', '''  if (noisePending) {
    noisePolled = true;
    noisePending = false;
    jobClaim = 0;
  }'''),
    # noise wakes the operator
    'noisenotify': ('''  if (noisePending) {
    noisePolled = true;
    noisePending = false;
  }''', '''  if (noisePending) {
    noisePolled = true;
    noisePending = false;
    noiseDelivered = true;
  }'''),
    # human-decision escalation filtered like a status event
    'decisionfiltered': ('''  if (decisionPending) {
    decisionPolled = true;
    decisionPending = false;
    decisionDelivered = true;
  }''', '''  if (decisionPending) {
    decisionPolled = true;
    decisionPending = false;
    decisionDelivered = false;
  }'''),
}

expected = {
    'newestfirst': ['invImportantNeverEvictedByNoise'],
    'failclosed': ['invAnalyticalFailOpen'],
    'noiseclaim': ['invNoiseNeverConsumesThread'],
    'noisenotify': ['invNoiseNeverNotifies'],
    'decisionfiltered': ['invDecisionAlwaysDelivered'],
}

OUT.mkdir(parents=True, exist_ok=True)
failures = 0
for name, (old, new) in MUTATIONS.items():
    if old not in SRC:
        print(f'ERROR {name}: anchor not found'); failures += 1; continue
    path = OUT / f'{name}-event_attention.ts'
    path.write_text(SRC.replace(old, new, 1))
    res = subprocess.run(['timeout', '240', TLA, str(path)], capture_output=True, text=True)
    out = res.stdout + res.stderr
    hit = re.search(r'Error: Invariant (\w+) is violated', out)
    ok = bool(hit) and hit.group(1) in expected[name]
    print(f'{"caught " if ok else "MISSED "} {name:16s} -> {hit.group(1) if hit else "no violation"} (expected {expected[name]})')
    if not ok:
        failures += 1
        OUT.joinpath(f'{name}-event_attention.log').write_text(out)
print('event-attention mutations caught:', len(MUTATIONS) - failures, '/', len(MUTATIONS))
sys.exit(1 if failures else 0)
