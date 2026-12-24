#!/usr/bin/env python3
"""Periodic Relay Harness Error Patrol -> @opencode self-healing dispatcher.

Scans `/var/log/relay-agents/*.log` for recent recurring harness/runtime errors,
deduplicates signatures over a 24h cooldown window, and dispatches a targeted
self-healing task to `@opencode` so harness/policy/flowkit issues are fixed,
tested, committed, and pushed automatically.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import time
from pathlib import Path

LOG_DIR = Path(os.environ.get("RELAY_LOG_DIR", "/var/log/relay-agents"))
STATE_FILE = Path(os.environ.get("RELAY_PATROL_STATE", "/var/lib/relay-agents/patrol-seen.json"))
SERVER = os.environ.get("RELAY_SERVER", "https://cc.guohuasun.com:8791/team")
CA = os.environ.get("RELAY_CA", "/etc/relay-agents/pki/ca.crt")
CERT = os.environ.get("RELAY_CERT", "/etc/relay-agents/pki/flowkit.crt")
KEY = os.environ.get("RELAY_KEY", "/etc/relay-agents/pki/flowkit.key")
FROM_AGENT = os.environ.get("RELAY_PATROL_FROM", "flowkit")
TARGET_AGENT = os.environ.get("RELAY_PATROL_TARGET", "opencode")
LOOKBACK_SECS = int(os.environ.get("RELAY_PATROL_LOOKBACK_SECS", "2400"))  # 40m
COOLDOWN_SECS = int(os.environ.get("RELAY_PATROL_COOLDOWN_SECS", "86400"))  # 24h

PATTERNS = [
    ("unsupported_tool_call", re.compile(r"unsupported call:\s*([A-Za-z0-9_.:-]+)")),
    ("hooks_moved", re.compile(r"project hooks\.json has moved:\s*([^\s]+)")),
    ("mcp_auth_error", re.compile(r"(AuthRequiredError|Transport channel closed)")),
    ("thread_store_conflict", re.compile(r"(thread-store conflict[^\n]*)")),
    ("execution_gate_fail", re.compile(r"(execution gate failed:\s*[^\n|]{1,80})")),
    ("cli_missing_cmd", re.compile(r"([A-Za-z0-9_.-]+:\s*command not found)")),
]

TS_RE = re.compile(r"^\[(\d{9,12})\]\s*(.*)$")


def load_seen() -> dict:
    if not STATE_FILE.exists():
        return {}
    try:
        return json.loads(STATE_FILE.read_text(encoding="utf-8"))
    except Exception:
        return {}


def save_seen(data: dict) -> None:
    STATE_FILE.parent.mkdir(parents=True, exist_ok=True)
    STATE_FILE.write_text(json.dumps(data, indent=2, sort_keys=True), encoding="utf-8")


def scan_logs(now_ts: float) -> dict:
    findings: dict[str, dict] = {}
    if not LOG_DIR.exists():
        return findings
    cutoff = now_ts - LOOKBACK_SECS
    for log_path in sorted(LOG_DIR.glob("*.log")):
        agent = log_path.stem
        try:
            # Read tail (up to last 256 KiB per log)
            size = log_path.stat().st_size
            with log_path.open("rb") as f:
                if size > 262144:
                    f.seek(size - 262144)
                text = f.read().decode("utf-8", errors="replace")
        except Exception:
            continue
        for line in text.splitlines():
            m_ts = TS_RE.match(line)
            if not m_ts:
                continue
            ts = int(m_ts.group(1))
            if ts < cutoff:
                continue
            rest = m_ts.group(2)
            for kind, pat in PATTERNS:
                hit = pat.search(rest)
                if not hit:
                    continue
                detail = hit.group(1).strip()
                sig_raw = f"{kind}:{detail}"
                sig = hashlib.sha1(sig_raw.encode("utf-8")).hexdigest()[:12]
                entry = findings.setdefault(sig, {
                    "kind": kind,
                    "detail": detail,
                    "count": 0,
                    "agents": set(),
                    "sample": rest[:220],
                })
                entry["count"] += 1
                entry["agents"].add(agent)
    return findings


def dispatch_to_opencode(new_items: list[tuple[str, dict]]) -> bool:
    lines = [
        f"@{TARGET_AGENT} 【Harness 定期巡检自愈】过去 {LOOKBACK_SECS // 60} 分钟在 `/var/log/relay-agents/*.log` 检测到以下未处置的执行报错：",
        "",
    ]
    for sig, info in new_items[:8]:
        agents_s = ",".join(sorted(info["agents"]))
        lines.append(f"- `{info['kind']}` (`{sig}`, x{info['count']}, agents: {agents_s}): `{info['detail']}`")
        lines.append(f"  sample: `{info['sample']}`")
    lines.extend([
        "",
        "请按以下闭环处理：",
        "1. 定位根因（检查 `/etc/relay-agents/team-rules.md`、`/etc/relay-agents/harness/*.harness`、`/root/.codex/config.toml` 或 `/root/Documents/flowkit` 脚本/lint/hooks）；",
        "2. 实施最小、可回归验证的修复，运行对应 lint/单测确认通过；",
        "3. 若修改了 `flowkit` 仓库，提交并推送至远端（确保所有 agent `sync_repos` 自动同步）；若修改了 `/etc/relay-agents/` 配置，立即验证所有 agent 可正常读取；",
        "4. 将根因与防回归约束通过 CLI `nmem m add --stdin` 沉淀到 nmem（不要调用不存在的 MCP `mcp__knowledge_mem__*`）。",
    ])
    payload = {
        "from": FROM_AGENT,
        "to": [f"@{TARGET_AGENT}"],
        "kind": "task",
        "body": "\n".join(lines),
    }
    cmd = [
        "curl", "-sk", "--noproxy", "*", "-m", "10",
        "--cacert", CA, "--cert", CERT, "--key", KEY,
        "-H", "Content-Type: application/json",
        "-X", "POST", f"{SERVER.rstrip('/')}/v1/messages",
        "-d", json.dumps(payload, ensure_ascii=False),
    ]
    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode == 0 and '"ok":true' in res.stdout:
        print(f"dispatched patrol task to @{TARGET_AGENT}: {res.stdout.strip()}")
        return True
    print(f"dispatch failed (rc={res.returncode}): {res.stdout} {res.stderr}")
    return False


def main() -> int:
    now_ts = time.time()
    seen = load_seen()
    # Prune expired entries
    seen = {k: v for k, v in seen.items() if isinstance(v, (int, float)) and (now_ts - v) < COOLDOWN_SECS}

    findings = scan_logs(now_ts)
    new_items = [(sig, info) for sig, info in findings.items() if sig not in seen]
    if not new_items:
        print(f"patrol clean: {len(findings)} known/0 new error signatures in last {LOOKBACK_SECS}s")
        save_seen(seen)
        return 0

    if os.environ.get("DRY_RUN") == "1":
        for sig, info in new_items:
            print(f"[DRY_RUN] {sig} {info['kind']} x{info['count']} {info['detail']}")
        return 0

    if dispatch_to_opencode(new_items):
        for sig, _ in new_items:
            seen[sig] = now_ts
        save_seen(seen)
        return 0
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
