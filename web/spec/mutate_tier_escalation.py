#!/usr/bin/env python3
"""Mutation harness for web/spec/tier_escalation.ts."""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / 'web/spec/tier_escalation.ts'
OUT = ROOT / '.tmp/spec-mut'
LOCAL_TLA = ROOT / '.tmp/toolchain/tla-ts/node_modules/.bin/tla'
TLA = os.environ.get('TLA') or (str(LOCAL_TLA) if LOCAL_TLA.exists() else 'tla')
SRC = SPEC.read_text()

MUTATIONS = {
    'blind_escalate': (
        '''  if (!hasFailureReceipt) {
    // Guard: refuse blind escalation without a deterministic failure receipt.
    status = "human";
    return;
  }''',
        '''  if (!hasFailureReceipt) {
    unreceiptedEscalation = true;
    tier = 2;
    maxTierSeen = 2;
    status = "running";
    escalations = escalations + 1;
    return;
  }''',
    ),
    'ping_pong': (
        '''  // Terminal: never downgrade back to Tier-1.
  status = "human";''',
        '''  // Mutated: downgrade back to Tier-1 after Tier-2 failure.
  tier = 1;
  status = "running";''',
    ),
}

expected = {
    'blind_escalate': ['invEscalationRequiresReceipt'],
    'ping_pong': ['invMonotonicTier'],
}

OUT.mkdir(parents=True, exist_ok=True)
failures = 0
for name, (old, new) in MUTATIONS.items():
    if old not in SRC:
        print(f'ERROR {name}: anchor not found')
        failures += 1
        continue
    path = OUT / f'{name}-tier.ts'
    path.write_text(SRC.replace(old, new, 1))
    res = subprocess.run(['timeout', '120', TLA, str(path)], capture_output=True, text=True)
    out = res.stdout + res.stderr
    hit = re.search(r'Error: Invariant (\w+) is violated', out)
    ok = bool(hit) and hit.group(1) in expected[name]
    print(f'{"caught " if ok else "MISSED "} {name:16s} -> {hit.group(1) if hit else "no violation"} (expected {expected[name]})')
    if not ok:
        failures += 1
        OUT.joinpath(f'{name}-tier.log').write_text(out)
print('tier_escalation mutations caught:', len(MUTATIONS) - failures, '/', len(MUTATIONS))
sys.exit(1 if failures else 0)
