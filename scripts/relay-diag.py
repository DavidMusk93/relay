#!/usr/bin/env python3
"""Compact live diagnostics for Relay (metrics, Todo noise, review ratio, pulse).

Designed to give developers and agents a <30-line high-signal health report
over local mTLS without dumping multi-hundred-kilobyte JSON blobs into context.

Usage:
  scripts/relay-diag.py [--limit 200] [--json]
"""
from __future__ import annotations

import argparse
import collections
import json
import os
import re
import ssl
import urllib.request
from typing import Any

SERVER = os.environ.get("RELAY_SERVER", "https://127.0.0.1:8791/team").rstrip("/")
CA = os.environ.get("RELAY_CA", "/etc/relay/pki/ca.crt")
CERT = os.environ.get("RELAY_CERT", "/etc/relay/pki/agy-dev.crt")
KEY = os.environ.get("RELAY_KEY", "/etc/relay/pki/agy-dev.key")


def _get(path: str) -> dict[str, Any]:
    ctx = ssl.create_default_context(cafile=CA)
    ctx.load_cert_chain(certfile=CERT, keyfile=KEY)
    ctx.check_hostname = False
    opener = urllib.request.build_opener(
        urllib.request.ProxyHandler({}),
        urllib.request.HTTPSHandler(context=ctx),
    )
    with opener.open(f"{SERVER}{path}", timeout=10) as resp:
        return json.loads(resp.read().decode("utf-8"))


def main() -> int:
    ap = argparse.ArgumentParser(description="Compact Relay live diagnostics")
    ap.add_argument("--limit", type=int, default=200)
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args()

    metrics = _get("/v1/metrics")
    state = _get(f"/v1/state?limit={args.limit}")
    pulse = _get("/v1/pulse")

    msgs = state.get("messages") or []
    n = len(msgs)
    kinds = collections.Counter(m.get("kind") for m in msgs)
    sched = [m for m in msgs if "[relay-todo-scheduler" in (m.get("body") or "")]
    sched_ids = collections.Counter()
    for m in sched:
        mm = re.search(r"id=(\d+:\w+)", m.get("body") or "")
        if mm:
            sched_ids[mm.group(1)] += 1
    waits = sum(1 for m in msgs if "[relay-wait settled" in (m.get("body") or ""))
    cuts = sum(1 for m in msgs if m.get("body_cut"))
    reviews = [m for m in msgs if m.get("kind") == "review"]
    todo_conf = sum(1 for m in reviews if "[todo-confirmation review]" in (m.get("body") or ""))
    l1_rev = sum(1 for m in reviews if "L1 fast review" in (m.get("body") or ""))

    mb = metrics.get("mailbox") or {}
    ops = metrics.get("ops") or {}
    fe = metrics.get("fe") or {}
    avg_kb = (mb.get("message_body_bytes", 0) / max(1, mb.get("messages_total", 1))) / 1024.0

    summary = {
        "cluster_role": (metrics.get("cluster") or {}).get("role"),
        "messages_total": mb.get("messages_total", 0),
        "avg_body_kb": round(avg_kb, 1),
        "queued_closed": mb.get("queued_closed", 0),
        "feedback_open": mb.get("feedback_open", 0),
        "state_p95_ms": (ops.get("state") or {}).get("p95_ms", 0),
        "state_max_ms": (ops.get("state") or {}).get("max_ms", 0),
        "forward_p50_ms": (ops.get("forward") or {}).get("p50_ms", 0),
        "forward_errors": (ops.get("forward") or {}).get("errors", 0),
        "fe_state_kb": round(fe.get("state_bytes", 0) / 1024.0, 1),
        "fe_render_p95_ms": fe.get("render_p95_ms", 0),
        "window_msgs": n,
        "kinds": dict(kinds),
        "todo_scheduler_msgs": len(sched),
        "top_sched_todos": sched_ids.most_common(5),
        "relay_wait_settled": waits,
        "body_cut_pct": round((cuts * 100.0 / n) if n else 0.0, 1),
        "reviews_total": len(reviews),
        "reviews_todo_confirm": todo_conf,
        "reviews_l1_fast": l1_rev,
        "live_tasks": len(pulse.get("live") or []),
    }

    if args.json:
        print(json.dumps(summary, ensure_ascii=False, indent=2))
        return 0

    print(
        f"Relay {metrics.get('version')} ({summary['cluster_role']}) | "
        f"msgs={summary['messages_total']} avg={summary['avg_body_kb']}KB | "
        f"queued_closed={summary['queued_closed']} feedback_open={summary['feedback_open']}"
    )
    print(
        f"Latency: state p95={summary['state_p95_ms']}ms max={summary['state_max_ms']}ms | "
        f"forward p50={summary['forward_p50_ms']}ms err={summary['forward_errors']} | "
        f"FE state={summary['fe_state_kb']}KB render_p95={summary['fe_render_p95_ms']}ms"
    )
    print(
        f"Window({n}): kinds={summary['kinds']} body_cut={summary['body_cut_pct']}% "
        f"wait_settled={summary['relay_wait_settled']} live={summary['live_tasks']}"
    )
    print(
        f"Noise: todo_sched={summary['todo_scheduler_msgs']}/{n} top={summary['top_sched_todos']} | "
        f"reviews={summary['reviews_total']} (todo_confirm={summary['reviews_todo_confirm']}, l1_fast={summary['reviews_l1_fast']})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
