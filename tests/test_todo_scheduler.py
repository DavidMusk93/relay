#!/usr/bin/env python3
"""Unit tests for deploy/relay-todo-scheduler.py."""
from __future__ import annotations

import importlib.util
import unittest
from pathlib import Path

MODULE_PATH = Path(__file__).resolve().parent.parent / "deploy" / "relay-todo-scheduler.py"
SPEC = importlib.util.spec_from_file_location("relay_todo_scheduler", MODULE_PATH)
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


class TodoSchedulerTest(unittest.TestCase):
    def test_idle_slots_subtract_running_and_pending(self) -> None:
        pulse = {
            "agents": [
                {"name": "gw", "slots": 3, "pending": 1},
                {"name": "opencode", "slots": 5, "pending": 0},
                {"name": "flowkit", "slots": 2, "pending": 2},
            ],
            "live": [
                {"agent": "gw", "root_id": 100},
                {"agent": "opencode", "root_id": 101},
            ],
        }
        idle = MOD.compute_idle_slots(pulse)
        self.assertEqual(idle["gw"], 1)
        self.assertEqual(idle["opencode"], 4)
        self.assertEqual(idle["flowkit"], 0)

    def test_drains_open_todos_by_priority_and_one_per_root(self) -> None:
        todos = [
            {
                "id": "88080:knowledge",
                "rootId": 88080,
                "refMsgId": 90391,
                "category": "knowledge",
                "priority": "P2",
                "agent": "flowkit",
                "suggestedPrompt": "@flowkit sediment 88080",
                "lifecycle": "open",
                "ts": 100,
            },
            {
                "id": "88080:e2e",
                "rootId": 88080,
                "refMsgId": 90391,
                "category": "e2e",
                "priority": "P1",
                "agent": "gw",
                "suggestedPrompt": "@gw run e2e for 88080",
                "lifecycle": "open",
                "ts": 100,
            },
            {
                "id": "88079:context_drift",
                "rootId": 88079,
                "refMsgId": 89824,
                "category": "context_drift",
                "priority": "P1",
                "agent": "opencode",
                "suggestedPrompt": "@opencode check drift 88079",
                "lifecycle": "open",
                "ts": 90,
            },
            {
                "id": "88077:review_sla",
                "rootId": 88077,
                "refMsgId": 89000,
                "category": "review_sla",
                "priority": "P0",
                "agent": "opencode",
                "suggestedPrompt": "@opencode review sla",
                "lifecycle": "open",
                "ts": 110,
            },
        ]
        idle = {"gw": 3, "opencode": 5, "flowkit": 5}
        plan = MOD.plan_todo_dispatches(todos, idle, set(), {}, now_ts=1000.0, max_per_tick=4)
        ids = [p["todo"]["id"] for p in plan]
        # review_sla skipped; 88080 gets only highest-priority (e2e -> @gw), not knowledge; 88079 -> @opencode
        self.assertEqual(ids, ["88080:e2e", "88079:context_drift"])
        self.assertEqual(plan[0]["assigned_agent"], "gw")
        self.assertEqual(plan[1]["assigned_agent"], "opencode")

    def test_spillover_only_for_generalist_categories_never_domain_or_reserved(self) -> None:
        todos = [
            {
                "id": "10:e2e",
                "rootId": 10,
                "refMsgId": 11,
                "category": "e2e",
                "priority": "P1",
                "agent": "gw",
                "suggestedPrompt": "@gw run e2e",
                "lifecycle": "open",
                "ts": 100,
            },
            {
                "id": "20:context_drift",
                "rootId": 20,
                "refMsgId": 21,
                "category": "context_drift",
                "priority": "P1",
                "agent": "opencode",
                "suggestedPrompt": "@opencode check drift",
                "lifecycle": "open",
                "ts": 90,
            },
        ]
        # gw and opencode are full; flowkit is idle; gpt & opendesign are idle
        idle = {"gw": 0, "opencode": 0, "flowkit": 2, "gpt": 3, "opendesign": 5}
        plan = MOD.plan_todo_dispatches(todos, idle, set(), {}, now_ts=1000.0, max_per_tick=4)
        self.assertEqual(len(plan), 1)
        self.assertEqual(plan[0]["todo"]["id"], "20:context_drift")
        self.assertEqual(plan[0]["assigned_agent"], "flowkit")
        self.assertTrue(plan[0]["rerouted"])
        self.assertTrue(plan[0]["body"].startswith("@flowkit "))

    def test_skips_active_roots_and_respects_cooldown_per_ref_msg(self) -> None:
        todos = [
            {
                "id": "30:e2e",
                "rootId": 30,
                "refMsgId": 31,
                "category": "e2e",
                "priority": "P1",
                "agent": "gw",
                "suggestedPrompt": "@gw run e2e",
                "lifecycle": "open",
                "ts": 100,
            },
            {
                "id": "40:e2e",
                "rootId": 40,
                "refMsgId": 41,
                "category": "e2e",
                "priority": "P1",
                "agent": "gw",
                "suggestedPrompt": "@gw run e2e",
                "lifecycle": "open",
                "ts": 100,
            },
            {
                "id": "50:e2e",
                "rootId": 50,
                "refMsgId": 52,
                "category": "e2e",
                "priority": "P1",
                "agent": "gw",
                "suggestedPrompt": "@gw run e2e",
                "lifecycle": "open",
                "ts": 100,
            },
        ]
        idle = {"gw": 3}
        active_roots = {30}
        seen = {"40:e2e@41": 900.0, "50:e2e@51": 900.0}  # 50 has newer refMsgId=52
        plan = MOD.plan_todo_dispatches(todos, idle, active_roots, seen, now_ts=1000.0, cooldown_secs=3600)
        self.assertEqual([p["todo"]["id"] for p in plan], ["50:e2e"])


if __name__ == "__main__":
    unittest.main()
