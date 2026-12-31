#!/usr/bin/env python3
"""Mutation harness for web/spec/operator_clarity_approvals.ts.

Proves the TLA+ model is non-vacuous by re-introducing 3 defects and verifying
TLC catches the matching invariant violation for each:
  1. Remove contract-item dedup -> violates `invNoDuplicateContractTodos`
  2. Drop approval from centralized queue -> violates `invApprovalsCentralized`
  3. Swallow blocked completion without in-app surfacing -> violates `invNoSilentLossOnBlockedPush`
"""
from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from pathlib import Path

SPEC = Path(__file__).resolve().parent / "operator_clarity_approvals.ts"
TLA_BIN = os.environ.get("TLA", "tla")

MUTATIONS = [
    (
        "duplicate_contract_todos",
        "  if (!threadAOpenContract) {\n    activeContractTodos = activeContractTodos + 1;\n  }",
        "  activeContractTodos = activeContractTodos + 1; // MUTATED: no contract-item dedup",
        "invNoDuplicateContractTodos",
    ),
    (
        "approval_buried_in_chat",
        "  approvalsInQueue = approvalsInQueue + 1;",
        "  // MUTATED: approval buried in chat, not added to centralized queue",
        "invApprovalsCentralized",
    ),
    (
        "blocked_push_silently_dropped",
        "  if (inAppVisibleCount < 4) inAppVisibleCount = inAppVisibleCount + 1;\n}\n\n/** Operator toggles",
        "  // MUTATED: blocked completion dropped silently\n}\n\n/** Operator toggles",
        "invNoSilentLossOnBlockedPush",
    ),
]


def main() -> int:
    base = SPEC.read_text(encoding="utf-8")
    for name, old, new, expected_inv in MUTATIONS:
        assert old in base, f"mutation {name}: target snippet not found"
        mutated = base.replace(old, new, 1)
        with tempfile.NamedTemporaryFile("w", suffix=".ts", delete=False, encoding="utf-8") as tf:
            tf.write(mutated)
            tmp_path = tf.name
        try:
            res = subprocess.run([TLA_BIN, tmp_path], text=True, capture_output=True)
            combined = (res.stdout or "") + "\n" + (res.stderr or "")
            if res.returncode == 0 or expected_inv not in combined:
                print(f"FAIL mutation {name}: expected {expected_inv} violation, rc={res.returncode}")
                print(combined[-800:])
                return 1
            print(f"PASS mutation {name}: caught {expected_inv}")
        finally:
            try:
                os.unlink(tmp_path)
            except OSError:
                pass
    print("operator_clarity_approvals mutation harness: 3/3 defects caught")
    return 0


if __name__ == "__main__":
    sys.exit(main())
