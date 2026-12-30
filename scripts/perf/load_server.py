#!/usr/bin/env python3
"""Synthetic load fixture for the Relay workspace.

Serves the built `web/dist` tree with a state that represents a busy team:
300 messages (the state window), 40 tasks, 12 finished traces, 5 concurrent
live runs and one 200-reply thread. Used by `scripts/perf/measure.py`; never
imported by production code.
"""
import json
import pathlib
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ROOT = pathlib.Path(__file__).resolve().parents[2]
DIST = ROOT / "web" / "dist"
INDEX = DIST / "index.html"
STATIC_TYPES = {".html": "text/html; charset=utf-8", ".css": "text/css; charset=utf-8",
                ".js": "text/javascript; charset=utf-8"}


def trace(task_id, tool):
    lines = [
        f"#{task_id} · 41s · turn 2 · {tool}",
        "+0s runner pi (pi-json) started · silence 600s · cap 3600s",
        "+0s :: session relay-pi-od",
    ]
    for i in range(40):
        lines.append(f"+{i + 1}s -> bash · step {i} of the pipeline")
        lines.append(f"+{i + 1}s <- bash ok 12ms · {i} records processed")
        lines.append(f"+{i + 1}s | line {i} of output")
    lines.append("+41s >> working through the plan; next is the migration step.")
    return "\n".join(lines)


def parallel_trace(tid, secs=20, agent='pi-od', compact=False):
    """A live trace with overlapping parallel tool calls and one open
    fallback span (no matching result yet), so the demo shows gantt lanes."""
    if compact:
        return "\n".join([
            f"#{tid} · {secs}s · turn 2 · parallel tools",
            f"+0s runner pi (pi-json) started · agent {agent}",
            "+1s -> nowledge-mem.memory_search · compact alpha",
            "+1s -> bash · compact suite",
            "+3s <- nowledge-mem.memory_search ok 2s · hit",
            "+5s <- bash ok 4s · 32/32 passed",
        ])
    return "\n".join([
        f"#{tid} · {secs}s · turn 3 · parallel tools",
        f"+0s runner pi (pi-json) started · agent {agent}",
        "+1s -> nowledge-mem.memory_search · query alpha",
        "+1s -> nowledge-mem.memory_search · query beta",
        "+2s -> bash · make test",
        "+4s <- nowledge-mem.memory_search ok 3s · alpha hit",
        "+6s <- nowledge-mem.memory_search ok 5s · beta hit",
        "+8s <- bash ok 6s · 64/64 seeds passed",
        "+9s -> edit · web/src/lib/trace.ts",
        "+10s <- edit ok 1s · 3 files changed",
        "+11s -> bash · long fallback job",
        "+12s >> summarizing parallel spans",
    ])


PHASE_TIMELINE_BLOCK = r'''
{
 "title": "products CI phase wall time",
 "run": "products-c375cfcac8ab-Se2e1e14da02",
 "outer_wall_s": 1304.3,
 "phases": [
  {
   "id": "product-compilation",
   "start_s": 24.2,
   "end_s": 270.7,
   "wall_s": 246.6,
   "exit": 0,
   "parent": null
  },
  {
   "id": "image-inventory",
   "start_s": 24.2,
   "end_s": 24.2,
   "wall_s": 0.0,
   "exit": 0,
   "parent": "product-compilation"
  },
  {
   "id": "tools-verify",
   "start_s": 24.2,
   "end_s": 76.7,
   "wall_s": 52.4,
   "exit": 0,
   "parent": "product-compilation"
  },
  {
   "id": "sdk-verify",
   "start_s": 76.7,
   "end_s": 98.4,
   "wall_s": 21.8,
   "exit": 0,
   "parent": "product-compilation"
  },
  {
   "id": "source-import",
   "start_s": 98.4,
   "end_s": 102.9,
   "wall_s": 4.5,
   "exit": 0,
   "parent": "product-compilation"
  },
  {
   "id": "source-sync",
   "start_s": 102.9,
   "end_s": 119.5,
   "wall_s": 16.6,
   "exit": 0,
   "parent": "product-compilation"
  },
  {
   "id": "source-checks",
   "start_s": 119.5,
   "end_s": 156.7,
   "wall_s": 37.2,
   "exit": 0,
   "parent": "product-compilation"
  },
  {
   "id": "product-build",
   "start_s": 156.8,
   "end_s": 211.6,
   "wall_s": 54.8,
   "exit": 0,
   "parent": "product-compilation"
  },
  {
   "id": "test-build-fringedb",
   "start_s": 211.6,
   "end_s": 238.3,
   "wall_s": 26.7,
   "exit": 0,
   "parent": "product-compilation"
  },
  {
   "id": "test-build-stream-engine",
   "start_s": 238.4,
   "end_s": 270.6,
   "wall_s": 32.2,
   "exit": 0,
   "parent": "product-compilation"
  },
  {
   "id": "ctest-fringedb",
   "start_s": 276.7,
   "end_s": 874.3,
   "wall_s": 597.7,
   "exit": 0,
   "parent": null
  },
  {
   "id": "ctest-stream-engine",
   "start_s": 276.7,
   "end_s": 1194.9,
   "wall_s": 918.2,
   "exit": 0,
   "parent": null
  },
  {
   "id": "abi-fringedb",
   "start_s": 874.3,
   "end_s": 917.8,
   "wall_s": 43.4,
   "exit": 0,
   "parent": null
  },
  {
   "id": "abi-stream-engine",
   "start_s": 1194.9,
   "end_s": 1289.6,
   "wall_s": 94.7,
   "exit": 0,
   "parent": null
  },
  {
   "id": "product-verify",
   "start_s": 1289.6,
   "end_s": 1299.4,
   "wall_s": 9.7,
   "exit": 0,
   "parent": null
  }
 ]
}
'''

def build_state():
    now = int(time.time() * 1000)
    agents = ["pi-od", "pi-go", "agy-dev"]
    messages = []
    for t in range(40):
        tid = 4000 + t
        messages.append({"id": tid, "from": "lead", "to": ["#chatroom"], "kind": "task",
                         "ts": now - 3_600_000 + t * 1000, "reply_to": 0,
                         "body": f"task {t}: review the mailbox change and report evidence"})
        if t < 12 or t == 39:
            agent = agents[t % 3]
            messages.append({"id": 5000 + t * 3, "from": agent, "to": ["#chatroom"], "kind": "progress",
                             "ts": now - 3_500_000 + t * 1000, "reply_to": tid, "body": trace(tid, "bash make test")})
            body = (f"## Result {t}\n\n- checked {t + 3} cases\n- **all passed**\n\n```bash\nmake test\n```")
            if t == 39:
                # A structured report: the loop writes fields, the feed renders
                # them. Status chip, markdown narrative (with a table), typed
                # trace, dispatch notes.
                body = json.dumps({
                    "v": 1,
                    "status": "stopped",
                    "chip": "stopped by operator — partial output",
                    "narrative": ("## Result 39\n\n"
                                  "Summary paragraph checks full-width message flow without right-side gaps or fixed measure columns.\n\n"
                                  "- checked 42 cases\n- **all passed**\n"
                                  "42 tests: 38 passed, 4 failed.\n\n"
                                  "MR tide/velox!255 and https://code.byted.org/tide/velox/-/pipelines/1; "
                                  "changed `scripts/relay_ops.py`.\n\n"
                                  "```bash\nmake test\n```\n\n"
                                  "```diff\n--- a/scripts/relay_ops.py\n+++ b/scripts/relay_ops.py\n"
                                  "@@ -1,2 +1,2 @@\n-x = 1\n+x = 2\n```\n\n"
                                  "| case | result | notes |\n| --- | --- | --- |\n"
                                  "| mailbox model | pass | 4 seeds |\n"
                                  "| mTLS integration | fail | transport |\n\n"
                                  "**VERDICT: FAIL**"),
                    "trace": ["+120s -> bash · make test",
                              "+121s <- bash ok 1.2s · 64/64 seeds passed",
                              "+122s | seed 64 ok",
                              "+123s -> edit · web/index.html",
                              "+124s <- edit ok · 2 files changed"],
                    "notes": ["dispatched @pi-go (depth 1, message #9001)"],
                })
            messages.append({"id": 5000 + t * 3 + 1, "from": agent, "to": ["#chatroom"], "kind": "report",
                             "ts": now - 3_400_000 + t * 1000, "reply_to": tid, "body": body})
    messages.append({"id": 5119, "from": "pi-od", "to": ["#chatroom"], "kind": "msg",
                     "ts": now - 3_300_000, "reply_to": 4039,
                     "body": "follow-up message with additional evidence"})
    root = 5000_000
    messages.append({"id": root, "from": "lead", "to": ["#chatroom"], "kind": "task",
                     "ts": now - 600_000, "reply_to": 0,
                     "body": "long thread: keep iterating until the renderer is smooth"})
    mid = 900_000
    for i in range(200):
        messages.append({"id": mid + i, "from": agents[i % 3], "to": ["#chatroom"],
                         "kind": "report" if i % 25 == 24 else "msg",
                         "ts": now - 590_000 + i * 1000,
                         "reply_to": root if i % 5 == 0 else mid + i - 1,
                         "body": f"## checkpoint {i}\n\n- iteration {i} verified" if i % 25 == 24
                                 else f"note {i}: still iterating on the renderer"})
    live_progress = []
    for i in range(5):
        tid = 7000 + i
        messages.append({"id": tid, "from": "lead", "to": ["#chatroom"], "kind": "task",
                         "ts": now - 60_000 - i * 1000, "reply_to": 0, "body": f"live task {i}"})
        messages.append({"id": 7100 + i, "from": agents[i % 3], "to": ["#chatroom"], "kind": "progress",
                         "ts": now - 50_000, "reply_to": tid, "body": trace(tid, "bash npm run build")})
        live_progress.append({"task_id": tid, "from": agents[i % 3], "ts": now - 50_000,
                              "seq": i + 1, "body": trace(tid, "bash npm run build")})
    # Parallel timing demo: a live run with overlapping tool spans (3 gantt
    # lanes plus a fallback span) and a fan-out lineage whose live children
    # overlap in wall-clock time (2 flow lanes).
    demo_tid = 7200
    demo_trace = parallel_trace(demo_tid, 20, 'pi-od')
    messages.append({"id": demo_tid, "from": "lead", "to": ["#chatroom"], "kind": "task",
                     "ts": now - 45_000, "reply_to": 0, "body": "parallel timing demo"})
    messages.append({"id": demo_tid + 1, "from": "pi-od", "to": ["#chatroom"], "kind": "progress",
                     "ts": now - 44_000, "reply_to": demo_tid, "body": demo_trace})
    live_progress.append({"task_id": demo_tid, "from": "pi-od", "ts": now - 44_000,
                          "seq": 7200, "body": demo_trace})

    lin_root = 7300
    messages.append({"id": lin_root, "from": "lead", "to": ["#chatroom"], "kind": "task",
                     "ts": now - 60_000, "reply_to": 0, "body": "parallel lineage root"})
    for i, (agent, ts_off, dur) in enumerate((("pi-od", 58_000, 12), ("pi-go", 56_000, 9))):
        cid = lin_root + 1 + i
        body = parallel_trace(cid, dur, agent, compact=(dur < 12))
        messages.append({"id": cid, "from": "lead", "to": ["@" + agent], "kind": "task",
                         "ts": now - ts_off, "reply_to": lin_root, "depth": 1,
                         "body": f"parallel child {i}: spans and lanes"})
        messages.append({"id": cid + 10, "from": agent, "to": ["#chatroom"], "kind": "progress",
                         "ts": now - ts_off + 500, "reply_to": cid, "body": body})
        live_progress.append({"task_id": cid, "from": agent, "ts": now - ts_off + 500,
                              "seq": 7300 + i, "body": body})
    # A serial finished downstream node so the lineage renders both live and done cards.
    done_child = lin_root + 3
    done_report = lin_root + 20
    messages.append({"id": done_child, "from": "lead", "to": ["@agy-dev"], "kind": "task",
                     "ts": now - 50_000, "reply_to": lin_root, "depth": 1,
                     "body": "serial follow-up"})
    messages.append({"id": done_report, "from": "agy-dev", "to": ["#chatroom"], "kind": "report",
                     "ts": now - 46_000, "reply_to": done_child,
                     "body": json.dumps({"v": 1, "status": "ok", "narrative": "done",
                                         "trace": ["+0s -> bash · make test", "+4s <- bash ok 4s · ok"]})})
    # Phase timeline demo: the real products CI run block (#118491) with a
    # zero-duration child, two parallel ctest lanes, and nested compilation
    # children, so the distributed phase timeline has a stable browser fixture.
    phase_tid = 7600
    phase_narrative = ("## products CI phase wall time\n\n"
                       "Distributed phase timing for `products-c375cfcac8ab-Se2e1e14da02` "
                       "(outer wall 1304.3 s, two parallel test lanes).\n\n"
                       "```relay-phases\n" + PHASE_TIMELINE_BLOCK + "\n```")
    messages.append({"id": phase_tid, "from": "lead", "to": ["#chatroom"], "kind": "task",
                     "ts": now - 35_000, "reply_to": 0,
                     "body": "products CI phase timing report"})
    messages.append({"id": phase_tid + 1, "from": "e2e", "to": ["#chatroom"], "kind": "report",
                     "ts": now - 34_000, "reply_to": phase_tid,
                     "body": json.dumps({"v": 1, "status": "ok", "narrative": phase_narrative,
                                         "trace": []})})
    probe_id = 7500
    messages.append({"id": probe_id, "from": "lead", "to": ["@pi-od"], "kind": "probe",
                     "ts": now - 40_000, "reply_to": 0, "body": "self-check: report your tool versions"})
    messages.append({"id": probe_id + 1, "from": "pi-od", "to": ["#chatroom"], "kind": "report",
                     "ts": now - 39_000, "reply_to": probe_id,
                     "body": "mr-lint 0.1.0 ok; md-lint ok; no files changed."})
    messages.append({"id": probe_id + 2, "from": "lead", "to": ["@pi-od"], "kind": "task",
                     "ts": now - 38_000, "reply_to": 0, "body": "**Findings**\n\nRendering check."})
    messages.append({"id": probe_id + 3, "from": "pi-od", "to": ["#chatroom"], "kind": "report",
                     "ts": now - 37_000, "reply_to": probe_id + 2, "body": "**Findings**\n\n- one\n- two"})
    messages.append({"id": probe_id + 4, "from": "pi-od", "to": ["#chatroom"], "kind": "report",
                     "ts": now - 36_000, "reply_to": probe_id + 2, "body": "**Findings**\n\n- one\n- two"})
    # A report whose /api/state body is a 4 KiB preview and whose full body is
    # fetched on demand from /api/messages/{thread}.
    cut_root = 8100
    cut_id = 8101
    full_cut_body = json.dumps({"v": 1, "status": "ok",
                                "narrative": "## Full report\n\nFULL_REPORT_MARKER\n\n"
                                             + ("- complete body detail\n" * 20)})
    messages.append({"id": cut_root, "from": "lead", "to": ["#chatroom"], "kind": "task",
                     "ts": now - 15_000, "reply_to": 0, "body": "cut body probe"})
    cut_preview = full_cut_body[:96] + "\u2026"
    messages.append({"id": cut_id, "from": "pi-od", "to": ["#chatroom"], "kind": "report",
                     "ts": now - 14_000, "reply_to": cut_root, "body": cut_preview,
                     "body_cut": True, "body_bytes": len(full_cut_body)})
    # A legacy plain-text report (written before the structured protocol) and a
    # retired agent: both still appear in stored state and must render cleanly.
    messages.append({"id": 6000, "from": "lead", "to": ["#chatroom"], "kind": "task",
                     "ts": now - 20_000, "reply_to": 0, "body": "legacy report task"})
    messages.append({"id": 6001, "from": "pi-od", "to": ["#chatroom"], "kind": "report",
                     "ts": now - 19_000, "reply_to": 6000,
                     "body": "[timed out — partial output]\nLegacy narrative line.\n\n"
                             "--- execution trace (last lines) ---\n"
                             "+10s -> bash · make test\n+11s <- bash ok 1.0s · ok\n\n"
                             "---\ndispatched @pi-go (depth 1, message #9002)"})
    messages.sort(key=lambda m: m["id"])
    return {
        "_full_cut_report": {"id": cut_id, "body": full_cut_body,
                             "body_bytes": len(full_cut_body)},
        "cluster": {"role": "leader", "term": 40, "commit": 900, "node": 1},
        "groups": [{"name": "chatroom", "members": agents},
                   {"name": "byte-devops", "members": ["se", "velox", "fd", "e2e", "flowkit"]}],
        "agents": [
            {"name": "pi-od", "harness": "pi · design-qa", "caps": ["design-qa"], "groups": ["chatroom"], "online": True, "pending": 2, "closed": 0, "slots": 2},
            {"name": "pi-go", "harness": "pi · frontend", "caps": ["frontend"], "groups": ["chatroom"], "online": True, "pending": 2, "closed": 0, "slots": 2},
            {"name": "agy-dev", "harness": "agy · backend", "caps": ["backend"], "groups": ["chatroom"], "online": True, "pending": 1, "closed": 0, "slots": 1},
            {"name": "se", "harness": "traex · stream_engine", "caps": ["stream_engine"], "groups": ["byte-devops"], "online": True, "pending": 0, "closed": 0, "slots": 3},
            {"name": "velox", "harness": "traex · velox", "caps": ["velox"], "groups": ["byte-devops"], "online": True, "pending": 1, "closed": 0, "slots": 3},
            {"name": "fd", "harness": "traex · fd", "caps": ["fd"], "groups": ["byte-devops"], "online": True, "pending": 0, "closed": 0, "slots": 3},
            {"name": "e2e", "harness": "traex · baton-e2e", "caps": ["e2e"], "groups": ["byte-devops"], "online": False, "pending": 0, "closed": 0, "slots": 5},
            {"name": "flowkit", "harness": "traex · harness", "caps": ["harness"], "groups": ["byte-devops"], "online": True, "pending": 0, "closed": 0, "slots": 1},
            {"name": "fringedb", "harness": "traex · old", "caps": ["fd"], "groups": ["byte-devops"], "online": False, "pending": 0, "closed": 1, "slots": 3},
        ],
        "messages": messages[-300:],
        "live_progress": live_progress,
    }


class Handler(BaseHTTPRequestHandler):
    state = build_state()

    def log_message(self, *args):
        pass

    def _json(self, payload):
        body = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        url = self.path.split("?")[0]
        if url == "/":
            url = "/index.html"
        if url != "/api" and not url.startswith("/api/") and not url.startswith("/v1/"):
            rel = url.lstrip("/")
            path = (DIST / rel).resolve()
            if DIST.resolve() in path.parents and path.is_file():
                ctype = STATIC_TYPES.get(path.suffix)
                if ctype:
                    body = path.read_bytes()
                    self.send_response(200)
                    self.send_header("content-type", ctype)
                    self.send_header("content-length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
        if url == "/api/auth/status":
            return self._json({"authenticated": True, "otp_configured": True})
        if url == "/api/state":
            payload = {k: v for k, v in self.state.items() if not k.startswith("_")}
            if "since=" in self.path:
                # Delta poll: metadata + live progress only; existing messages stay client-side.
                payload = {**payload, "delta": True, "messages": []}
            return self._json(payload)
        if url == "/api/metrics":
            return self._json({"mailbox": {"messages_total": 300, "message_body_bytes": 900000,
                                           "active_conns": 9, "feedback_open": 0, "feedback_total": 0}, "ops": {}})
        if url.startswith("/api/messages/"):
            mid = int(url.rsplit("/", 1)[-1])
            single = "single=1" in self.path
            root = mid
            by_id = {m["id"]: m for m in self.state["messages"]}
            if mid in by_id and by_id[mid].get("reply_to"):
                root = by_id[mid]["reply_to"]
            msgs = []
            for m in self.state["messages"]:
                if single:
                    if m["id"] != mid: continue
                elif m["id"] != root and m.get("reply_to") != root:
                    continue
                copy = dict(m)
                full = self.state.get("_full_cut_report")
                if full and m["id"] == full["id"]:
                    copy["body"] = full["body"]
                    copy["body_bytes"] = full["body_bytes"]
                    copy.pop("body_cut", None)
                msgs.append(copy)
            return self._json({"root": root, "has_more": False, "messages": msgs})
        self.send_response(404)
        self.end_headers()

    def do_POST(self):
        self._json({"ok": True, "id": 9999})


def serve(port=18792):
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    return server


if __name__ == "__main__":
    srv = serve()
    print(f"load fixture on http://127.0.0.1:{srv.server_address[1]}/")
    srv.serve_forever()
