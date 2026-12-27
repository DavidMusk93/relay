#!/usr/bin/env python3
"""Mutation harness for web/spec/notify_delivery_gate.ts: each old silent-drop
defect (#85876) must be caught as the matching invariant violation."""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / 'web/spec/notify_delivery_gate.ts'
OUT = ROOT / '.tmp/spec-mut'
LOCAL_TLA = ROOT / '.tmp/toolchain/tla-ts/node_modules/.bin/tla'
TLA = os.environ.get('TLA') or (str(LOCAL_TLA) if LOCAL_TLA.exists() else 'tla')
SRC = SPEC.read_text()

MUTATIONS = {
    # old presence rule: a visible window is "present" even without focus
    'hiddenonly': ('''function operatorPresent(): boolean {
  return !hidden && focused;
}''', '''function operatorPresent(): boolean {
  return !hidden;
}'''),
    # old 5-minute expiry: a report older than 5 min at poll is swallowed
    'agegate': ('''  // Absent (hidden or visible-but-unfocused): deliver regardless of age.
  delivered = true;''', '''  if (reportAgeMs > OLD_MAX_AGE_MS) {
    silentConsumed = true;
    highWater = reportId;
    return;
  }
  // Absent (hidden or visible-but-unfocused): deliver regardless of age.
  delivered = true;'''),
}

expected = {
    'hiddenonly': ['invVisibleUnfocusedIsAbsent'],
    'agegate': ['invAbsentOperatorNeverSilentlyDropped', 'invSuspendedReportDelivered'],
}

OUT.mkdir(parents=True, exist_ok=True)
failures = 0
for name, (old, new) in MUTATIONS.items():
    if old not in SRC:
        print(f'ERROR {name}: anchor not found'); failures += 1; continue
    path = OUT / f'{name}-delivery.ts'
    path.write_text(SRC.replace(old, new, 1))
    res = subprocess.run(['timeout', '240', TLA, str(path)], capture_output=True, text=True)
    out = res.stdout + res.stderr
    hit = re.search(r'Error: Invariant (\w+) is violated', out)
    ok = bool(hit) and hit.group(1) in expected[name]
    print(f'{"caught " if ok else "MISSED "} {name:10s} -> {hit.group(1) if hit else "no violation"} (expected {expected[name]})')
    if not ok:
        failures += 1
        OUT.joinpath(f'{name}-delivery.log').write_text(out)
print('delivery mutations caught:', len(MUTATIONS) - failures, '/', len(MUTATIONS))
sys.exit(1 if failures else 0)
