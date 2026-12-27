#!/usr/bin/env python3
"""Mutation harness: each mutation re-introduces one defect the fix removed and
must make `tla web/spec/notify_planner.ts` report an invariant violation."""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / 'web/spec/notify_planner.ts'
OUT = ROOT / '.tmp/spec-mut'
LOCAL_TLA = ROOT / '.tmp/toolchain/tla-ts/node_modules/.bin/tla'
TLA = os.environ.get('TLA') or (str(LOCAL_TLA) if LOCAL_TLA.exists() else 'tla')
SRC = SPEC.read_text()

MUTATIONS = {
    # old tombstone rule: any stored content claim suppresses forever
    'tombstone': ('''function try14() {
  if (pId14) return;
  if (14 <= visibleConsumedTo) { visibleResurrection = true; return; }
  if (contentAGate()) return;
  if (jobFd7Live()) return;
  deliver14();
}''', '''function try14() {
  if (pId14) return;
  if (14 <= visibleConsumedTo) { visibleResurrection = true; return; }
  if (pContentA >= 0 || mContentA >= 0) return;
  if (jobFd7Live()) return;
  deliver14();
}'''),
    # visible tab pushes, i.e. the alert the operator saw while watching the board
    'visiblepush': ('''  // The feed already shows these reports, so the tab consumes them silently.''',
                    '''  if (10 > highWater) try10();
  // The feed already shows these reports, so the tab consumes them silently.'''),
    # thread budget ignored
    'cooldownignore': ('''  if (contentBLive()) return;
  if (jobFd7Live()) return;
  deliver12();''', '''  if (contentBLive()) return;
  deliver12();'''),
    # content identity ignored: the re-sent report under a fresh id notifies again
    'contentignore': ('''function try11() {
  if (pId11) return;
  if (11 <= visibleConsumedTo) { visibleResurrection = true; return; }
  if (contentAGate()) return;
  if (jobFd7Live()) return;
  deliver11();
}''', '''function try11() {
  if (pId11) return;
  if (11 <= visibleConsumedTo) { visibleResurrection = true; return; }
  if (pJobFd7 < 0) {
    deliver11();
    return;
  }
  if (jobFd7Live()) return;
  deliver11();
}'''),
    # foreground switch keeps the pending background timer (the 20 s residue)
    'keeptimer': ('''  cancelPendingBackgroundTimer();
  // The foreground cadence is armed and the refresh happens immediately.
  armedTimer = "foreground";''', '''  /* dropped: neither the cancel nor the foreground re-arm runs, so the 20 s
     background timer armed while hidden is still the live cadence */'''),
    # cold start bursts the historical backlog
    'coldburst': ('''  advanceHighWater(maxSeen());
  coldStart = false;''', '''  if (10 > highWater) try10();
  advanceHighWater(maxSeen());
  coldStart = false;'''),
    # newest-first delivery order
    'newestfirst': ('''  if (10 > highWater) try10();
  if (11 > highWater) try11();
  if (has12 && 12 > highWater) try12();
  if (has13 && 13 > highWater) try13();
  if (has14 && 14 > highWater && now >= TTL_MS) noteOwedReport14();
  if (has14 && 14 > highWater) try14();''', '''  if (has14 && 14 > highWater && now >= TTL_MS) noteOwedReport14();
  if (has14 && 14 > highWater) try14();
  if (has13 && 13 > highWater) try13();
  if (has12 && 12 > highWater) try12();
  if (11 > highWater) try11();
  if (10 > highWater) try10();'''),
}

expected = {
    'tombstone': 'invExpiredClaimReleasesThread',
    'visiblepush': 'invVisibleNeverDelivers',
    'cooldownignore': 'invThreadCooldownHonoured',
    'contentignore': 'invContentIdentityIdempotent',
    'keeptimer': 'invNoBackgroundCadenceWhileVisible',
    'coldburst': 'invColdStartSilent',
    'newestfirst': 'invStrictlyAscendingDelivery',
}

OUT.mkdir(parents=True, exist_ok=True)
failures = 0
for name, (old, new) in MUTATIONS.items():
    if old not in SRC:
        print(f'ERROR {name}: anchor not found'); failures += 1; continue
    path = OUT / f'{name}.ts'
    path.write_text(SRC.replace(old, new, 1))
    res = subprocess.run(['timeout', '240', TLA, str(path)], capture_output=True, text=True)
    out = res.stdout + res.stderr
    hit = re.search(r'Error: Invariant (\w+) is violated', out)
    ok = bool(hit) and hit.group(1) == expected[name]
    print(f'{"caught " if ok else "MISSED "} {name:14s} -> {hit.group(1) if hit else "no violation"} (expected {expected[name]})')
    if not ok:
        failures += 1
        OUT.joinpath(f'{name}.log').write_text(out)
print('mutations caught:', len(MUTATIONS) - failures, '/', len(MUTATIONS))
sys.exit(1 if failures else 0)
