#!/usr/bin/env python3
"""Periodic Relay Todo Idle-Drain Scheduler.

Polls GET /v1/pulse and GET /v1/state?limit=200 over mTLS, evaluates canonical
open Todos via scripts/todo-eval.mjs (web/dist/lib/todo.js), and dispatches
eligible Todos to idle agents so queued/open Todos never sit stranded while
specialists are idle.

Usage:
  deploy/relay-todo-scheduler.py [--dry-run] [--max-per-tick N]
"""
from __future__ import annotations

import argparse
import json
import os
import re
import ssl
import subprocess
import time
import urllib.request
from pathlib import Path
from typing import Any

SERVER = os.environ.get("RELAY_SERVER", "https://127.0.0.1:8791/team").rstrip("/")
CA = os.environ.get("RELAY_CA", "/etc/relay/pki/ca.crt")
CERT = os.environ.get("RELAY_CERT", "/etc/relay/pki/ops.crt")
KEY = os.environ.get("RELAY_KEY", "/etc/relay/pki/ops.key")
FROM_AGENT = os.environ.get("RELAY_TODO_FROM", "ops")
REPO_ROOT = Path(os.environ.get("RELAY_REPO_ROOT", str(Path(__file__).resolve().parent.parent)))
STATE_FILE = Path(os.environ.get("RELAY_TODO_STATE", str(REPO_ROOT / ".tmp" / "todo-scheduler-seen.json")))
MSG_CACHE_FILE = Path(
    os.environ.get("RELAY_TODO_MSG_CACHE", str(REPO_ROOT / ".tmp" / "todo-scheduler-msg-cache.json"))
)
MAX_CACHED_MSGS = int(os.environ.get("RELAY_TODO_MAX_CACHED_MSGS", "500"))
MAX_HYDRATE_FETCHES = int(os.environ.get("RELAY_TODO_MAX_HYDRATE_FETCHES", "80"))
MAX_PARENT_HOPS = int(os.environ.get("RELAY_TODO_MAX_PARENT_HOPS", "6"))
COOLDOWN_SECS = int(os.environ.get("RELAY_TODO_COOLDOWN_SECS", "900"))
MAX_DISPATCHES_PER_TODO = int(os.environ.get("RELAY_TODO_MAX_DISPATCHES", "2"))
MAX_PER_TICK = int(os.environ.get("RELAY_TODO_MAX_PER_TICK", "6"))
STATE_LIMIT = int(os.environ.get("RELAY_TODO_STATE_LIMIT", "200"))

PRIORITY_RANK = {"P0": 0, "P1": 1, "P2": 2}
CATEGORY_RANK = {
    "permission": 0,
    "contract": 1,
    "continuation": 2,
    "e2e": 3,
    "ci_mr": 4,
    "seed_rollout": 5,
    "context_drift": 6,
    "knowledge": 7,
}
SKIP_CATEGORIES = {"review_sla"}
SPILLOVER_CATEGORIES = {"context_drift", "knowledge"}
SINGLE_SHOT_OPEN_CATEGORIES = {"seed_rollout", "continuation", "context_drift", "knowledge"}
GENERALIST_POOL = ("opencode", "flowkit")
RESERVED_AGENTS = {"gpt", "opendesign", "agy-dev", "pi-go", "pi-od"}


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


_DATA_URI_RE = re.compile(r"data:image/[a-zA-Z0-9.+-]+;base64,[A-Za-z0-9+/=\s]{256,}")


def _compact_for_cache(msg: dict[str, Any]) -> dict[str, Any]:
    clean = dict(msg)
    clean["body_cut"] = False
    body = clean.get("body")
    if isinstance(body, str) and "data:image/" in body:
        clean["body"] = _DATA_URI_RE.sub("data:image/stripped;base64,...", body)
    return clean


def _fetch_single_message(mid: int) -> dict[str, Any] | None:
    res = _http_json("GET", f"/v1/messages/{mid}?single=1")
    arr = res.get("messages") or []
    if arr and isinstance(arr[0], dict):
        return arr[0]
    return None


def load_msg_cache(path: Path = MSG_CACHE_FILE) -> dict[str, dict[str, Any]]:
    if not path.exists():
        return {}
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
        if not isinstance(raw, dict):
            return {}
        return {str(k): v for k, v in raw.items() if isinstance(v, dict) and isinstance(v.get("id"), int)}
    except Exception:
        return {}


def save_msg_cache(cache: dict[str, dict[str, Any]], path: Path = MSG_CACHE_FILE, max_entries: int = MAX_CACHED_MSGS) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    items = sorted(cache.items(), key=lambda kv: int(kv[1].get("id") or 0))
    if len(items) > max_entries:
        items = items[-max_entries:]
    trimmed = {k: v for k, v in items}
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(trimmed, ensure_ascii=False), encoding="utf-8")
    tmp.replace(path)


def hydrate_state_messages(
    state: dict[str, Any],
    fetch_single: Any,
    cache: dict[str, dict[str, Any]],
    max_parent_hops: int = MAX_PARENT_HOPS,
    max_fetches: int = MAX_HYDRATE_FETCHES,
) -> tuple[dict[str, Any], dict[str, int]]:
    """Hydrate `body_cut` previews and missing `reply_to` parent chains.

    `/v1/state` truncates long bodies (`body_cut: true`) and trims older roots
    from its payload. `web/src/lib/todo.ts` treats `body_cut: true` as unknown
    and drops threads whose root is missing (`midThreadOrphan`), so the
    scheduler must hydrate full bodies and parent roots just like Relay FE.
    """
    raw_msgs = state.get("messages") or []
    by_id: dict[int, dict[str, Any]] = {}
    for m in raw_msgs:
        if isinstance(m, dict) and isinstance(m.get("id"), int):
            by_id[int(m["id"])] = dict(m)

    stats = {"hydrated_cut": 0, "hydrated_parents": 0, "cache_hits": 0, "fetches": 0, "errors": 0}

    # 1. Hydrate body_cut previews in the canonical state window.
    for mid in sorted(by_id.keys()):
        m = by_id[mid]
        if not m.get("body_cut"):
            continue
        cached = cache.get(str(mid))
        if cached and not cached.get("body_cut") and isinstance(cached.get("body"), str):
            m["body"] = cached["body"]
            m["body_cut"] = False
            stats["hydrated_cut"] += 1
            stats["cache_hits"] += 1
            continue
        if stats["fetches"] >= max_fetches:
            continue
        try:
            full = fetch_single(mid)
            stats["fetches"] += 1
            if isinstance(full, dict) and isinstance(full.get("body"), str):
                clean = _compact_for_cache(full)
                m["body"] = clean["body"]
                m["body_cut"] = False
                cache[str(mid)] = clean
                stats["hydrated_cut"] += 1
        except Exception:
            stats["errors"] += 1

    # 2. Hydrate dangling reply_to parent chains so extractAutoTodos resolves
    #    true thread roots instead of dropping active threads as midThreadOrphan.
    frontier = {
        int(m.get("reply_to") or 0)
        for m in by_id.values()
        if int(m.get("reply_to") or 0) > 0 and int(m.get("reply_to") or 0) not in by_id
    }
    for _ in range(max(0, max_parent_hops)):
        if not frontier:
            break
        nxt: set[int] = set()
        for pid in sorted(frontier):
            if pid in by_id:
                continue
            cached = cache.get(str(pid))
            pm: dict[str, Any] | None = None
            if cached and not cached.get("body_cut"):
                pm = dict(cached)
                stats["cache_hits"] += 1
            elif stats["fetches"] < max_fetches:
                try:
                    full = fetch_single(pid)
                    stats["fetches"] += 1
                    if isinstance(full, dict) and isinstance(full.get("id"), int):
                        pm = _compact_for_cache(full)
                        cache[str(pid)] = dict(pm)
                except Exception:
                    stats["errors"] += 1
            if pm is not None:
                # Messages absent from live /v1/state are never actively running/queued.
                if str(pm.get("state") or "").lower() in ("running", "queued"):
                    pm["state"] = "done"
                pm["body_cut"] = False
                by_id[pid] = pm
                stats["hydrated_parents"] += 1
                prt = int(pm.get("reply_to") or 0)
                if prt > 0 and prt not in by_id:
                    nxt.add(prt)
        frontier = nxt

    hydrated_state = dict(state)
    hydrated_state["messages"] = [by_id[k] for k in sorted(by_id.keys())]
    return hydrated_state, stats


def evaluate_todos(state: dict[str, Any], repo_root: Path = REPO_ROOT) -> list[dict[str, Any]]:
    script = repo_root / "scripts" / "todo-eval.mjs"
    module = repo_root / "web" / "dist" / "lib" / "todo.js"
    payload = json.dumps(
        {
            "messages": state.get("messages") or [],
            "live_progress": state.get("live_progress") or [],
            "window_from": int(state.get("window_from") or 0),
        },
        ensure_ascii=False,
    )
    res = subprocess.run(
        ["node", str(script), str(module)],
        input=payload,
        capture_output=True,
        text=True,
        timeout=15,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"todo-eval failed (rc={res.returncode}): {res.stderr.strip()}")
    parsed = json.loads(res.stdout or "{}")
    if not parsed.get("ok"):
        raise RuntimeError("todo-eval returned ok=false")
    return list(parsed.get("todos") or [])


def compute_idle_slots(pulse: dict[str, Any]) -> dict[str, int]:
    """Compute available idle slots per online agent from GET /v1/pulse."""
    running_by_agent: dict[str, int] = {}
    for entry in pulse.get("live") or []:
        if not isinstance(entry, dict):
            continue
        name = str(entry.get("agent") or entry.get("from") or "").lstrip("@").strip()
        if name:
            running_by_agent[name] = running_by_agent.get(name, 0) + 1

    idle: dict[str, int] = {}
    for ag in pulse.get("agents") or []:
        if not isinstance(ag, dict):
            continue
        name = str(ag.get("name") or "").lstrip("@").strip()
        if not name:
            continue
        slots = max(1, int(ag.get("slots") or 1))
        pending = max(0, int(ag.get("pending") or 0))
        running = running_by_agent.get(name, 0)
        idle[name] = max(0, slots - running - pending)
    return idle


def collect_active_roots(pulse: dict[str, Any], state: dict[str, Any]) -> set[int]:
    """Collect thread root IDs that already have running, claimed, or queued work."""
    active: set[int] = set()
    for entry in pulse.get("live") or []:
        if not isinstance(entry, dict):
            continue
        for key in ("root_id", "rootId", "task_id", "id"):
            val = entry.get(key)
            if isinstance(val, int) and val > 0:
                active.add(val)

    by_id: dict[int, dict[str, Any]] = {}
    msgs = state.get("messages") or []
    for m in msgs:
        if isinstance(m, dict) and isinstance(m.get("id"), int):
            by_id[m["id"]] = m

    def resolve_root(mid: int) -> int:
        cur = mid
        seen_ids: set[int] = set()
        while cur in by_id and cur not in seen_ids:
            seen_ids.add(cur)
            parent = int(by_id[cur].get("reply_to") or 0)
            if parent <= 0 or parent not in by_id:
                return cur
            cur = parent
        return cur

    for m in msgs:
        if not isinstance(m, dict):
            continue
        st = str(m.get("state") or "").lower()
        if st in ("queued", "running", "claimed", "pending"):
            mid = int(m.get("id") or 0)
            if mid > 0:
                active.add(mid)
                active.add(resolve_root(mid))

    # Threads with a parked `relay-wait` in their latest report are actively
    # waiting on an external condition; never re-dispatch while parked.
    latest_by_root: dict[int, dict[str, Any]] = {}
    for m in msgs:
        if not isinstance(m, dict) or not isinstance(m.get("id"), int):
            continue
        if m.get("kind") not in ("report", "msg"):
            continue
        rid = resolve_root(int(m["id"]))
        prev = latest_by_root.get(rid)
        if prev is None or int(m["id"]) > int(prev["id"]):
            latest_by_root[rid] = m
    for rid, m in latest_by_root.items():
        if m.get("kind") != "report":
            continue
        body = str(m.get("body") or "")
        if "```relay-wait" in body or "已重注册 `relay-wait`" in body or "已注册 `relay-wait`" in body:
            active.add(rid)
    return active


def todo_dedup_key(todo: dict[str, Any]) -> str:
    """Key cooldown & dispatch cap by canonical `<rootId>:<category>`, never `@refMsgId`.

    Including `refMsgId` caused every new report to bypass the cooldown and
    create infinite self-feeding dispatch loops.
    """
    return str(todo.get("id") or "").strip()


def _seen_entry(seen: dict[str, Any], dkey: str) -> tuple[float, int]:
    """Return (last_ts, dispatch_count) supporting both legacy float and dict formats."""
    raw = seen.get(dkey)
    if isinstance(raw, dict):
        return float(raw.get("last_ts") or 0.0), int(raw.get("count") or 0)
    if isinstance(raw, (int, float)):
        return float(raw), 1
    # Check legacy `id@ref` entries if caller passed an unmigrated dict directly.
    prefix = f"{dkey}@"
    latest = 0.0
    count = 0
    for k, v in seen.items():
        if k.startswith(prefix):
            ts = float(v.get("last_ts") or 0.0) if isinstance(v, dict) else (float(v) if isinstance(v, (int, float)) else 0.0)
            if ts > latest:
                latest = ts
            count += int(v.get("count") or 1) if isinstance(v, dict) else 1
    return latest, count


def plan_todo_dispatches(
    todos: list[dict[str, Any]],
    idle_slots: dict[str, int],
    active_roots: set[int],
    seen: dict[str, Any],
    now_ts: float,
    cooldown_secs: int = COOLDOWN_SECS,
    max_per_tick: int = MAX_PER_TICK,
    max_dispatches_per_todo: int = MAX_DISPATCHES_PER_TODO,
    skip_reasons: dict[str, int] | None = None,
) -> list[dict[str, Any]]:
    """Select eligible open Todos and assign them to idle agents without oversubscription."""
    virtual_idle = dict(idle_slots)
    dispatched_roots: set[int] = set()
    planned: list[dict[str, Any]] = []

    def note_skip(reason: str) -> None:
        if skip_reasons is not None:
            skip_reasons[reason] = skip_reasons.get(reason, 0) + 1

    def sort_key(t: dict[str, Any]) -> tuple[int, int, int]:
        prio = PRIORITY_RANK.get(str(t.get("priority") or "P2"), 9)
        cat = CATEGORY_RANK.get(str(t.get("category") or ""), 9)
        ts = -int(t.get("ts") or 0)
        return (prio, cat, ts)

    for todo in sorted(todos, key=sort_key):
        if len(planned) >= max_per_tick:
            break
        lifecycle = str(todo.get("lifecycle") or "open").lower()
        # A settled failure (timeout / non-ok report) is still unfinished work:
        # retry it within the same per-todo cap and cooldown instead of leaving
        # it visible in the UI forever while the scheduler skips it.
        if lifecycle not in ("open", "failed"):
            note_skip(f"lifecycle:{lifecycle}")
            continue
        category = str(todo.get("category") or "")
        if category in SKIP_CATEGORIES:
            note_skip(f"skip_category:{category}")
            continue
        # Defense in depth: never re-dispatch a todo that was itself generated from
        # a `[relay-todo-scheduler` task (prevents self-replicating Todo mitosis).
        todo_text = " ".join(
            str(todo.get(k) or "") for k in ("title", "evidence", "suggestedPrompt")
        )
        if "[relay-todo-scheduler" in todo_text:
            note_skip("mitosis_guard")
            continue
        root_id = int(todo.get("rootId") or 0)
        if root_id > 0 and (root_id in active_roots or root_id in dispatched_roots):
            note_skip("active_root")
            continue
        dkey = todo_dedup_key(todo)
        last_ts, count = _seen_entry(seen, dkey)
        if category == "seed_rollout" or (
            lifecycle == "open" and category in SINGLE_SHOT_OPEN_CATEGORIES
        ):
            cat_cap = 1
        else:
            cat_cap = max_dispatches_per_todo
        if cat_cap > 0 and count >= cat_cap:
            note_skip("cap_reached")
            continue
        if last_ts > 0 and (now_ts - last_ts) < cooldown_secs:
            note_skip("cooldown")
            continue

        req_agent = str(todo.get("agent") or "").lstrip("@").strip()
        assigned: str | None = None
        rerouted = False

        if req_agent and virtual_idle.get(req_agent, 0) > 0:
            assigned = req_agent
        elif category in SPILLOVER_CATEGORIES:
            # Spillover only to online generalist peers with free slots; never to
            # SOTA or reserved self-iteration / local test agents.
            candidates = [
                ag for ag in GENERALIST_POOL
                if ag not in RESERVED_AGENTS and virtual_idle.get(ag, 0) > 0
            ]
            if candidates:
                candidates.sort(key=lambda a: (-virtual_idle[a], a))
                assigned = candidates[0]
                rerouted = assigned != req_agent

        if not assigned:
            note_skip(f"no_idle_slot:{req_agent or 'any'}")
            continue

        virtual_idle[assigned] = max(0, virtual_idle.get(assigned, 0) - 1)
        if root_id > 0:
            dispatched_roots.add(root_id)

        prompt = str(todo.get("suggestedPrompt") or "").strip()
        if rerouted and req_agent and prompt.startswith(f"@{req_agent}"):
            prompt = f"@{assigned}" + prompt[len(f"@{req_agent}"):]
        elif not prompt.startswith(f"@{assigned}"):
            prompt = f"@{assigned} {prompt}"

        ref_id = int(todo.get("refMsgId") or root_id or 0)
        tag = f"[relay-todo-scheduler id={todo.get('id')} ref=#{ref_id} priority={todo.get('priority')}]"
        planned.append(
            {
                "todo": todo,
                "dedup_key": dkey,
                "assigned_agent": assigned,
                "rerouted": rerouted,
                "reply_to": ref_id,
                "body": f"{prompt}\n\n{tag}",
            }
        )
    return planned


def load_seen(path: Path = STATE_FILE) -> dict[str, dict[str, Any]]:
    if not path.exists():
        return {}
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        out: dict[str, dict[str, Any]] = {}
        for k, v in data.items():
            base = str(k).split("@", 1)[0]
            if isinstance(v, dict):
                ts = float(v.get("last_ts") or 0.0)
                cnt = int(v.get("count") or 1)
            elif isinstance(v, (int, float)):
                ts = float(v)
                cnt = 1
            else:
                continue
            prev = out.get(base)
            if prev is None:
                out[base] = {"last_ts": ts, "count": cnt}
            else:
                prev["last_ts"] = max(float(prev["last_ts"]), ts)
                prev["count"] = int(prev["count"]) + cnt
        return out
    except Exception:
        return {}


def save_seen(seen: dict[str, dict[str, Any]], path: Path = STATE_FILE) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(seen, indent=2, sort_keys=True), encoding="utf-8")


def harvest_todo_feedback(state: dict[str, Any], repo_root: Path = REPO_ROOT) -> None:
    """Best-effort harvest of settled scheduler dispatch outcomes into .tmp/todo-feedback-dataset.jsonl."""
    script = repo_root / "web" / "auto-ui" / "harvest-todo-feedback.mjs"
    if not script.exists():
        return
    try:
        payload = json.dumps({"messages": state.get("messages") or []}, ensure_ascii=False)
        subprocess.run(
            ["node", str(script)],
            input=payload,
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
    except Exception:
        pass


def main() -> int:
    ap = argparse.ArgumentParser(description="Drain open Relay Todos onto idle agents.")
    ap.add_argument("--dry-run", action="store_true", help="Plan dispatches without posting to Relay")
    ap.add_argument("--max-per-tick", type=int, default=MAX_PER_TICK, help="Max todos dispatched per tick")
    args = ap.parse_args()

    pulse = _http_json("GET", "/v1/pulse")
    state = _http_json("GET", f"/v1/state?limit={STATE_LIMIT}")
    msg_cache = load_msg_cache()
    state, hydrate_stats = hydrate_state_messages(state, _fetch_single_message, msg_cache)
    if hydrate_stats["fetches"] > 0:
        save_msg_cache(msg_cache)
    harvest_todo_feedback(state, REPO_ROOT)
    todos = evaluate_todos(state, REPO_ROOT)
    idle_slots = compute_idle_slots(pulse)
    active_roots = collect_active_roots(pulse, state)

    now_ts = time.time()
    seen = load_seen()
    # Prune entries older than 24h so state stays bounded.
    prune_after = max(COOLDOWN_SECS * 2, 86400)
    seen = {k: v for k, v in seen.items() if (now_ts - float(v.get("last_ts") or 0.0)) < prune_after}

    skip_reasons: dict[str, int] = {}
    plan = plan_todo_dispatches(
        todos=todos,
        idle_slots=idle_slots,
        active_roots=active_roots,
        seen=seen,
        now_ts=now_ts,
        cooldown_secs=COOLDOWN_SECS,
        max_per_tick=max(1, args.max_per_tick),
        skip_reasons=skip_reasons,
    )

    if not plan:
        total_idle = sum(v for k, v in idle_slots.items() if k not in RESERVED_AGENTS)
        why = f", skipped={skip_reasons}" if skip_reasons else ""
        print(f"todo-scheduler: 0 dispatches (open_todos={len(todos)}, worker_idle_slots={total_idle}{why})")
        save_seen(seen)
        return 0

    for item in plan:
        todo = item["todo"]
        agent = item["assigned_agent"]
        if args.dry_run:
            print(
                f"[DRY_RUN] {todo.get('id')} ({todo.get('priority')}/{todo.get('category')}) "
                f"-> @{agent} (reply_to=#{item['reply_to']}, rerouted={item['rerouted']})"
            )
            continue

        payload: dict[str, Any] = {
            "from": FROM_AGENT,
            "to": [f"@{agent}"],
            "kind": "task",
            "body": item["body"],
        }
        if item["reply_to"] > 0:
            payload["reply_to"] = item["reply_to"]
        resp = _http_json("POST", "/v1/messages", payload)
        if resp.get("ok"):
            prev = seen.get(item["dedup_key"])
            prev_cnt = int(prev.get("count") or 0) if isinstance(prev, dict) else 0
            seen[item["dedup_key"]] = {"last_ts": now_ts, "count": prev_cnt + 1}
            print(
                f"todo-scheduler: dispatched #{resp.get('id')} for {todo.get('id')} "
                f"({todo.get('priority')}/{todo.get('category')}) -> @{agent}"
            )
        else:
            print(f"todo-scheduler: dispatch failed for {todo.get('id')} -> @{agent}: {resp}")

    if not args.dry_run:
        save_seen(seen)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
