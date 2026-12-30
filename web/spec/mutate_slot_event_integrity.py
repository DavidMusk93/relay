#!/usr/bin/env python3
"""Mutation harness for web/spec/slot_event_integrity.ts: each slot-loss and
event-loss defect must be caught as the matching invariant violation."""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / 'web/spec/slot_event_integrity.ts'
OUT = ROOT / '.tmp/spec-mut'
LOCAL_TLA = ROOT / '.tmp/toolchain/tla-ts/node_modules/.bin/tla'
TLA = os.environ.get('TLA') or (str(LOCAL_TLA) if LOCAL_TLA.exists() else 'tla')
SRC = SPEC.read_text()

MUTATIONS = {
    # Old mailbox.c bug: raw a->qn includes running tasks in pendingCount
    'running_in_pending': ('''  if (t1 === 1 || t1 === 3) pend = pend + 1;
  if (t2 === 1 || t2 === 3) pend = pend + 1;''', '''  if (t1 === 1 || t1 === 2 || t1 === 3) pend = pend + 1;
  if (t2 === 1 || t2 === 2 || t2 === 3) pend = pend + 1;'''),
    # Old view.ts bug: expired-lease running task still occupies a working slot
    'expired_ghost_slot': ('''  if (t1 === 2) work = work + 1;
  if (t2 === 2) work = work + 1;''', '''  if (t1 === 2 || t1 === 3) work = work + 1;
  if (t2 === 2 || t2 === 3) work = work + 1;'''),
    # Old relay-loop bug: worker panic unwinds without decrementing workerActive
    'panic_slot_leak': ('''export function panicWorkerT1(): void {
  if (t1 !== 2 || workerPanicked) return;
  workerPanicked = true;
  t1 = 3;
  if (workerActive > 0) workerActive = workerActive - 1;
  recomputeSlotViews();
}''', '''export function panicWorkerT1(): void {
  if (t1 !== 2 || workerPanicked) return;
  workerPanicked = true;
  t1 = 3;
  recomputeSlotViews();
}'''),
    # Old app.ts bug: blocked/visible advances cursor while dropping unreadRootIds
    'drop_unread_root_ids': ('''export function syncBlockedOrVisible(): void {
  if (latestSeq <= clientCursor) return;
  const next = clientCursor + 1;
  if (next === 1) { inApp1 = true; failed1 = false; }
  else if (next === 2) { inApp2 = true; failed2 = false; }
  clientCursor = next;
}''', '''export function syncBlockedOrVisible(): void {
  if (latestSeq <= clientCursor) return;
  const next = clientCursor + 1;
  clientCursor = next;
}'''),
    # Old app.ts bug: Notification throw still advances clientCursor past failed event
    'advance_on_throw': ('''  if (next === 1 && !failed1) {
    failed1 = true;
    inApp1 = true;
  } else if (next === 2 && !failed2) {
    failed2 = true;
    inApp2 = true;
  }''', '''  if (next === 1 && !failed1) {
    failed1 = true;
    inApp1 = true;
    clientCursor = next;
  } else if (next === 2 && !failed2) {
    failed2 = true;
    inApp2 = true;
    clientCursor = next;
  }'''),
}

expected = {
    'running_in_pending': ['invNoGhostPendingWhileRunning', 'invIdleSlotsNotDoubleSubtracted'],
    'expired_ghost_slot': ['invNoGhostSlotOnExpiredLease', 'invNoSlotLeakOnPanic'],
    'panic_slot_leak': ['invNoSlotLeakOnPanic'],
    'drop_unread_root_ids': ['invNoSilentEventLoss'],
    'advance_on_throw': ['invCursorNeverSkipsFailedDelivery'],
}

OUT.mkdir(parents=True, exist_ok=True)
failures = 0
for name, (old, new) in MUTATIONS.items():
    if old not in SRC:
        print(f'ERROR {name}: anchor not found'); failures += 1; continue
    path = OUT / f'{name}-slot_event_integrity.ts'
    path.write_text(SRC.replace(old, new, 1))
    res = subprocess.run(['timeout', '240', TLA, str(path)], capture_output=True, text=True)
    out = res.stdout + res.stderr
    hit = re.search(r'Error: Invariant (\w+) is violated', out)
    ok = bool(hit) and hit.group(1) in expected[name]
    print(f'{"caught " if ok else "MISSED "} {name:22s} -> {hit.group(1) if hit else "no violation"} (expected {expected[name]})')
    if not ok:
        failures += 1
        OUT.joinpath(f'{name}-slot_event_integrity.log').write_text(out)
print('slot-event-integrity mutations caught:', len(MUTATIONS) - failures, '/', len(MUTATIONS))
sys.exit(1 if failures else 0)
