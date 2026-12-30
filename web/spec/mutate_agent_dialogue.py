#!/usr/bin/env python3
"""Mutation harness for web/spec/agent_dialogue.ts.

Proves the TLA+ model is non-vacuous by re-introducing 3 real dialogue-protocol
defects and verifying TLC catches the matching invariant violation for each:
  1. Remove turn-cap guard -> violates `invBoundedTurns`
  2. Remove self-echo guard -> violates `invNoSelfEcho`
  3. Close valuable dialogue without indexing context -> violates `invContextSedimented`
"""
from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from pathlib import Path

SPEC = Path(__file__).resolve().parent / "agent_dialogue.ts"
TLA_BIN = os.environ.get("TLA", "tla")

MUTATIONS = [
    (
        "unbounded_turns",
        "if (turns >= MAX_TURNS) return;",
        "// MUTATED: removed MAX_TURNS guard",
        "invBoundedTurns",
    ),
    (
        "self_echo_allowed",
        "if (lastSpeaker === 2) return;",
        "// MUTATED: removed self-echo guard",
        "invNoSelfEcho",
    ),
    (
        "close_without_context_index",
        "if (valuable && (indexedTurns < turns || graphEdges === 0)) return;",
        "// MUTATED: allow closing valuable dialogue before indexing context",
        "invContextSedimented",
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
    print("agent_dialogue mutation harness: 3/3 defects caught")
    return 0


if __name__ == "__main__":
    sys.exit(main())
