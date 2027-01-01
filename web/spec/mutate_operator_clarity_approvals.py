#!/usr/bin/env python3
"""Mutation harness for web/spec/operator_clarity_approvals.ts.

Proves the TLA+ model is non-vacuous by re-introducing 9 defects and verifying
TLC catches the matching invariant violation for each:
  1. Remove contract-item dedup -> violates `invNoDuplicateContractTodos`
  2. Drop approval from centralized queue -> violates `invApprovalsCentralized`
  3. Swallow blocked completion without in-app surfacing -> violates `invNoSilentLossOnBlockedPush`
  4. Let a normal operator comment clear pending approvals with state 1 but no provenance -> violates `invNoSilentApprovalResolution`
  5. Substring item match clears a sibling approval with state 1 but no provenance -> violates `invNoSilentApprovalResolution`
  6. Let an ambiguous direct-reply comment clear pending approvals with state 1 but no provenance -> violates `invNoSilentApprovalResolution`
  7. Let a truncated-parent legacy decision clear sibling approvals with state 1 but no provenance -> violates `invNoSilentApprovalResolution`
  8. Close a queued approval without closing its pending state -> violates `invPendingApprovalStatesQueued`
  9. Close a seed approval state without decrementing the queue -> violates `invPendingApprovalStatesQueued`
"""
from __future__ import annotations

import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = ROOT / "web/spec/operator_clarity_approvals.ts"
OUT = ROOT / ".tmp/spec-mut"
LOCAL_TLA = ROOT / ".tmp/toolchain/tla-ts/node_modules/.bin/tla"
TLA = os.environ.get("TLA") or (str(LOCAL_TLA) if LOCAL_TLA.exists() else "tla")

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
        "  inAppVisibleCount = inAppVisibleCount + 1;\n}\n\n/** Operator toggles",
        "  // MUTATED: blocked completion dropped silently\n}\n\n/** Operator toggles",
        "invNoSilentLossOnBlockedPush",
    ),
    (
        "operator_comment_silently_clears_approvals",
        "  if (!approvalsRequested || operatorCommentPosted) return;\n  operatorCommentPosted = true;\n}",
        "  if (!approvalsRequested || operatorCommentPosted) return;\n  operatorCommentPosted = true;\n  approvalSeedState = 1; // MUTATED: root comment clears pending gates with valid state\n  approvalSeedSwapState = 1;\n}",
        "invNoSilentApprovalResolution",
    ),
    (
        "substring_item_clears_sibling_approval",
        "export function decideSeedExact(): void {\n  if (!approvalsRequested || approvalSeedState !== 0) return;\n  approvalSeedState = 1;\n  seedDecidedExact = true;",
        "export function decideSeedExact(): void {\n  if (!approvalsRequested || approvalSeedState !== 0) return;\n  approvalSeedState = 1;\n  seedDecidedExact = true;\n  approvalSeedSwapState = 1; // MUTATED: substring match clears sibling with valid state",
        "invNoSilentApprovalResolution",
    ),
    (
        "direct_reply_comment_silently_clears_approvals",
        "  if (!approvalsRequested || directReplyCommentPosted) return;\n  directReplyCommentPosted = true;\n}",
        "  if (!approvalsRequested || directReplyCommentPosted) return;\n  directReplyCommentPosted = true;\n  approvalSeedState = 1; // MUTATED: ambiguous direct reply clears pending gate\n  approvalSeedSwapState = 1;\n}",
        "invNoSilentApprovalResolution",
    ),
    (
        "truncated_parent_legacy_clears_siblings",
        "  if (!approvalsRequested || truncatedParentDecisionPosted) return;\n  truncatedParentDecisionPosted = true;\n}",
        "  if (!approvalsRequested || truncatedParentDecisionPosted) return;\n  truncatedParentDecisionPosted = true;\n  approvalSeedState = 1; // MUTATED: truncated-root legacy decision clears siblings\n  approvalSeedSwapState = 1;\n}",
        "invNoSilentApprovalResolution",
    ),
    (
        "approval_decision_leaves_state_pending",
        "  if (approvalsRequested) {\n    if (approvalSeedState === 0) {\n      approvalSeedState = 1;\n      seedDecidedExact = true;\n    } else if (approvalSeedSwapState === 0) {\n      approvalSeedSwapState = 1;\n      swapDecidedExact = true;\n    }\n  }",
        "  // MUTATED: decision closes queue without closing approval state",
        "invPendingApprovalStatesQueued",
    ),
    (
        "seed_decision_skips_queue_decrement",
        "export function decideSeedExact(): void {\n  if (!approvalsRequested || approvalSeedState !== 0) return;\n  approvalSeedState = 1;\n  seedDecidedExact = true;\n  if (openApprovals > 0) openApprovals = openApprovals - 1;\n  if (approvalsInQueue > 0) approvalsInQueue = approvalsInQueue - 1;\n  if (inAppVisibleCount > 0) inAppVisibleCount = inAppVisibleCount - 1;\n}",
        "export function decideSeedExact(): void {\n  if (!approvalsRequested || approvalSeedState !== 0) return;\n  approvalSeedState = 1;\n  seedDecidedExact = true;\n  // MUTATED: state closes without decrementing queue counters\n}",
        "invPendingApprovalStatesQueued",
    ),
]


def main() -> int:
    base = SPEC.read_text(encoding="utf-8")
    OUT.mkdir(parents=True, exist_ok=True)
    for name, old, new, expected_inv in MUTATIONS:
        if old not in base:
            print(f"FAIL mutation {name}: target snippet not found")
            return 1
        mutated = base.replace(old, new, 1)
        path = OUT / f"{name}-operator_clarity_approvals.ts"
        path.write_text(mutated, encoding="utf-8")
        res = subprocess.run(["timeout", "240", TLA, str(path)], text=True, capture_output=True)
        combined = (res.stdout or "") + "\n" + (res.stderr or "")
        hit = re.search(r"Error: Invariant (\w+) is violated", combined)
        if res.returncode == 0 or not hit or hit.group(1) != expected_inv:
            print(f"FAIL mutation {name}: expected {expected_inv} violation, rc={res.returncode}")
            print(combined[-800:])
            return 1
        print(f"PASS mutation {name}: caught {hit.group(1)}")
    print(f"operator_clarity_approvals mutation harness: {len(MUTATIONS)}/{len(MUTATIONS)} defects caught")
    return 0


if __name__ == "__main__":
    sys.exit(main())
