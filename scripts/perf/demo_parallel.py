#!/usr/bin/env python3
"""Parallel timing demo test.

Serves the committed fixture and verifies, in Chromium, that a live trace with
overlapping parallel tools renders as multi-lane gantt spans (#7200) and that
overlapping downstream agents render as a distributed execution flow with
parallel spans and handoff-gap edges (#7300), and that the real products CI
relay-phases block renders a distributed phase timeline (#7600). Saves desktop
and mobile screenshots under .tmp/demo-parallel/ (override with DEMO_SHOT_DIR).

    make demo-check
    DEMO_SHOT_DIR=.tmp/demo python3 scripts/perf/demo_parallel.py
"""
import json
import os
import pathlib
import sys
import threading

from playwright.sync_api import sync_playwright

import load_server
import measure


def main():
    port = 18792  # measure.parallel_timing_demo targets this fixture port
    server = load_server.serve(port)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    root = pathlib.Path(__file__).resolve().parents[2]
    shot_dir = os.environ.get("DEMO_SHOT_DIR", str(root / ".tmp" / "demo-parallel"))
    os.makedirs(shot_dir, exist_ok=True)
    problems = []
    with sync_playwright() as p:
        launch = {"headless": True}
        chrome = os.environ.get("CHROME", "")
        if chrome:
            launch["executable_path"] = chrome
        browser = p.chromium.launch(**launch)
        problems += measure.parallel_timing_demo(browser)
        problems += measure.phase_timeline_demo(browser)
        for name, viewport in (("desktop", {"width": 1440, "height": 900}),
                               ("mobile", {"width": 390, "height": 844})):
            for kind, tid in (("parallel", 7200), ("lineage", 7300), ("phases", 7600)):
                ctx = browser.new_context(viewport=viewport)
                shot = ctx.new_page()
                shot.goto(f"http://127.0.0.1:{port}/#task-{tid}", wait_until="load")
                shot.wait_for_function("() => document.querySelectorAll('.entry[data-task]').length > 0",
                                       timeout=20000)
                shot.wait_for_timeout(900)
                shot.evaluate("() => { const sc = document.getElementById('feedScroll'); if (sc) sc.scrollTop = 0; }")
                shot.wait_for_timeout(150)
                shot.screenshot(path=str(pathlib.Path(shot_dir) / f"{kind}-{name}.png"))
                ctx.close()
        browser.close()
    server.shutdown()
    print(json.dumps({"demo": "parallel-timing+phase-timeline", "shots": shot_dir,
                      "checks": problems, "ok": not problems}, indent=2))
    if problems:
        for problem in problems:
            print(f"  - {problem}", file=sys.stderr)
        print("PARALLEL DEMO FAILED", file=sys.stderr)
        return 1
    print("PARALLEL DEMO OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
