#!/usr/bin/env python3
"""Query Relay agent-loop SQLite3 execution audit logs and extract task context.

Usage:
  scripts/relay-audit.py [--db PATH] [--limit 20] [--agent NAME] [--root ID] [--summary]
  scripts/relay-audit.py [--db PATH] --context-root ID
"""
from __future__ import annotations

import argparse
import datetime
import sqlite3
import sys
from pathlib import Path

DEFAULT_DB = "/var/lib/relay-agents/sessions/audit.db"


def fmt_ts(ts_ms: int) -> str:
    return datetime.datetime.fromtimestamp(ts_ms / 1000.0, tz=datetime.timezone.utc).strftime("%Y-%m-%d %H:%M:%S")


def main() -> int:
    ap = argparse.ArgumentParser(description="Inspect Relay agent execution audit SQLite3 database")
    ap.add_argument("--db", default=DEFAULT_DB, help="Path to audit.db")
    ap.add_argument("--limit", type=int, default=20)
    ap.add_argument("--agent", default="")
    ap.add_argument("--root", type=int, default=0)
    ap.add_argument("--status", default="")
    ap.add_argument("--summary", action="store_true", help="Print per-agent execution summary")
    ap.add_argument("--context-root", type=int, default=0, help="Extract chronological context for a root task ID")
    args = ap.parse_args()

    if not Path(args.db).exists():
        print(f"audit db not found: {args.db}", file=sys.stderr)
        return 1

    conn = sqlite3.connect(args.db)
    conn.row_factory = sqlite3.Row

    if args.summary:
        rows = conn.execute(
            """
            SELECT agent,
                   COUNT(*) AS turns,
                   SUM(CASE WHEN status = 'ok' THEN 1 ELSE 0 END) AS ok_turns,
                   ROUND(AVG(duration_ms) / 1000.0, 1) AS avg_s,
                   SUM(tokens_in) AS tok_in,
                   SUM(tokens_out) AS tok_out,
                   ROUND(SUM(cost_usd), 4) AS cost
            FROM executions
            GROUP BY agent
            ORDER BY turns DESC
            """
        ).fetchall()
        print(f"{'AGENT':<14} {'TURNS':>6} {'OK':>6} {'AVG_S':>7} {'TOK_IN':>10} {'TOK_OUT':>10} {'COST':>8}")
        for r in rows:
            print(
                f"{r['agent']:<14} {r['turns']:>6} {r['ok_turns']:>6} {r['avg_s']:>7} "
                f"{r['tok_in']:>10} {r['tok_out']:>10} {r['cost']:>8}"
            )
        return 0

    if args.context_root > 0:
        rows = conn.execute(
            "SELECT * FROM executions WHERE root_id = ? ORDER BY ts_ms ASC, id ASC",
            (args.context_root,),
        ).fetchall()
        if not rows:
            print(f"No audit records found for root #{args.context_root}")
            return 0
        print(f"=== Execution Context for Root #{args.context_root} ({len(rows)} turns) ===")
        for r in rows:
            print(
                f"[{fmt_ts(r['ts_ms'])}] @{r['agent']} task=#{r['task_id']} "
                f"status={r['status']} dur={r['duration_ms']/1000.0:.1f}s "
                f"tok={r['tokens_in']}/{r['tokens_out']}"
            )
            if r["prompt_preview"]:
                print(f"  prompt : {r['prompt_preview'][:180]}")
            if r["outcome_preview"]:
                print(f"  outcome: {r['outcome_preview'][:180]}")
        return 0

    where: list[str] = []
    params: list[object] = []
    if args.agent:
        where.append("agent = ?")
        params.append(args.agent)
    if args.root > 0:
        where.append("root_id = ?")
        params.append(args.root)
    if args.status:
        where.append("status = ?")
        params.append(args.status)

    clause = f"WHERE {' AND '.join(where)}" if where else ""
    params.append(max(1, args.limit))
    rows = conn.execute(
        f"SELECT * FROM executions {clause} ORDER BY ts_ms DESC, id DESC LIMIT ?",
        params,
    ).fetchall()
    for r in rows:
        print(
            f"[{fmt_ts(r['ts_ms'])}] @{r['agent']} root=#{r['root_id']} task=#{r['task_id']} "
            f"{r['status']} {r['duration_ms']/1000.0:.1f}s tok={r['tokens_in']}/{r['tokens_out']} | "
            f"{r['outcome_preview'][:100]}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
