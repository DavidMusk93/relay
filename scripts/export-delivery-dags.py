#!/usr/bin/env python3
"""Export real skill:rl-feedback-delivery auto-study receipts & DAGs into a
compact JSON snapshot (`delivery-dags.json`) for Relay FE's Mission DAG view.

Scans `<assets_root>/*/auto-study-receipt.json` (plus sibling
`auto-study-dag.json`), keeps the newest receipt per `topic.topic`, joins
DAG topology (`parents`, `supersedes`) with rich SQLite3 record details
(`kind`, `author`, `commit_sha`, `experiment_branch`, `decision`, `go_no_go`,
`next_action`), and preserves exact `score.components`, `findings` (failures &
stuck gates), and SOTA `decision`.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any


SIGNAL_KINDS = {
    "plan",
    "hypothesis",
    "tla_update",
    "design_update",
    "experiment",
    "decision",
    "convergence",
}


def compact_str(val: Any, max_len: int) -> str:
    s = " ".join(str(val or "").split())
    return s if len(s) <= max_len else s[: max_len - 1] + "…"


def load_track(receipt_path: Path) -> dict[str, Any] | None:
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except Exception:
        return None
    topic_meta = receipt.get("topic") or {}
    slug = str(topic_meta.get("topic") or "").strip()
    if not slug:
        return None

    dag_path = receipt_path.parent / "auto-study-dag.json"
    dag_nodes_raw: list[dict[str, Any]] = []
    if dag_path.is_file():
        try:
            dag_nodes_raw = list((json.loads(dag_path.read_text(encoding="utf-8")) or {}).get("nodes") or [])
        except Exception:
            dag_nodes_raw = []

    rec_by_id: dict[int, dict[str, Any]] = {}
    for rec in receipt.get("records") or []:
        try:
            rid = int(rec.get("id"))
        except Exception:
            continue
        rec_by_id[rid] = rec

    topo_by_id: dict[int, dict[str, Any]] = {}
    for dn in dag_nodes_raw:
        try:
            nid = int(dn.get("id"))
        except Exception:
            continue
        topo_by_id[nid] = dn

    all_ids = sorted(set(rec_by_id.keys()) | set(topo_by_id.keys()))
    # Prefer signal decision-evolution nodes; keep the latest 16 so the SVG stays readable.
    signal_ids = [
        nid
        for nid in all_ids
        if str((rec_by_id.get(nid) or topo_by_id.get(nid) or {}).get("kind") or "") in SIGNAL_KINDS
    ]
    chosen_ids = (signal_ids if len(signal_ids) >= 3 else all_ids)[-16:]
    chosen_set = set(chosen_ids)

    nodes: list[dict[str, Any]] = []
    for nid in chosen_ids:
        rec = rec_by_id.get(nid) or {}
        topo = topo_by_id.get(nid) or {}
        kind = str(rec.get("kind") or topo.get("kind") or "context")
        parents = [int(p) for p in (topo.get("parents") or []) if int(p) in chosen_set and int(p) != nid]
        sup = int(topo.get("supersedes") or 0)
        if sup not in chosen_set or sup == nid:
            sup = 0
        go_no_go = str(rec.get("go_no_go") or "").strip()
        decision = compact_str(rec.get("decision") or rec.get("hypothesis") or rec.get("next_action") or kind, 140)
        nodes.append(
            {
                "id": nid,
                "kind": kind,
                "author": str(rec.get("author") or topic_meta.get("owner") or "agent"),
                "recorded_at": str(rec.get("recorded_at") or ""),
                "branch": compact_str(rec.get("experiment_branch") or "", 48),
                "commit_sha": compact_str(rec.get("commit_sha") or "", 12),
                "go_no_go": go_no_go,
                "summary": decision,
                "parents": parents,
                "supersedes": sup,
            }
        )

    score = receipt.get("score") or {}
    components = [
        {
            "id": str(c.get("id") or ""),
            "label": str(c.get("label") or ""),
            "weight": int(c.get("weight") or 0),
            "earned": int(c.get("earned") or 0),
            "deductions": [compact_str(d, 160) for d in (c.get("deductions") or [])[:4]],
        }
        for c in (score.get("components") or [])
    ]

    findings = [
        {
            "id": str(f.get("id") or ""),
            "severity": str(f.get("severity") or "warn"),
            "title": compact_str(f.get("title") or "", 100),
            "detail": compact_str(f.get("detail") or "", 220),
        }
        for f in (receipt.get("findings") or [])[:12]
    ]

    return {
        "topic": slug,
        "title": compact_str(topic_meta.get("title") or slug, 90),
        "status": str(topic_meta.get("status") or "unknown"),
        "owner": str(topic_meta.get("owner") or ""),
        "outcome": str(receipt.get("outcome") or "unknown"),
        "generated_at_unix_ms": int(receipt.get("generated_at_unix_ms") or 0),
        "updated_at": str(topic_meta.get("updated_at") or ""),
        "record_count": int(topic_meta.get("record_count") or len(rec_by_id)),
        "metric_count": int(topic_meta.get("metric_count") or 0),
        "decision": compact_str(topic_meta.get("decision") or "", 420),
        "next_action": compact_str(topic_meta.get("next_action") or "", 300),
        "score": {
            "total": int(score.get("total") or 0),
            "max": int(score.get("max") or 100),
            "grade": str(score.get("grade") or "?"),
            "components": components,
        },
        "findings": findings,
        "recommendations": [compact_str(r, 180) for r in (receipt.get("recommendations") or [])[:6]],
        "nodes": nodes,
        "source": str(receipt_path.parent.name),
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="Export real rl-feedback-delivery auto-study DAGs for Relay FE")
    ap.add_argument("--assets-root", default="/root/Documents/flowkit/docs/reports/assets")
    ap.add_argument("--output", default="-")
    args = ap.parse_args()

    root = Path(args.assets_root)
    by_topic: dict[str, dict[str, Any]] = {}
    if root.is_dir():
        for rp in sorted(root.glob("*/auto-study-receipt.json")):
            tr = load_track(rp)
            if not tr:
                continue
            prev = by_topic.get(tr["topic"])
            if prev is None or tr["generated_at_unix_ms"] >= prev["generated_at_unix_ms"]:
                by_topic[tr["topic"]] = tr

    payload = {
        "schema_version": 1,
        "tracks": sorted(by_topic.values(), key=lambda t: (-t["generated_at_unix_ms"], t["topic"])),
    }
    text = json.dumps(payload, ensure_ascii=False, indent=2) + "\n"
    if args.output == "-":
        print(text, end="")
    else:
        out_p = Path(args.output)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(text, encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
