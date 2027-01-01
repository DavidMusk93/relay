#!/usr/bin/env python3
"""Heuristic Agent-to-Agent Dialogue Catalyst for Relay.

Enforces the TLA+ `invIdleBudgetOnly` invariant (`web/spec/agent_dialogue.ts`):
only opens an exploratory peer dialogue (`kind="msg"`, `[relay-discuss ...]`)
when `queued_total == 0` and both participating agents have idle capacity.

Usage:
  scripts/relay-dialogue-spark.py [--dry-run] [--topic SLUG] [--agents a,b]
"""
from __future__ import annotations

import argparse
import json
import os
import ssl
import subprocess
import urllib.request
from pathlib import Path
from typing import Any

SERVER = os.environ.get("RELAY_SERVER", "https://127.0.0.1:8791/team").rstrip("/")
CA = os.environ.get("RELAY_CA", "/etc/relay/pki/ca.crt")
CERT = os.environ.get("RELAY_CERT", "/etc/relay/pki/ops.crt")
KEY = os.environ.get("RELAY_KEY", "/etc/relay/pki/ops.key")
FROM_AGENT = os.environ.get("RELAY_DIALOGUE_FROM", "ops")
REPO_ROOT = Path(os.environ.get("RELAY_REPO_ROOT", str(Path(__file__).resolve().parent.parent)))


def _ssl_context() -> ssl.SSLContext:
    ctx = ssl.create_default_context(cafile=CA)
    ctx.load_cert_chain(certfile=CERT, keyfile=KEY)
    ctx.check_hostname = False
    return ctx


def _http_json(method: str, path: str, body: dict[str, Any] | None = None) -> dict[str, Any]:
    url = f"{SERVER}{path}"
    data = json.dumps(body, ensure_ascii=False).encode("utf-8") if body is not None else None
    headers = {"Content-Type": "application/json"} if data is not None else {}
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    opener = urllib.request.build_opener(
        urllib.request.ProxyHandler({}),
        urllib.request.HTTPSHandler(context=_ssl_context()),
    )
    with opener.open(req, timeout=15) as resp:
        return json.loads(resp.read().decode("utf-8"))


def compute_idle_slots(pulse: dict[str, Any]) -> dict[str, int]:
    busy: dict[str, int] = {}
    for lp in pulse.get("live") or []:
        ag = str(lp.get("agent") or "").strip()
        if ag:
            busy[ag] = busy.get(ag, 0) + 1
    idle: dict[str, int] = {}
    for a in pulse.get("agents") or []:
        name = str(a.get("name") or "").strip()
        if not name:
            continue
        slots = int(a.get("slots") or 1)
        pending = int(a.get("pending") or 0)
        idle[name] = max(0, slots - busy.get(name, 0) - pending)
    return idle


def can_spark_dialogue(
    agents: list[str],
    idle_slots: dict[str, int],
    queued_total: int,
) -> tuple[bool, str]:
    """Enforce TLA+ invIdleBudgetOnly: never compete with queued production work."""
    if queued_total > 0:
        return False, f"queued_tasks={queued_total}"
    if len(agents) < 2:
        return False, "need_at_least_2_agents"
    for ag in agents:
        if idle_slots.get(ag, 0) <= 0:
            return False, f"no_idle_slot:{ag}"
    return True, "ok"


def main() -> int:
    ap = argparse.ArgumentParser(description="Spark a bounded heuristic agent-to-agent dialogue when idle")
    ap.add_argument("--dry-run", action="store_true", help="Print planned dialogue without posting")
    ap.add_argument("--topic", default="", help="Optional custom topic slug")
    ap.add_argument("--agents", default="", help="Optional comma-separated agents (e.g. flowkit,opencode)")
    args = ap.parse_args()

    # 1. Sync local SQLite+FTS5 context index first
    ctx_script = REPO_ROOT / "scripts" / "relay-context.mjs"
    subprocess.run(["node", str(ctx_script), "sync"], check=True)
    spark_res = subprocess.run(
        ["node", str(ctx_script), "spark", "--json"],
        check=True,
        text=True,
        capture_output=True,
    )
    spark = json.loads(spark_res.stdout)

    agents = [a.strip().lstrip("@") for a in args.agents.split(",") if a.strip()] if args.agents else list(spark["agents"])
    theme = args.topic.strip() or str(spark.get("theme") or "open-exploration")
    if args.topic or args.agents:
        mentions = " ".join(f"@{a}" for a in agents)
        body = (
            f"{mentions} [relay-discuss topic={theme} turn=1/12 move=propose]\n"
            f"Open-ended peer exploration on `{theme}` (no rigid task required): "
            f"share one non-obvious insight, question, or hypothesis from your domain and build on each other's perspective."
        )
    else:
        body = str(spark["prompt"])

    pulse = _http_json("GET", "/v1/pulse")
    metrics = _http_json("GET", "/v1/metrics")
    queued_total = int((metrics.get("mailbox") or {}).get("queued_total") or 0)
    idle = compute_idle_slots(pulse)
    ok, reason = can_spark_dialogue(agents, idle, queued_total)
    if not ok:
        print(f"relay-dialogue-spark: skipped ({reason})")
        return 0

    if args.dry_run:
        print(f"[DRY_RUN] agents={agents} theme={theme}\n{body}")
        return 0

    resp = _http_json(
        "POST",
        "/v1/messages",
        {
            "from": FROM_AGENT,
            "to": [f"@{a}" for a in agents],
            "kind": "msg",
            "body": body,
            "reply_to": 0,
        },
    )
    print(f"relay-dialogue-spark: posted #{resp.get('id')} -> {agents} (topic={theme})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
