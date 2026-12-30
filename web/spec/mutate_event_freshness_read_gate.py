#!/usr/bin/env python3
"""Mutation harness for web/spec/event_freshness_read_gate.ts: proves that
re-introducing stale replay, read-only no-op notifications, or already-read
re-triggering (#111743) is caught by the matching invariant."""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / 'web/spec/event_freshness_read_gate.ts'
OUT = ROOT / '.tmp/spec-mut'
LOCAL_TLA = ROOT / '.tmp/toolchain/tla-ts/node_modules/.bin/tla'
TLA = os.environ.get('TLA') or (str(LOCAL_TLA) if LOCAL_TLA.exists() else 'tla')
SRC = SPEC.read_text()

MUTATIONS = {
    'replay_stale_event': ('''  if (ev1Arrived && cursor < 1) {
    // Stale non-escalation: advance cursor silently, never notify/unread.
    cursor = 1;
  }''', '''  if (ev1Arrived && cursor < 1) {
    cursor = 1;
    staleNotified = true;
  }'''),
    'notify_readonly_noop': ('''  if (ev2Arrived && cursor < 2) {
    // Read-only no-op status: advance cursor silently, never notify/unread.
    cursor = 2;
  }''', '''  if (ev2Arrived && cursor < 2) {
    cursor = 2;
    noopNotified = true;
  }'''),
    'retrigger_already_read': ('''  if (ev3Arrived && cursor < 3) {
    cursor = 3;
    if (readMark < 3) {
      freshDelivered = true;
    }
  }''', '''  if (ev3Arrived && cursor < 3) {
    cursor = 3;
    if (readMark >= 3) readNotified = true;
    else freshDelivered = true;
  }'''),
}

expected = {
    'replay_stale_event': ['invStaleNeverTriggers'],
    'notify_readonly_noop': ['invReadonlyNoopNeverTriggers'],
    'retrigger_already_read': ['invAlreadyReadNeverRetriggers'],
}

OUT.mkdir(parents=True, exist_ok=True)
failures = 0
for name, (old, new) in MUTATIONS.items():
    if old not in SRC:
        print(f'ERROR {name}: anchor not found'); failures += 1; continue
    path = OUT / f'{name}-event_freshness_read_gate.ts'
    path.write_text(SRC.replace(old, new, 1))
    res = subprocess.run(['timeout', '240', TLA, str(path)], capture_output=True, text=True)
    out = res.stdout + res.stderr
    hit = re.search(r'Error: Invariant (\w+) is violated', out)
    ok = bool(hit) and hit.group(1) in expected[name]
    print(f'{"caught " if ok else "MISSED "} {name:24s} -> {hit.group(1) if hit else "no violation"} (expected {expected[name]})')
    if not ok:
        failures += 1
        OUT.joinpath(f'{name}-event_freshness_read_gate.log').write_text(out)
print('event-freshness-read-gate mutations caught:', len(MUTATIONS) - failures, '/', len(MUTATIONS))
sys.exit(1 if failures else 0)
