#!/usr/bin/env python3
"""Mutation harness for web/spec/state_window_starvation.ts: verifies that
putting historical failures, closed-agent active items, or noise ahead of
recent operator-facing tasks/reports is caught as an invariant violation."""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / 'web/spec/state_window_starvation.ts'
OUT = ROOT / '.tmp/spec-mut'
LOCAL_TLA = ROOT / '.tmp/toolchain/tla-ts/node_modules/.bin/tla'
TLA = os.environ.get('TLA') or (str(LOCAL_TLA) if LOCAL_TLA.exists() else 'tla')
SRC = SPEC.read_text()

MUTATIONS = {
    # Old 0ba719f bug: terminal historical failures in Class 0 ahead of Class 1
    'old_failures_in_class0': ('''  // Class 0: ONLY genuinely live active work for open non-human agents.
  if (liveActive === 1 && rem > 0) {
    winLiveActive = 1;
    rem = rem - 1;
  }

  // Class 1: ALL operator-facing signal strictly newest-first:
  // recent ok report -> recent lead task -> old failures -> old closed/human msgs.
  if (recentOkReport === 1 && rem > 0) {
    winRecentOk = 1;
    rem = rem - 1;
  }
  if (recentTask === 1 && rem > 0) {
    winRecentTask = 1;
    rem = rem - 1;
  }
  for (let i = 0; i < oldFailures && rem > 0; i++) {
    winOldFailures = winOldFailures + 1;
    rem = rem - 1;
  }''', '''  // Mutated: old failures admitted in Class 0 ahead of recent ok/task
  if (liveActive === 1 && rem > 0) {
    winLiveActive = 1;
    rem = rem - 1;
  }
  for (let i = 0; i < oldFailures && rem > 0; i++) {
    winOldFailures = winOldFailures + 1;
    rem = rem - 1;
  }
  if (recentOkReport === 1 && rem > 0) {
    winRecentOk = 1;
    rem = rem - 1;
  }
  if (recentTask === 1 && rem > 0) {
    winRecentTask = 1;
    rem = rem - 1;
  }'''),
    # Old bug: closed-agent running review / @lead queued msg pinned in Class 0
    'closed_pinned_class0': ('''  if (liveActive === 1 && rem > 0) {
    winLiveActive = 1;
    rem = rem - 1;
  }''', '''  if (liveActive === 1 && rem > 0) {
    winLiveActive = 1;
    rem = rem - 1;
  }
  if (oldClosedActive === 1 && rem > 0) {
    winOldClosed = 1;
    rem = rem - 1;
  }'''),
    # Old newest-first bug: recent noise displaces recent signal
    'noise_before_signal': ('''  // Class 1: ALL operator-facing signal strictly newest-first:
  // recent ok report -> recent lead task -> old failures -> old closed/human msgs.
  if (recentOkReport === 1 && rem > 0) {''', '''  for (let i = 0; i < recentNoise && rem > 0; i++) {
    winNoise = winNoise + 1;
    rem = rem - 1;
  }
  if (recentOkReport === 1 && rem > 0) {'''),
}

expected = {
    'old_failures_in_class0': ['invRecentTaskNeverStarvedByOldFailures', 'invRecentOkReportNeverStarvedByOldFailures'],
    'closed_pinned_class0': ['invRecentTaskNeverStarvedByOldFailures', 'invRecentOkReportNeverStarvedByOldFailures', 'invWindowBounded'],
    'noise_before_signal': ['invNoiseNeverDisplacesSignal', 'invRecentTaskNeverStarvedByOldFailures', 'invRecentOkReportNeverStarvedByOldFailures'],
}

OUT.mkdir(parents=True, exist_ok=True)
failures = 0
for name, (old, new) in MUTATIONS.items():
    if old not in SRC:
        print(f'ERROR {name}: anchor not found'); failures += 1; continue
    path = OUT / f'{name}-state_window_starvation.ts'
    path.write_text(SRC.replace(old, new, 1))
    res = subprocess.run(['timeout', '240', TLA, str(path)], capture_output=True, text=True)
    out = res.stdout + res.stderr
    hit = re.search(r'Error: Invariant (\w+) is violated', out)
    ok = bool(hit) and hit.group(1) in expected[name]
    print(f'{"caught " if ok else "MISSED "} {name:24s} -> {hit.group(1) if hit else "no violation"} (expected {expected[name]})')
    if not ok:
        failures += 1
        OUT.joinpath(f'{name}-state_window_starvation.log').write_text(out)
print('state-window-starvation mutations caught:', len(MUTATIONS) - failures, '/', len(MUTATIONS))
sys.exit(1 if failures else 0)
