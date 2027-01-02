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

    def test_skips_active_roots_and_enforces_cooldown_across_new_ref_msgs(self) -> None:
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
            {
                "id": "60:e2e",
                "rootId": 60,
                "refMsgId": 62,
                "category": "e2e",
                "priority": "P1",
                "agent": "gw",
                "suggestedPrompt": "@gw run e2e",
                "lifecycle": "open",
                "ts": 100,
            },
        ]
        idle = {"gw": 4}
        active_roots = {30}
        # 40 and 50 are both inside cooldown (50's newer refMsgId=52 must NOT bypass cooldown);
        # 60 has already hit the max_dispatches_per_todo=2 cap even though cooldown elapsed.
        seen = {
            "40:e2e@41": 900.0,
            "50:e2e@51": 900.0,
            "60:e2e": {"last_ts": 100.0, "count": 2},
        }
        plan = MOD.plan_todo_dispatches(
            todos, idle, active_roots, seen, now_ts=1000.0, cooldown_secs=3600, max_dispatches_per_todo=2
        )
        self.assertEqual(plan, [])

    def test_collect_active_roots_includes_parked_relay_wait(self) -> None:
        pulse = {"live": []}
        state = {
            "messages": [
                {"id": 88078, "kind": "task", "reply_to": 0, "state": "done", "body": "@e2e seed"},
                {
                    "id": 95827,
                    "kind": "report",
                    "reply_to": 88078,
                    "state": "done",
                    "body": "lag draining, 已重注册 `relay-wait`.",
                },
            ]
        }
        active = MOD.collect_active_roots(pulse, state)
        self.assertIn(88078, active)

    def test_rejects_scheduler_originated_todo_mitosis_and_caps_seed_rollout(self) -> None:
        todos = [
            {
                "id": "97572:seed_rollout",
                "rootId": 97572,
                "refMsgId": 97580,
                "category": "seed_rollout",
                "priority": "P1",
                "agent": "e2e",
                "title": "#97572 种子/全量 [relay-todo-scheduler id=96500:seed_rollout]",
                "evidence": "只读复核",
                "suggestedPrompt": "@e2e 跟进 #97572",
                "lifecycle": "open",
                "ts": 100,
            },
            {
                "id": "96500:seed_rollout",
                "rootId": 96500,
                "refMsgId": 96510,
                "category": "seed_rollout",
                "priority": "P1",
                "agent": "e2e",
                "title": "#96500 种子/全量",
                "evidence": "待观测",
                "suggestedPrompt": "@e2e 跟进 #96500",
                "lifecycle": "open",
                "ts": 100,
            },
        ]
        idle = {"e2e": 3}
        # 96500 already dispatched once -> seed_rollout cap=1 blocks second dispatch;
        # 97572 contains [relay-todo-scheduler -> rejected outright.
        seen = {"96500:seed_rollout": {"last_ts": 100.0, "count": 1}}
        plan = MOD.plan_todo_dispatches(todos, idle, set(), seen, now_ts=10000.0)
        self.assertEqual(plan, [])

    def test_retries_failed_todo_within_cap_and_cooldown(self) -> None:
        todos = [
            {
                "id": "88078:e2e",
                "rootId": 88078,
                "refMsgId": 90000,
                "category": "e2e",
                "priority": "P1",
                "agent": "e2e",
                "suggestedPrompt": "@e2e rerun local e2e",
                "lifecycle": "failed",
                "ts": 100,
            }
        ]
        idle = {"e2e": 3}
        plan = MOD.plan_todo_dispatches(todos, idle, set(), {}, now_ts=10000.0)
        self.assertEqual([p["todo"]["id"] for p in plan], ["88078:e2e"])
        # Exhausted attempt cap (2) keeps the failed todo parked.
        seen = {"88078:e2e": {"last_ts": 100.0, "count": 2}}
        self.assertEqual(MOD.plan_todo_dispatches(todos, idle, set(), seen, now_ts=10000.0), [])
        # Cooldown still applies to the first retry.
        seen = {"88078:e2e": {"last_ts": 9500.0, "count": 1}}
        self.assertEqual(MOD.plan_todo_dispatches(todos, idle, set(), seen, now_ts=10000.0), [])

    def test_single_shot_cap_for_open_continuation_and_context_drift_allows_failed_retry(self) -> None:
        open_todos = [
            {
                "id": "107638:continuation",
                "rootId": 107638,
                "refMsgId": 107771,
                "category": "continuation",
                "priority": "P1",
                "agent": "flowkit",
                "suggestedPrompt": "@flowkit continue 107638",
                "lifecycle": "open",
                "ts": 100,
            },
            {
                "id": "103753:context_drift",
                "rootId": 103753,
                "refMsgId": 106023,
                "category": "context_drift",
                "priority": "P1",
                "agent": "opencode",
                "suggestedPrompt": "@opencode check drift 103753",
                "lifecycle": "open",
                "ts": 100,
            },
        ]
        idle = {"flowkit": 3, "opencode": 3}
        seen = {
            "107638:continuation": {"last_ts": 100.0, "count": 1},
            "103753:context_drift": {"last_ts": 100.0, "count": 1},
        }
        # Open continuation/context_drift already dispatched once -> do not spam a 2nd time.
        self.assertEqual(MOD.plan_todo_dispatches(open_todos, idle, set(), seen, now_ts=10000.0), [])

        # If a continuation genuinely failed (timeout/error), allow 1 retry up to cap=2.
        failed_todo = [{**open_todos[0], "lifecycle": "failed"}]
        plan = MOD.plan_todo_dispatches(failed_todo, idle, set(), seen, now_ts=10000.0)
        self.assertEqual([p["todo"]["id"] for p in plan], ["107638:continuation"])

    def test_hydrate_state_messages_fetches_body_cut_and_parent_chains_with_cache(self) -> None:
        store = {
            100: {"id": 100, "kind": "task", "from": "lead", "to": ["@opencode"], "reply_to": 0, "state": "running", "body": "@opencode root task"},
            150: {"id": 150, "kind": "task", "from": "opencode", "to": ["@e2e"], "reply_to": 100, "state": "done", "body": "@e2e child task"},
            200: {"id": 200, "kind": "report", "from": "e2e", "to": ["#byte-devops"], "reply_to": 150, "state": "done", "body": "full body with ```relay-contract\n- [ ] item-a — pending\n```"},
        }
        calls: list[int] = []

        def fake_fetch(mid: int) -> dict | None:
            calls.append(mid)
            return dict(store[mid]) if mid in store else None

        raw_state = {
            "window_from": 100,
            "messages": [
                {"id": 200, "kind": "report", "from": "e2e", "to": ["#byte-devops"], "reply_to": 150, "state": "done", "body": "truncated...", "body_cut": True},
            ],
        }
        cache: dict[str, dict] = {}
        hydrated, stats = MOD.hydrate_state_messages(raw_state, fake_fetch, cache)
        self.assertEqual(calls, [200, 150, 100])
        self.assertEqual(stats["hydrated_cut"], 1)
        self.assertEqual(stats["hydrated_parents"], 2)
        self.assertEqual(stats["fetches"], 3)
        by_id = {m["id"]: m for m in hydrated["messages"]}
        self.assertEqual(sorted(by_id.keys()), [100, 150, 200])
        self.assertFalse(by_id[200]["body_cut"])
        self.assertIn("relay-contract", by_id[200]["body"])
        # Cached parent absent from /v1/state must not resurrect stale running state.
        self.assertEqual(by_id[100]["state"], "done")

        # Second tick uses cache with zero HTTP fetches.
        calls.clear()
        hydrated2, stats2 = MOD.hydrate_state_messages(raw_state, fake_fetch, cache)
        self.assertEqual(calls, [])
        self.assertEqual(stats2["fetches"], 0)
        self.assertEqual(stats2["cache_hits"], 3)
        self.assertEqual([m["id"] for m in hydrated2["messages"]], [100, 150, 200])

    def test_contract_category_ranks_ahead_of_knowledge(self) -> None:
        todos = [
            {
                "id": "100:knowledge",
                "rootId": 100,
                "refMsgId": 101,
                "category": "knowledge",
                "priority": "P0",
                "agent": "flowkit",
                "suggestedPrompt": "@flowkit knowledge",
                "lifecycle": "open",
                "ts": 200,
            },
            {
                "id": "200:contract",
                "rootId": 200,
                "refMsgId": 201,
                "category": "contract",
                "priority": "P0",
                "agent": "opencode",
                "suggestedPrompt": "@opencode close contract",
                "lifecycle": "open",
                "ts": 100,
            },
        ]
        plan = MOD.plan_todo_dispatches(
            todos, {"flowkit": 1, "opencode": 1}, set(), {}, now_ts=1000.0, max_per_tick=1
        )
        self.assertEqual([p["todo"]["id"] for p in plan], ["200:contract"])


if __name__ == "__main__":
    unittest.main()
