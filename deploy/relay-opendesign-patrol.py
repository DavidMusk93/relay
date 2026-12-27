#!/usr/bin/env python3
"""Periodic Relay BE/FE metrics & feedback patrol -> @opendesign self-iteration.

Polls GET /v1/metrics over mTLS, evaluates BE Raft/mailbox health, completion
event backlog, open feedback ledger items, and FE telemetry rollups, and
dispatches a deduplicated, bounded self-iteration task to @opendesign.

Usage:
  deploy/relay-opendesign-patrol.py [--dry-run]
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import ssl
import time
import urllib.request
from pathlib import Path

SERVER = os.environ.get("RELAY_SERVER", "https://127.0.0.1:8791/team").rstrip("/")
CA = os.environ.get("RELAY_CA", "/etc/relay/pki/ca.crt")
CERT = os.environ.get("RELAY_CERT", "/etc/relay/pki/ops.crt")
KEY = os.environ.get("RELAY_KEY", "/etc/relay/pki/ops.key")
FROM_AGENT = os.environ.get("RELAY_PATROL_FROM", "ops")
TARGET_AGENT = os.environ.get("RELAY_SELF_ITER_TARGET", "opendesign")
STATE_FILE = Path(os.environ.get("RELAY_OD_PATROL_STATE", ".tmp/opendesign-patrol-seen.json"))
COOLDOWN_SECS = int(os.environ.get("RELAY_OD_PATROL_COOLDOWN_SECS", "21600"))  # 6h


def _ssl_context() -> ssl.SSLContext:
    ctx = ssl.create_default_context(cafile=CA)
    ctx.load_cert_chain(certfile=CERT, keyfile=KEY)
    ctx.check_hostname = False
    return ctx


def _http_json(method: str, path: str, body: dict | None = None) -> dict:
    url = f"{SERVER}{path}"
    data = json.dumps(body).encode("utf-8") if body is not None else None
    headers = {"Content-Type": "application/json"} if data is not None else {}
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    opener = urllib.request.build_opener(
        urllib.request.ProxyHandler({}),
        urllib.request.HTTPSHandler(context=_ssl_context()),
    )
    with opener.open(req, timeout=15) as resp:
        return json.loads(resp.read().decode("utf-8"))


def evaluate_metrics(m: dict) -> list[tuple[str, str]]:
    """Return list of (finding_key, summary) from a /v1/metrics payload."""
    findings: list[tuple[str, str]] = []
    cluster = m.get("cluster") or {}
    mb = m.get("mailbox") or {}
    ops = m.get("ops") or {}
    ev = m.get("completion_events") or {}
    fe = m.get("fe") or {}

    uptime_h = max(1.0, float(cluster.get("uptime_s", 0)) / 3600.0)
    term = int(cluster.get("term", 0))
    if term / uptime_h > 5.0 and term > 20:
        findings.append((
            "raft_term_churn",
            f"Raft leader churn: term={term} over {uptime_h:.1f}h ({term / uptime_h:.1f} elections/h)",
        ))

    state_op = ops.get("state") or {}
    if int(state_op.get("p95_ms", 0)) > 1500 or int(state_op.get("max_ms", 0)) > 15000:
        findings.append((
            "state_latency_high",
            f"/v1/state latency high: p95={state_op.get('p95_ms')}ms max={state_op.get('max_ms')}ms",
        ))

    prop_err = int((ops.get("raft_propose") or {}).get("errors", 0))
    fwd_err = int((ops.get("forward") or {}).get("errors", 0))
    if prop_err > 5 or fwd_err > 20:
        findings.append((
            "raft_rpc_errors",
            f"Raft RPC errors elevated: raft_propose.errors={prop_err}, forward.errors={fwd_err}",
        ))

    body_mb = float(mb.get("message_body_bytes", 0)) / 1e6
    if body_mb > 50.0:
        findings.append((
            "raft_body_bloat",
            f"Raft message_body_bytes={body_mb:.1f} MB across {mb.get('messages_total')} messages",
        ))

    fb_open = int(mb.get("feedback_open", 0))
    if fb_open > 0:
        findings.append((
            "feedback_backlog",
            f"Feedback ledger has {fb_open} open item(s) awaiting triage/closure",
        ))

    unacked = int(ev.get("unacked", 0))
    if unacked > 10:
        findings.append((
            "unacked_completions",
            f"Completion event backlog: {unacked} unacked Raft completion event(s)",
        ))

    fe_err = int(fe.get("notify_errors", 0))
    fe_p95 = int(fe.get("render_p95_ms", 0))
    if fe_err > 0 or fe_p95 > 100:
        findings.append((
            "fe_telemetry_alert",
            f"FE telemetry alert: notify_errors={fe_err}, render_p95_ms={fe_p95}ms",
        ))

    return findings


def load_seen() -> dict[str, float]:
    if not STATE_FILE.exists():
        return {}
    try:
        return json.loads(STATE_FILE.read_text(encoding="utf-8"))
    except Exception:
        return {}


def save_seen(seen: dict[str, float]) -> None:
    STATE_FILE.parent.mkdir(parents=True, exist_ok=True)
    STATE_FILE.write_text(json.dumps(seen, indent=2, sort_keys=True), encoding="utf-8")


def build_task_body(new_findings: list[tuple[str, str]]) -> str:
    lines = [
        f"@{TARGET_AGENT} [relay self-iteration patrol] Actionable BE/FE metrics & feedback findings:",
        "",
    ]
    for key, desc in new_findings:
        lines.append(f"- `{key}`: {desc}")
    lines.extend([
        "",
        "Closed-loop requirements:",
        "1. Search nmem first for prior root causes and killed hypotheses before exploring.",
        "2. Implement one focused fix per commit with unit/model tests (plus tla-ts spec for state machines).",
        "3. Run `make test`, `make web-test`, `make web-build-check`, `make verify-filc`, and `make docs-check`.",
        "4. Deploy via `deploy/deploy.sh` and verify live `/v1/metrics` improvement.",
    ])
    return "\n".join(lines)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--dry-run", action="store_true", help="Evaluate and print without posting to Relay")
    args = ap.parse_args()

    metrics = _http_json("GET", "/v1/metrics")
    findings = evaluate_metrics(metrics)
    now = time.time()
    seen = load_seen()
    fresh: list[tuple[str, str]] = []
    for key, desc in findings:
        sig = hashlib.sha1(key.encode("utf-8")).hexdigest()[:12]
        if now - float(seen.get(sig, 0)) < COOLDOWN_SECS:
            continue
        fresh.append((key, desc))

    if not fresh:
        print(f"patrol: ok ({len(findings)} total findings, 0 new outside cooldown)")
        return 0

    body = build_task_body(fresh)
    if args.dry_run:
        print(body)
        return 0

    resp = _http_json("POST", "/v1/messages", {
        "from": FROM_AGENT,
        "to": [f"@{TARGET_AGENT}"],
        "kind": "task",
        "body": body,
    })
    for key, _ in fresh:
        sig = hashlib.sha1(key.encode("utf-8")).hexdigest()[:12]
        seen[sig] = now
    save_seen(seen)
    print(f"patrol: dispatched self-iteration task #{resp.get('id')} ({len(fresh)} findings)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
