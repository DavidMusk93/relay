#!/usr/bin/env python3
"""Measure the workspace under synthetic load and fail if it exceeds budget.

Requires Playwright (python). Runs the committed load fixture, measures a full
re-render and wheel scrolling in Chromium, and compares against
scripts/perf/budget.json. Exits non-zero on regression.

    make perf-check            # 1440x900 and 390x844
    CHROME=/path/to/chrome make perf-check
"""
import json
import os
import pathlib
import statistics
import sys
import threading

from playwright.sync_api import sync_playwright

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import load_server  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parents[2]
BUDGET = json.loads((pathlib.Path(__file__).resolve().parent / "budget.json").read_text())
CHROME = __import__("os").environ.get("CHROME", "")


def measure(browser, name, viewport):
    port = 18792
    ctx = browser.new_context(viewport=viewport)
    page = ctx.new_page()
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.goto(f"http://127.0.0.1:{port}/", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
    first_paint = page.evaluate("() => performance.now()")
    renders = [page.evaluate("() => window.__relay.render()") for _ in range(5)]
    page.evaluate("""() => {
        window.__f = [];
        let last = performance.now();
        const tick = () => {
            const now = performance.now();
            window.__f.push(now - last);
            last = now;
            if (window.__sampling) requestAnimationFrame(tick);
        };
        window.__sampling = true;
        requestAnimationFrame(tick);
    }""")
    page.evaluate("""() => {
        const sc = document.getElementById('feedScroll');
        let y = 0;
        window.__scrolling = setInterval(() => {
            y += 240;
            sc.scrollTop = y;
            if (y > sc.scrollHeight - sc.clientHeight) clearInterval(window.__scrolling);
        }, 40);
    }""")
    page.wait_for_timeout(900)
    frames = page.evaluate("() => { window.__sampling = false; return window.__f.slice(5); }")
    entry_count = page.evaluate("() => document.querySelectorAll('.entry').length")
    nodes = page.evaluate("() => document.getElementsByTagName('*').length")
    ctx.close()
    ordered = sorted(frames)
    return {
        "entries": entry_count,
        "domNodes": nodes,
        "firstPaintMs": round(first_paint, 1),
        "renderMs": [round(x, 1) for x in renders],
        "scrollFrames": len(frames),
        "scrollP50": round(statistics.median(frames), 1) if frames else 0,
        "scrollP95": round(ordered[min(len(ordered) - 1, int(len(ordered) * 0.95))], 1) if frames else 0,
        "errors": errors,
    }


def expand_composer(page):
    """The composer starts collapsed behind #composerMini; expand it before typing."""
    collapsed = page.evaluate("() => { const c = document.querySelector('.composer'); return !!c && !c.classList.contains('expanded'); }")
    if collapsed:
        page.eval_on_selector('#composerMini', 'el => el.click()')
        page.wait_for_timeout(120)


def scope(page, room, members, others):
    """Channel scope: a channel shows its own agents; the rest stay one click
    away. Returns a list of problems instead of raising, so one run reports all.
    """
    problems = []
    # dispatch the click in-page: the system Chromium here is older than the
    # Playwright build and rejects actionability checks on modern APIs.
    page.eval_on_selector(f'button[data-room="{room}"]', "el => el.click()")
    page.wait_for_timeout(200)
    shown = page.eval_on_selector_all(
        "#panelAgents .card:not(.other)", "els => els.map(e => e.querySelector('.who').textContent.trim())")
    hidden = page.eval_on_selector_all(
        "#panelAgents details.others .card.other",
        "els => els.map(e => e.querySelector('.who').textContent.trim())")
    open_by_default = page.eval_on_selector_all(
        "#panelAgents details.others", "els => els.map(e => e.open)")
    if len(shown) != members:
        problems.append(f"{room}: expected {members} member cards, saw {len(shown)}: {shown}")
    if len(hidden) != others:
        problems.append(f"{room}: expected {others} collapsed agents, saw {len(hidden)}")
    if any(open_by_default):
        problems.append(f"{room}: the 'other agents' list must start collapsed")
    return problems


def probe_and_density(page):
    """Probes stay compact, duplicate reports collapse, reports get headings."""
    problems = []
    rows = page.eval_on_selector_all(".entry.probe .probe-row", "els => els.length")
    if rows < 1:
        problems.append("probe entries must render as one compact row")
    full = page.eval_on_selector_all(
        ".entry.probe[data-task='7500'] .body, .entry.probe[data-task='7500'] .run", "els => els.length")
    if full:
        problems.append("a collapsed probe must not render its body or run panel")
    headings = page.eval_on_selector_all(".reply-body h4", "els => els.map(e => e.textContent.trim())")
    if "Findings" not in headings:
        problems.append(f"a bold-only report line must become a heading, saw {headings}")
    dup = page.eval_on_selector_all("[data-toggle]", "els => els.map(e => e.textContent)")
    if not any("1 duplicate" in text for text in dup):
        problems.append(f"identical reports must collapse with a duplicate count, saw {dup}")
    before = page.eval_on_selector_all(".entry.probe", "els => els.length")
    page.eval_on_selector("#probeToggle", "el => el.click()")
    page.wait_for_timeout(250)
    after = page.eval_on_selector_all(".entry.probe", "els => els.length")
    if not (before >= 1 and after == 0):
        problems.append(f"toggling probes off must remove their rows ({before} -> {after})")
    page.eval_on_selector("#probeToggle", "el => el.click()")
    return problems


def anchor_and_rows(page):
    """Expanding a run must not move the line the reader is on, and the trace
    rows must read as one list rather than a stack of boxes."""
    problems = []
    page.evaluate("""() => {
        const sc = document.getElementById('feedScroll');
        sc.style.scrollBehavior = 'auto';
        const cand = [...document.querySelectorAll('.entry[data-task]')].filter(e => e.querySelector('.run-toggle'));
        const target = cand[Math.min(3, cand.length - 1)];
        sc.scrollTop = target.offsetTop - 80;
        window.__anchorTask = target.getAttribute('data-task');
    }""")
    page.wait_for_timeout(300)
    before = page.evaluate("""() => {
        const e = document.querySelector('.entry[data-task="' + window.__anchorTask + '"]');
        return Math.round(e.getBoundingClientRect().top);
    }""")
    page.evaluate("""() => {
        const e = document.querySelector('.entry[data-task="' + window.__anchorTask + '"]');
        e.querySelector('.run-toggle').click();
    }""")
    page.wait_for_timeout(300)
    after = page.evaluate("""() => {
        const e = document.querySelector('.entry[data-task="' + window.__anchorTask + '"]');
        return Math.round(e.getBoundingClientRect().top);
    }""")
    if abs(after - before) > 2:
        problems.append(f"expanding a run moved the anchor by {after - before}px (must stay under 2px)")
    card = page.evaluate("""() => {
        const out = document.querySelector('.run .ev-out, .run .ev-outline pre');
        if (!out) return null;
        const cs = getComputedStyle(out);
        return {bg: cs.backgroundColor, radius: cs.borderTopLeftRadius};
    }""")
    if card and card["bg"] not in ("rgba(0, 0, 0, 0)", "transparent"):
        problems.append(f"trace output rows must not paint a card background ({card['bg']})")
    rows = page.evaluate("""() => {
        const rows = [...document.querySelectorAll('.run .ev-tool .ev-row')].map(e => Math.round(e.getBoundingClientRect().height));
        return rows.slice(0, 12);
    }""")
    if rows and max(rows) > 28:
        problems.append(f"trace call rows must stay compact, saw heights {rows}")
    if not page.eval_on_selector_all(".reply .foot.reply-foot", "els => els.length"):
        problems.append("reply actions must render in the bottom .foot.reply-foot bar")
    return problems


def trace_and_navigation(browser):
    """A tool call is one row carrying its first output line, and navigation is
    explicit: the feed goes to the bottom on a plain load and stays on the
    focused task on a deep link."""
    problems = []
    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    page.goto("http://127.0.0.1:18792/", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
    page.wait_for_timeout(600)
    stats = page.evaluate("""() => {
        const run = document.querySelector('.run');
        const rows = [...run.querySelectorAll('.ev-tool')];
        const sc = document.getElementById('feedScroll');
        return {rows: rows.length, inline: rows.filter(r => r.querySelector('.ev-preview')).length,
                standalone: run.querySelectorAll('.ev-outline').length,
                gap: Math.round(sc.scrollHeight - sc.scrollTop - sc.clientHeight)};
    }""")
    if stats["rows"] and stats["inline"] != stats["rows"]:
        problems.append(f"every tool step must show its output preview below the call ({stats['inline']}/{stats['rows']})")
    if stats["standalone"]:
        problems.append(f"output lines must attach to their tool row, {stats['standalone']} rendered standalone")
    if stats["gap"] > 4:
        problems.append(f"a plain load must sit at the newest task, gap to bottom {stats['gap']}px")
    context.close()

    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    page.goto("http://127.0.0.1:18792/#task-4010", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
    page.wait_for_timeout(700)
    deep = page.evaluate("""() => {
        const bar = document.getElementById('focusBar');
        const entry = document.querySelector('.entry[data-task="4010"]');
        return {focused: !!bar && !bar.hidden, top: entry ? Math.round(entry.getBoundingClientRect().top) : null,
                entries: document.querySelectorAll('.entry').length};
    }""")
    if not deep["focused"]:
        problems.append("a deep link must open in focus mode, not scroll to the bottom")
    # The update navigator adds a compact sticky row above the focused entry.
    if deep["top"] is None or not (0 <= deep["top"] <= 260):
        problems.append(f"the deep-linked task must be on screen, top={deep['top']}")
    context.close()
    return problems


def report_structure(page):
    """A report renders as status chip + narrative + collapsible trace + notes,
    never as raw trace lines inside paragraphs."""
    problems = []
    page.eval_on_selector('button[data-room="#chatroom"]', "el => el.click()")
    page.wait_for_timeout(200)
    details = page.eval_on_selector_all(
        "details.report-trace", "els => els.map(d => ({open: d.open, text: d.querySelector('summary').textContent.trim()}))")
    if not details:
        problems.append("a report with a trace appendix must render a structured trace block")
    elif any(d["open"] for d in details):
        problems.append("the trace appendix must start collapsed")
    elif not details[0]["text"].startswith("execution trace ·"):
        problems.append(f"trace summary must name the block, saw {details[0]['text']!r}")
    hidden_rows = page.eval_on_selector_all(
        "details.report-trace:not([open]) .report-trace-body [data-ev]", "els => els.length")
    if hidden_rows:
        problems.append(f"closed report trace must not render hidden output rows, saw {hidden_rows}")
    # Opening the collapsed trace hydrates its event rows lazily.
    page.eval_on_selector("details.report-trace summary", "el => el.click()")
    page.wait_for_timeout(180)
    opened_rows = page.eval_on_selector_all(
        "details.report-trace[open] .report-trace-body [data-ev]", "els => els.length")
    opened_tools = page.eval_on_selector_all(
        "details.report-trace[open] .report-trace-body .ev-tool", "els => els.length")
    if opened_rows < 2 or opened_tools < 1:
        problems.append(f"opening a report trace must hydrate its event rows, saw rows={opened_rows} tools={opened_tools}")
    chips = page.eval_on_selector_all(".report-status", "els => els.map(e => e.textContent.trim())")
    if not any(c.startswith("stopped by operator") for c in chips):
        problems.append(f"a report status line must render as a chip, saw {chips}")
    leaked = page.eval_on_selector_all(
        ".reply-body p, .body p", "els => els.map(e => e.textContent).filter(t => /^\\+\\d+s /.test(t))")
    if leaked:
        problems.append(f"raw trace lines must not fall through markdown: {leaked[:2]}")
    dispatch_pills = page.eval_on_selector_all(".meta-pill.dispatch-pill", "els => els.map(e => e.textContent)")
    if not any("@pi-go" in n for n in dispatch_pills):
        problems.append(f"dispatch notes after the report must render as a structured pill, saw {dispatch_pills[:3]}")
    typed = page.eval_on_selector_all(".report-trace-body .ev", "els => els.length")
    if typed < 2:
        problems.append(f"the trace appendix must render typed event rows, saw {typed}")
    tools = page.eval_on_selector_all(".report-trace-body .ev-tool", "els => els.length")
    if tools < 1:
        problems.append("trace rows must use the typed tool row, not raw text")
    tables = page.eval_on_selector_all(".md-table table", "els => els.map(t => t.rows.length)")
    if not tables or max(tables) < 3:
        problems.append(f"a markdown pipe table must render as a table, saw {tables}")
    nested = page.eval_on_selector_all(
        "details.report-trace", "els => els.map(d => !!d.closest('.clamp') || !!d.closest('.reply-body'))")
    if any(nested):
        problems.append("the trace block must sit outside the clamped narrative")
    links = page.eval_on_selector_all(".md-link", "els => els.map(a => a.getAttribute('href'))")
    if not any("code.byted.org" in (h or "") for h in links):
        problems.append(f"a URL and an MR reference must become links, saw {links}")
    if len(links) < 2:
        problems.append(f"both the URL and the group/repo!iid reference must link, saw {links}")
    paths = page.eval_on_selector_all("code.path", "els => els.map(e => e.getAttribute('data-copy-path'))")
    if "scripts/relay_ops.py" not in paths:
        problems.append(f"an inline path must be a copyable chip, saw {paths}")
    diff = page.eval_on_selector_all("figure.code.diff .diff-add, figure.code.diff .diff-del", "els => els.length")
    if diff < 2:
        problems.append(f"a diff fence must colour added and removed lines, saw {diff}")
    return problems


def navigation_features(browser):
    """The workspace answers two questions fast: what is new for me, and where
    is that thing I remember. Unread is per task and global across rooms; the
    palette searches every task and jumps to it."""
    problems = []
    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    page.goto("http://127.0.0.1:18792/", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
    page.wait_for_timeout(400)
    base = page.evaluate("() => window.__relay.unread()")
    if base["count"] != 0 or base["title"] != "Relay — signal":
        problems.append(f"a fresh browser must start with no unread, saw {base}")
    if page.eval_on_selector("#unreadPill", "e => e.hidden ? 'hidden' : getComputedStyle(e).display") != "hidden":
        problems.append("unread pill must be hidden (and not painted) when nothing is new")
    # A new agent report arrives on a visible thread.
    page.evaluate("""() => {
        const s = window.__relay.state();
        s.messages.push({id: 9900001, from: 'pi-od', to: ['#chatroom'], kind: 'report',
                         ts: Date.now(), reply_to: 4039, body: 'fresh finding'});
        window.__relay.render();
    }""")
    page.wait_for_timeout(150)
    got = page.evaluate("() => window.__relay.unread()")
    if got["count"] != 1 or got["title"] != "(1) Relay — signal":
        problems.append(f"a new agent report must mark the task unread and the title, saw {got}")
    marked = page.eval_on_selector_all(".entry.unread", "els => els.map(e => e.getAttribute('data-task'))")
    if "4039" not in marked:
        problems.append(f"the unread thread must carry the unread mark, saw {marked}")
    pill = page.eval_on_selector("#unreadPill", "e => ({hidden: e.hidden, text: e.textContent})")
    if pill["hidden"] or pill["text"].strip() != "1 new":
        problems.append(f"the unread pill must count new work, saw {pill}")
    page.eval_on_selector("#unreadPill", "e => e.click()")
    page.wait_for_timeout(250)
    after = page.evaluate("() => window.__relay.unread()")
    if after["count"] != 0 or after["title"] != "Relay — signal":
        problems.append(f"opening the unread task must clear it, saw {after}")
    if not page.eval_on_selector("#unreadPill", "e => e.hidden"):
        problems.append("the unread pill must hide after the task is read")
    # Search palette: Control+K, type, Enter jumps to the task.
    page.keyboard.press("Control+K")
    page.wait_for_timeout(150)
    if not page.eval_on_selector("#palette", "e => e.classList.contains('show')"):
        problems.append("Control+K must open the command palette")
    page.keyboard.type("mTLS integration")
    page.wait_for_timeout(150)
    rows = page.eval_on_selector_all(".palette-row .plabel", "els => els.map(e => e.textContent)")
    if not any("#4039" in r for r in rows):
        problems.append(f"the palette must find a task by its report text, saw {rows[:3]}")
    page.keyboard.press("Enter")
    page.wait_for_timeout(300)
    focused = page.eval_on_selector_all("#focusBar", "els => els.map(e => ({hidden: e.hidden}))")
    title = page.eval_on_selector("#focusTitle", "e => e.textContent")
    if focused and focused[0]["hidden"]:
        problems.append("running a palette task result must open that task")
    if "4039" not in title:
        problems.append(f"the focused task title must name #4039, saw {title!r}")
    if page.eval_on_selector("#palette", "e => e.classList.contains('show')"):
        problems.append("the palette must close after running an item")
    context.close()
    return problems


def board_view(browser):
    """The board answers what the fleet is doing: one column per status, cards
    open the task in the feed."""
    problems = []
    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    page.goto("http://127.0.0.1:18792/", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
    page.wait_for_timeout(300)
    page.eval_on_selector('#viewToggle [data-view="board"]', "e => e.click()")
    page.wait_for_timeout(300)
    cols = page.eval_on_selector_all(".board-col", "els => els.map(c => [c.getAttribute('data-col'), c.querySelectorAll('.board-card').length])")
    if [c[0] for c in cols] != ["running", "review", "open", "done"]:
        problems.append(f"the board must render four status columns, saw {cols}")
    if sum(c[1] for c in cols) == 0:
        problems.append("the board must show task cards")
    if page.eval_on_selector("#feedScroll", "e => e.scrollTop") > 1:
        problems.append("the board must start at the top")
    page.eval_on_selector(".board-card", "e => e.click()")
    page.wait_for_timeout(300)
    if page.eval_on_selector_all(".board", "els => els.length"):
        problems.append("clicking a board card must return to the feed")
    if page.eval_on_selector("#focusBar", "e => e.hidden"):
        problems.append("clicking a board card must focus that task")
    if page.eval_on_selector("#focusTitle", "e => e.textContent").strip() == "Task #0":
        problems.append("the focused task must be named")
    context.close()
    return problems


def mention_scope(browser):
    """In a channel the @ picker offers that channel's agents only: naming an
    agent outside the channel is not an address anyone can make from here."""
    problems = []
    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    page.goto("http://127.0.0.1:18792/", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
    page.wait_for_timeout(300)
    for room, expected in (("#chatroom", ["pi-od", "pi-go", "agy-dev"]),
                           ("#byte-devops", ["se", "velox", "fd", "e2e", "flowkit"])):
        page.eval_on_selector(f'button[data-room="{room}"]', "el => el.click()")
        page.wait_for_timeout(200)
        expand_composer(page)
        page.eval_on_selector("#c-body", "el => { el.value = ''; el.focus(); }")
        page.keyboard.type("@")
        page.wait_for_timeout(150)
        names = page.eval_on_selector_all(".m-opt .nm", "els => els.map(e => e.textContent.trim())")
        got = [n.lstrip("@") for n in names]
        if got != expected:
            problems.append(f"{room}: @ picker must list its members only, saw {got}")
        page.eval_on_selector("#c-body", "el => { el.value = ''; el.blur(); }")
        page.eval_on_selector("#c-body", "el => el.dispatchEvent(new Event('input'))")
        page.wait_for_timeout(100)
    page.eval_on_selector('button[data-room="#byte-devops"]', "el => el.click()")
    page.wait_for_timeout(150)
    page.eval_on_selector("#c-body", "el => { el.value = ''; el.focus(); }")
    page.keyboard.type("@vel")
    page.wait_for_timeout(150)
    filtered = [n.lstrip("@") for n in page.eval_on_selector_all(".m-opt .nm", "els => els.map(e => e.textContent.trim())")]
    if filtered != ["velox"]:
        problems.append(f"typing @vel must filter @ picker to ['velox'], saw {filtered}")
    context.close()
    return problems


def live_regressions(browser):
    """Regressions found on the live page: a retired agent must not inflate a
    channel."""
    problems = []
    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    page.goto("http://127.0.0.1:18792/", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
    page.wait_for_timeout(300)
    page.eval_on_selector('button[data-room="#byte-devops"]', "el => el.click()")
    page.wait_for_timeout(250)
    note = page.eval_on_selector(".scope-note", "e => e.textContent.trim()")
    if note != "5 in #byte-devops":
        problems.append(f"closed agents must not count as channel members, saw {note!r}")
    if page.eval_on_selector_all("#panelAgents .card", "els => els.map(e => e.textContent).filter(t => /closed/.test(t)).length"):
        problems.append("a closed agent must not appear in the roster")
    members = page.eval_on_selector_all("#panelAgents .card:not(.other) .who", "els => els.map(e => e.textContent.trim())")
    if any("fringedb" in m for m in members):
        problems.append(f"closed agent listed as member: {members}")
    header = page.eval_on_selector("#clusterTxt", "e => e.textContent")
    # fixture: e2e is offline, the closed fringedb is not a member -> 4 of 5
    if "4/5" not in header:
        problems.append(f"header must count only open members, saw {header!r}")
    context.close()
    return problems


def send_while_polling(browser):
    """A slow /api/state poll must not disable the composer: sending is
    independent of the poll lock."""
    problems = []
    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    import time as _t
    def slow_state(route):
        _t.sleep(1.2)
        route.continue_()
    page.route("**/api/state*", slow_state)
    posted = []
    page.on("request", lambda r: posted.append(r.url) if r.method == "POST" and r.url.endswith("/api/messages") else None)
    page.goto("http://127.0.0.1:18792/", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
    expand_composer(page)
    page.evaluate("() => { const el = document.getElementById('c-body'); el.value = ''; el.focus(); }")
    page.keyboard.type("poll lock test")
    page.wait_for_timeout(2050)
    disabled = page.eval_on_selector("#c-send", "e => e.disabled")
    if disabled:
        problems.append("the send button must stay enabled while a state poll is in flight")
    page.eval_on_selector("#c-send", "e => e.click()")
    page.wait_for_timeout(800)
    if not posted:
        problems.append("clicking send during a poll must post the message")
    left = page.eval_on_selector("#c-body", "e => e.value")
    if left.strip():
        problems.append(f"the composer must clear after a successful send, saw {left!r}")
    context.close()
    return problems


def mobile_layout_and_features(browser):
    """Mobile (390x844) must have zero horizontal page overflow, working Queue tab,
    working Search button, visible touch reply actions, and top focusBar + visible composer."""
    problems = []
    ctx = browser.new_context(viewport={"width": 390, "height": 844})
    page = ctx.new_page()
    page.goto("http://127.0.0.1:18792/", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
    page.wait_for_timeout(300)

    ov = page.evaluate("""() => ({
        docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        footActs: [...document.querySelectorAll('.entry .foot .act')].slice(0, 8).map(e => {
            const cs = getComputedStyle(e); const r = e.getBoundingClientRect();
            return {op: cs.opacity, vis: cs.visibility, w: r.width, h: r.height};
        }),
        headHeights: [...document.querySelectorAll('.entry .entry-head')].slice(0, 12).map(e => Math.round(e.getBoundingClientRect().height)),
        navCols: document.querySelectorAll('.mobile-nav .m-tab').length,
        searchVis: getComputedStyle(document.getElementById('searchBtnSm')).display !== 'none',
        footOverflow: [...document.querySelectorAll('.entry .foot')].filter(e => e.scrollWidth > e.clientWidth + 1).length,
    })""")
    if ov["docOverflow"] > 1:
        problems.append(f"mobile document overflows horizontally by {ov['docOverflow']}px")
    if not ov["footActs"] or any(a["op"] != "1" or a["vis"] != "visible" or a["w"] <= 0 or a["h"] < 24 for a in ov["footActs"]):
        problems.append(f"mobile message actions must be visible and touch-sized, saw {ov['footActs']}")
    if ov["headHeights"] and max(ov["headHeights"]) > 34:
        problems.append(f"mobile entry metadata must stay on one scrollable row, saw heights {sorted(set(ov['headHeights']))[-3:]}")
    if ov["navCols"] < 3:
        problems.append(f"mobile nav must include Signal/Queue/Agents tabs, saw {ov['navCols']}")
    if not ov["searchVis"]:
        problems.append("mobile top bar must expose #searchBtnSm")

    # Mobile Search opens command palette
    page.click("#searchBtnSm")
    page.wait_for_timeout(120)
    if not page.evaluate("() => document.getElementById('palette').classList.contains('show')"):
        problems.append("mobile #searchBtnSm did not open command palette")
    page.keyboard.press("Escape")
    page.wait_for_timeout(80)

    # Mobile Queue tab displays Mission Queue full-screen and tapping an item opens it in chat
    page.click('.m-tab[data-mtab="queue"]')
    page.wait_for_timeout(150)
    q = page.evaluate("""() => {
        const qr = document.getElementById('queueRail');
        const r = qr.getBoundingClientRect();
        return {disp: getComputedStyle(qr).display, w: Math.round(r.width), h: Math.round(r.height),
                items: qr.querySelectorAll('.qr-item').length};
    }""")
    if q["disp"] == "none" or q["w"] < 300 or q["h"] < 200 or q["items"] == 0:
        problems.append(f"mobile Queue tab failed to show full-screen queue: {q}")
    else:
        page.click('#qrList .qr-item')
        page.wait_for_timeout(200)
        foc = page.evaluate("""() => {
            const bar = document.getElementById('focusBar');
            const comp = document.querySelector('.composer-wrap');
            const sbar = document.getElementById('sessionBar');
            const mini = document.getElementById('composerMini');
            const miniTxt = document.getElementById('composerMiniText');
            const mnav = document.querySelector('.mobile-nav');
            const feed = document.getElementById('feedScroll');
            const br = bar.getBoundingClientRect();
            const cr = comp.getBoundingClientRect();
            const fr = feed.getBoundingClientRect();
            const miniBound = !!(mini && getComputedStyle(mini).display !== 'none' && mini.classList.contains('bound') && miniTxt && /^Continue #\\d+/.test(miniTxt.textContent.trim()));
            return {mtab: document.body.getAttribute('data-mtab'),
                    barHidden: bar.hidden, barTop: Math.round(br.top),
                    compVis: getComputedStyle(comp).display !== 'none' && cr.height > 20,
                    sessionVis: !!(sbar && getComputedStyle(sbar).display !== 'none' && sbar.classList.contains('bound')) || miniBound,
                    miniBound, miniText: miniTxt ? miniTxt.textContent.trim() : '',
                    navHidden: !!(mnav && getComputedStyle(mnav).display === 'none'),
                    feedHeight: Math.round(fr.height),
                    docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth};
        }""")
        if foc["mtab"] != "chat" or foc["barHidden"]:
            problems.append(f"tapping mobile queue item did not open focused task: {foc}")
        if foc["barTop"] > 140:
            problems.append(f"mobile focusBar should sit at top of chat column, saw top={foc['barTop']}")
        if not foc["compVis"]:
            problems.append(f"mobile focused view must keep composer visible: {foc}")
        if not foc["sessionVis"]:
            problems.append(f"mobile focused view must keep persistent #sessionBar visible and bound: {foc}")
        if not foc["navHidden"]:
            problems.append(f"mobile focused view should hide bottom .mobile-nav to reclaim reading space: {foc}")
        if foc["feedHeight"] < 400:
            problems.append(f"mobile focused reading area too small ({foc['feedHeight']}px < 400px): {foc}")
        if foc["docOverflow"] > 1:
            problems.append(f"mobile focused view overflows horizontally by {foc['docOverflow']}px")

    ctx.close()
    # Mobile Agents tab: the roster scrolls with the document (no viewport height
    # lock clipping cards) and every card keeps its online/slot details.
    ctx_ag = browser.new_context(viewport={"width": 390, "height": 844})
    page_ag = ctx_ag.new_page()
    page_ag.goto("http://127.0.0.1:18792/", wait_until="load")
    page_ag.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
    page_ag.wait_for_timeout(200)
    page_ag.eval_on_selector('.m-tab[data-mtab="agents"]', "el => el.click()")
    page_ag.wait_for_timeout(150)
    ag = page_ag.evaluate("""() => {
        const cards = [...document.querySelectorAll('#panelAgents .card')];
        const insp = document.querySelector('.insp');
        const before = window.scrollY;
        window.scrollTo(0, document.documentElement.scrollHeight);
        const scrolled = window.scrollY;
        const last = cards.length ? cards[cards.length - 1].getBoundingClientRect() : null;
        const nav = document.querySelector('.mobile-nav').getBoundingClientRect();
        const head = cards[0] ? cards[0].querySelector('.entry-head').innerText : '';
        window.scrollTo(0, 0);
        return {cards: cards.length, inspOverflow: getComputedStyle(insp).overflowY,
                scrollable: document.documentElement.scrollHeight > innerHeight + 20 && scrolled > before,
                lastVisible: !!last && last.bottom <= nav.top + 1 && last.top >= 0,
                head, docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth};
    }""")
    if ag["cards"] == 0 or ag["inspOverflow"] != "visible" or not ag["scrollable"]:
        problems.append(f"mobile Agents tab must scroll the roster with the document instead of an inner height lock: {ag}")
    if not ag["lastVisible"]:
        problems.append(f"mobile Agents tab must reveal the last agent card above the bottom nav: {ag}")
    if "online" not in ag["head"] or "/" not in ag["head"]:
        problems.append(f"mobile agent cards must keep online/slot details: {ag['head']!r}")
    if ag["docOverflow"] > 1:
        problems.append(f"mobile Agents tab overflows horizontally by {ag['docOverflow']}px")
    ctx_ag.close()
    # Compact Android viewport (360x800) zero horizontal overflow check
    ctx_sm = browser.new_context(viewport={"width": 360, "height": 800})
    page_sm = ctx_sm.new_page()
    page_sm.goto("http://127.0.0.1:18792/", wait_until="load")
    page_sm.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
    page_sm.wait_for_timeout(200)
    ov_sm = page_sm.evaluate("() => document.documentElement.scrollWidth - document.documentElement.clientWidth")
    if ov_sm > 1:
        problems.append(f"compact mobile (360x800) overflows horizontally by {ov_sm}px")
    ctx_sm.close()
    return problems


def parallel_timing_demo(browser):
    """Demo fixture tasks 7200 / 7300 prove parallel tool spans render as
    gantt lanes and overlapping downstream agents render as a distributed
    execution flow, on desktop and without mobile horizontal overflow."""
    problems = []
    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.goto("http://127.0.0.1:18792/#task-7200", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry[data-task]').length > 0", timeout=20000)
    page.wait_for_timeout(700)
    g = page.evaluate("""() => {
        const host = document.querySelector('.entry[data-task="7200"]');
        const gantt = host && host.querySelector('.trace-gantt');
        if (!gantt) return null;
        const bars = [...gantt.querySelectorAll('.tg-bar')].map(b => {
            const r = b.getBoundingClientRect();
            return {lane: Number(b.getAttribute('data-lane')), start: Number(b.getAttribute('data-start')),
                    end: Number(b.getAttribute('data-end')), left: Math.round(r.left), right: Math.round(r.right),
                    cls: b.className};
        });
        const chips = [...host.querySelectorAll('.run-head .chip')].map(c => c.textContent.trim());
        const ranges = [...host.querySelectorAll('.run-body .ev-range')].map(e => e.textContent.trim());
        return {parallel: gantt.classList.contains('parallel'),
                lanes: Number(gantt.getAttribute('data-gantt-lanes')),
                laneRows: gantt.querySelectorAll('.tg-lane').length,
                busy: Number(gantt.getAttribute('data-gantt-busy')),
                meta: gantt.querySelector('.tg-meta') ? gantt.querySelector('.tg-meta').textContent : '',
                bars, chips, ranges, rows: host.querySelectorAll('.run-body .ev-tool').length};
    }""")
    if not g:
        problems.append("parallel demo trace must render a span gantt")
    else:
        if not g["parallel"] or g["lanes"] != 3 or g["laneRows"] != 3:
            problems.append(f"parallel trace must render 3 gantt lanes, saw {g['lanes']} ({g['laneRows']} rows)")
        if g["rows"] != 5:
            problems.append(f"parallel demo trace must keep all 5 tool rows, saw {g['rows']}")
        by_lane = {}
        for bar in g["bars"]:
            by_lane.setdefault(bar["lane"], []).append(bar)
        if sorted(by_lane) != [0, 1, 2]:
            problems.append(f"expected bars on lanes 0/1/2, saw {sorted(by_lane)}")
        else:
            a = next((b for b in by_lane[0] if b["start"] == 1), None)
            b1 = next((b for b in by_lane[1] if b["start"] == 1), None)
            if not a or not b1 or abs(a["left"] - b1["left"]) > 2 or b1["right"] <= a["right"]:
                problems.append(f"overlapping tools must share start x in separate lanes: {a} {b1}")
        fb = [b for b in g["bars"] if "fallback" in b["cls"]]
        if len(fb) != 1 or fb[0]["start"] != 11 or fb[0]["end"] != 20:
            problems.append(f"open tool must render one fallback bar [11s→20s], saw {fb}")
        if not any("3 lanes" in c for c in g["chips"]):
            problems.append(f"run header must show the parallel lane chip, saw {g['chips']}")
        if "overlap 4s" not in g["meta"]:
            problems.append(f"gantt meta must report active-vs-wall overlap (4s), saw {g['meta']!r}")
        if "[1s→4s] · 3s" not in g["ranges"] or not any(r.startswith("~[11s→20s]") for r in g["ranges"]):
            problems.append(f"tool rows must keep span labels and fallback mark, saw {g['ranges']}")
    if errors:
        problems.append(f"parallel demo console errors: {errors[:2]}")
    context.close()

    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.goto("http://127.0.0.1:18792/#task-7300", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry[data-task]').length > 0", timeout=20000)
    page.wait_for_timeout(900)
    lin = page.evaluate("""() => {
        const nav = document.querySelector('.dep-graph[data-dep-graph="7300"]');
        if (!nav) return null;
        const flow = nav.querySelector('.dg-flow');
        const bars = flow ? [...flow.querySelectorAll('.dg-flow-bar')].map(b => {
            const r = b.getBoundingClientRect();
            return {id: b.getAttribute('data-open'), lane: Number(b.getAttribute('data-dg-lane')),
                    left: Math.round(r.left), right: Math.round(r.right)};
        }) : [];
        const cards = [...nav.querySelectorAll('.dg-card')].map(c => ({
            id: c.getAttribute('data-dg-node'), par: c.getAttribute('data-dg-parallel'),
            span: c.querySelector('.dg-span-txt') ? c.querySelector('.dg-span-txt').textContent.trim() : ''}));
        return {lanes: Number(nav.getAttribute('data-lineage-lanes')), flow: !!flow,
                flowLanes: flow ? flow.querySelectorAll('.dg-flow-lane').length : 0,
                meta: flow && flow.querySelector('.dg-flow-meta') ? flow.querySelector('.dg-flow-meta').textContent : '',
                bars, cards, edges: nav.querySelectorAll('.dg-edge').length,
                edgeLbls: [...nav.querySelectorAll('.dg-edge-lbl')].map(t => t.textContent.trim())};
    }""")
    if not lin:
        problems.append("lineage demo must render an Execution Lineage graph")
    else:
        if not lin["flow"] or lin["flowLanes"] < 2 or lin["lanes"] < 2:
            problems.append(f"lineage must render a multi-lane distributed flow, saw {lin['lanes']} lanes / {lin['flowLanes']} rows")
        if "parallel" not in lin["meta"]:
            problems.append(f"lineage flow meta must report parallel overlap, saw {lin['meta']!r}")
        bars = {b["id"]: b for b in lin["bars"]}
        a, b1 = bars.get("7301"), bars.get("7302")
        if not a or not b1 or a["lane"] == b1["lane"] or not (a["left"] < b1["right"] and b1["left"] < a["right"]):
            problems.append(f"live children #7301/#7302 must overlap in separate flow lanes: {a} {b1}")
        cards = {c["id"]: c for c in lin["cards"]}
        for cid, dur in (("7301", "12s"), ("7302", "9s")):
            c = cards.get(cid)
            if not c or c["par"] != "1" or "∥" not in c["span"] or dur not in c["span"]:
                problems.append(f"lineage card #{cid} must show a parallel span of {dur}, saw {c}")
        root_card = cards.get("7300")
        if root_card and root_card["span"]:
            problems.append(f"a node without trace timing must not render a zero-length span, saw {root_card}")
        if lin["edges"] < 2 or not any(lbl.startswith("+") for lbl in lin["edgeLbls"]):
            problems.append(f"lineage edges must show handoff gap labels, saw {lin['edges']} edges {lin['edgeLbls']}")
    if errors:
        problems.append(f"parallel demo console errors: {errors[:2]}")
    context.close()

    # Mobile: gantt and flow stay inside the viewport with no horizontal overflow.
    for tid in (7200, 7300):
        context = browser.new_context(viewport={"width": 390, "height": 844})
        page = context.new_page()
        page.goto(f"http://127.0.0.1:18792/#task-{tid}", wait_until="load")
        page.wait_for_function("() => document.querySelectorAll('.entry[data-task]').length > 0", timeout=20000)
        page.wait_for_timeout(500)
        mob = page.evaluate("""() => {
            const overflow = document.documentElement.scrollWidth - document.documentElement.clientWidth;
            const gantt = document.querySelector('.trace-gantt');
            const flow = document.querySelector('.dg-flow');
            const outside = el => el ? [...el.querySelectorAll('.tg-bar, .dg-flow-bar')].filter(b => {
                const r = b.getBoundingClientRect();
                return r.left < -1 || r.right > window.innerWidth + 1;
            }).length : 0;
            return {overflow, outside: outside(gantt) + outside(flow),
                    ganttScroll: gantt ? gantt.scrollWidth - gantt.clientWidth : 0,
                    flowScroll: flow ? flow.scrollWidth - flow.clientWidth : 0};
        }""")
        if mob["overflow"] > 1 or mob["outside"] > 0 or mob["ganttScroll"] > 1 or mob["flowScroll"] > 1:
            problems.append(f"mobile #{tid}: parallel timing overflows horizontally: {mob}")
        context.close()
    return problems


def phase_timeline_demo(browser):
    """Demo fixture task 7600 proves the relay-phases block renders a
    distributed phase timeline: two overlap lanes, parallel ctests aligned at
    the same x start with the longer stream bar extending past fringedb, the
    real outer/active/overlap meta line, nine nested compilation children
    inside their parent span, a zero-duration tick without mobile overflow,
    hover/focus cards that reveal truncated labels, and lane annotations that
    explain what L1/L2 mean."""
    problems = []
    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.goto("http://127.0.0.1:18792/#task-7600", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry[data-task]').length > 0", timeout=20000)
    page.wait_for_timeout(900)
    d = page.evaluate("""() => {
        const host = document.querySelector('.entry[data-task="7600"]');
        const ph = host && host.querySelector('.phase-timeline');
        if (!ph) return null;
        const bars = [...ph.querySelectorAll('[data-phase-id]')].map(b => {
            const r = b.getBoundingClientRect();
            return {
                id: b.getAttribute('data-phase-id'),
                lane: Number(b.getAttribute('data-phase-lane')),
                start: Number(b.getAttribute('data-phase-start')),
                end: Number(b.getAttribute('data-phase-end')),
                wall: Number(b.getAttribute('data-phase-wall')),
                parent: b.getAttribute('data-phase-parent'),
                exit: Number(b.getAttribute('data-phase-exit')),
                cls: b.className,
                tip: b.getAttribute('data-pt-tip') || '',
                aria: b.getAttribute('aria-label') || '',
                tabindex: b.getAttribute('tabindex') || '',
                left: Math.round(r.left), right: Math.round(r.right), width: Math.round(r.width),
            };
        });
        const meta = ph.querySelector('.pt-meta, .phase-meta');
        const legend = ph.querySelector('.pt-legend');
        const laneLbls = [...ph.querySelectorAll('.pt-lanes .pt-lane-lbl')].map(l => ({
            text: l.textContent.trim(),
            aria: l.getAttribute('aria-label') || '',
            tip: l.getAttribute('data-pt-tip') || '',
        }));
        return {
            lanes: Number(ph.getAttribute('data-phase-lanes')),
            outer: ph.getAttribute('data-phase-outer-wall'),
            active: ph.getAttribute('data-phase-active'),
            overlap: ph.getAttribute('data-phase-overlap'),
            meta: meta ? meta.textContent.trim() : '',
            legend: legend ? legend.textContent.trim() : '',
            laneLbls,
            bars,
        };
    }""")
    if not d:
        problems.append("phase timeline demo must render a .phase-timeline card")
    else:
        if d["lanes"] != 2:
            problems.append(f"phase timeline must render 2 lanes, saw {d['lanes']}")
        if d["outer"] not in ("1304.3", "1304.3s"):
            problems.append(f"phase timeline outer wall must be 1304.3s, saw {d['outer']!r}")
        if d["overlap"] not in ("641.1", "641.0", "641"):
            problems.append(f"phase timeline overlap must be 641.1s, saw {d['overlap']!r}")
        if d["active"] not in ("1910.3", "1910.3s"):
            problems.append(f"phase timeline active must be 1910.3s, saw {d['active']!r}")
        for wanted in ("outer 1304.3s", "2 lanes", "active 1910.3s", "overlap 641.1s"):
            if wanted not in d["meta"]:
                problems.append(f"phase meta must show {wanted!r}, saw {d['meta']!r}")
        if "L1–L2 = concurrent execution lanes" not in d["legend"] or "↳ = nested child phase" not in d["legend"]:
            problems.append(f"phase legend must explain L1/L2 lanes and nested rows, saw {d['legend']!r}")
        lane_aris = [l["aria"] for l in d["laneLbls"]]
        if len(lane_aris) != 2 or any("concurrent execution lane" not in a for a in lane_aris):
            problems.append(f"lane labels must explain concurrent execution lanes, saw {lane_aris!r}")
        if any(not l["tip"] for l in d["laneLbls"]):
            problems.append("lane labels must expose hover/focus annotation payloads")
        bars = {b["id"]: b for b in d["bars"]}
        for need in ("product-compilation", "ctest-fringedb", "ctest-stream-engine",
                     "abi-fringedb", "abi-stream-engine", "product-verify"):
            if need not in bars:
                problems.append(f"missing phase bar {need}")
        a, b = bars.get("ctest-fringedb"), bars.get("ctest-stream-engine")
        if a and b:
            if a["lane"] == b["lane"]:
                problems.append("parallel ctests must use separate lanes")
            if not (abs(a["start"] - 276.7) < 1e-6 and abs(b["start"] - 276.7) < 1e-6):
                problems.append(f"parallel ctests must both start at 276.7s, saw {a['start']} {b['start']}")
            if abs(a["left"] - b["left"]) > 2:
                problems.append(f"parallel ctests must align at the same x start, saw {a['left']} vs {b['left']}")
            if b["right"] <= a["right"]:
                problems.append(f"longer ctest-stream-engine bar must extend past ctest-fringedb, saw {a['right']} vs {b['right']}")
            if "[276.7->1194.9]" not in b["aria"] or "918.2s" not in b["aria"] or "exit 0" not in b["aria"]:
                problems.append(f"phase bar label must carry span/wall/exit, saw {b['aria']!r}")
            if "276.7s → 1194.9s" not in b["tip"] or "918.2s" not in b["tip"]:
                problems.append(f"phase bar hover payload must carry span/wall, saw {b['tip']!r}")
            if b["tabindex"] != "0":
                problems.append(f"phase bar must be keyboard focusable, saw tabindex={b['tabindex']!r}")
        nested = [x for x in d["bars"] if x["parent"] == "product-compilation"]
        if len(nested) != 9:
            problems.append(f"product-compilation must expose 9 nested children, saw {len(nested)}")
        parent = bars.get("product-compilation")
        if parent:
            for child in nested:
                if child["left"] < parent["left"] - 2 or child["right"] > parent["right"] + 2:
                    problems.append(f"nested child {child['id']} must render inside parent x range: {child} vs {parent}")
                    break
                if "parent product-compilation" not in child["aria"]:
                    problems.append(f"nested child {child['id']} label must name its parent, saw {child['aria']!r}")
                    break
        zero = bars.get("image-inventory")
        if not zero or "pt-zero" not in zero["cls"] or zero["width"] < 1:
            problems.append(f"zero-duration phase must keep a visible tick/min width, saw {zero}")

        # Hovering a truncated bar must open the floating phase card with the
        # full id, span, wall, exit, lane meaning and parent, clamped to the
        # viewport; moving away must hide it again.
        page.hover('.entry[data-task="7600"] [data-phase-id="ctest-stream-engine"]')
        page.wait_for_function("() => { const t = document.getElementById('ptTip'); return t && t.classList.contains('show'); }", timeout=5000)
        tip = page.evaluate("""() => {
            const t = document.getElementById('ptTip');
            if (!t) return null;
            const r = t.getBoundingClientRect();
            return {text: t.textContent, left: r.left, top: r.top, right: r.right, bottom: r.bottom,
                    vw: window.innerWidth, vh: window.innerHeight};
        }""")
        if not tip:
            problems.append("hovering a phase bar must render #ptTip")
        else:
            for wanted in ("ctest-stream-engine", "276.7s → 1194.9s", "918.2s", "L2 (lane 2 of 2)",
                           "parent", "none", "Top-level phase in lane L2"):
                if wanted not in tip["text"]:
                    problems.append(f"phase hover card must show {wanted!r}, saw {tip['text']!r}")
            if tip["left"] < -1 or tip["top"] < -1 or tip["right"] > tip["vw"] + 1 or tip["bottom"] > tip["vh"] + 1:
                problems.append(f"phase hover card must stay inside the viewport: {tip}")
        page.mouse.move(5, 5)
        page.wait_for_function("() => { const t = document.getElementById('ptTip'); return !t || !t.classList.contains('show'); }", timeout=5000)

        # The right-edge phase must keep its hover card inside the viewport too.
        page.hover('.entry[data-task="7600"] [data-phase-id="product-verify"]')
        page.wait_for_function("() => { const t = document.getElementById('ptTip'); return t && t.classList.contains('show'); }", timeout=5000)
        edge = page.evaluate("""() => {
            const t = document.getElementById('ptTip');
            const r = t.getBoundingClientRect();
            return {text: t.textContent, left: r.left, top: r.top, right: r.right, bottom: r.bottom,
                    vw: window.innerWidth, vh: window.innerHeight};
        }""")
        if edge["left"] < -1 or edge["top"] < -1 or edge["right"] > edge["vw"] + 1 or edge["bottom"] > edge["vh"] + 1:
            problems.append(f"right-edge phase hover card must stay inside the viewport: {edge}")
        page.mouse.move(5, 5)

        # Truncated child labels and lane labels open the same annotation card.
        page.hover('.entry[data-task="7600"] .pt-child-lbl[aria-label^="↳ test-build-stream-engine"]')
        page.wait_for_function("() => { const t = document.getElementById('ptTip'); return t && t.classList.contains('show'); }", timeout=5000)
        child_tip = page.evaluate("() => document.getElementById('ptTip').textContent")
        for wanted in ("test-build-stream-engine", "238.4s → 270.6s", "32.2s", "product-compilation",
                       "Nested child phase inside product-compilation"):
            if wanted not in child_tip:
                problems.append(f"child label hover card must show {wanted!r}, saw {child_tip!r}")
        page.hover('.entry[data-task="7600"] .pt-lanes .pt-lane-lbl[aria-label^="L1 ·"]')
        page.wait_for_function("() => { const t = document.getElementById('ptTip'); return t && t.classList.contains('show'); }", timeout=5000)
        lane_tip = page.evaluate("() => document.getElementById('ptTip').textContent")
        if "Concurrent execution lane 1 of 2" not in lane_tip:
            problems.append(f"lane label hover card must explain L1, saw {lane_tip!r}")
        page.mouse.move(5, 5)

        # Keyboard focus must open the same card.
        page.focus('.entry[data-task="7600"] [data-phase-id="ctest-fringedb"]')
        page.wait_for_function("() => { const t = document.getElementById('ptTip'); return t && t.classList.contains('show'); }", timeout=5000)
        focus_tip = page.evaluate("() => document.getElementById('ptTip').textContent")
        if "ctest-fringedb" not in focus_tip or "276.7s → 874.3s" not in focus_tip:
            problems.append(f"keyboard focus must open the phase card, saw {focus_tip!r}")
        page.evaluate("() => document.activeElement && document.activeElement.blur && document.activeElement.blur()")
    if errors:
        problems.append(f"phase timeline demo console errors: {errors[:2]}")
    context.close()

    # Mobile: the phase timeline stays inside the viewport without overflow.
    context = browser.new_context(viewport={"width": 390, "height": 844})
    page = context.new_page()
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.goto("http://127.0.0.1:18792/#task-7600", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry[data-task]').length > 0", timeout=20000)
    page.wait_for_timeout(700)
    mob = page.evaluate("""() => {
        const overflow = document.documentElement.scrollWidth - document.documentElement.clientWidth;
        const ph = document.querySelector('.entry[data-task="7600"] .phase-timeline');
        if (!ph) return {missing: true};
        const bars = [...ph.querySelectorAll('[data-phase-id]')].map(b => b.getBoundingClientRect());
        const outside = bars.filter(r => r.left < -1 || r.right > window.innerWidth + 1).length;
        const r = ph.getBoundingClientRect();
        return {overflow, phLeft: Math.round(r.left), phRight: Math.round(r.right),
                vw: window.innerWidth, phScroll: ph.scrollWidth - ph.clientWidth, outside};
    }""")
    if mob.get("missing"):
        problems.append("mobile phase timeline must render")
    else:
        if mob["overflow"] > 1 or mob["outside"] > 0 or mob["phScroll"] > 1:
            problems.append(f"mobile phase timeline overflows horizontally: {mob}")
        if mob["phRight"] > mob["vw"] + 1 or mob["phLeft"] < -1:
            problems.append(f"mobile phase timeline must stay inside the viewport: {mob}")
    mob_legend = page.evaluate("""() => {
        const l = document.querySelector('.entry[data-task="7600"] .pt-legend');
        return l ? l.textContent.trim() : '';
    }""")
    if "L1–L2 = concurrent execution lanes" not in mob_legend:
        problems.append(f"mobile phase legend must explain lanes, saw {mob_legend!r}")
    page.focus('.entry[data-task="7600"] [data-phase-id="ctest-stream-engine"]')
    page.wait_for_function("() => { const t = document.getElementById('ptTip'); return t && t.classList.contains('show'); }", timeout=5000)
    mob_tip = page.evaluate("""() => {
        const t = document.getElementById('ptTip');
        const r = t.getBoundingClientRect();
        return {text: t.textContent, left: r.left, top: r.top, right: r.right, bottom: r.bottom,
                vw: window.innerWidth, vh: window.innerHeight,
                overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth};
    }""")
    if mob_tip["left"] < -1 or mob_tip["top"] < -1 or mob_tip["right"] > mob_tip["vw"] + 1 or mob_tip["bottom"] > mob_tip["vh"] + 1:
        problems.append(f"mobile phase card must stay inside the viewport: {mob_tip}")
    if mob_tip["overflow"] > 1:
        problems.append(f"mobile phase card must not widen the page: {mob_tip}")
    if "ctest-stream-engine" not in mob_tip["text"]:
        problems.append(f"mobile phase card must show the full phase id, saw {mob_tip['text']!r}")
    if errors:
        problems.append(f"phase timeline mobile console errors: {errors[:2]}")
    context.close()
    return problems


def update_nav_charts_and_cut_body(browser):
    """Focus view has a prev/next update chart; reports chart test counts;
    status tables offer a chart; cut previews expand full bodies on demand."""
    problems = []
    for label, viewport in (("desktop", {"width": 1440, "height": 900}),
                            ("mobile", {"width": 390, "height": 844})):
        context = browser.new_context(viewport=viewport)
        page = context.new_page()
        page.goto("http://127.0.0.1:18792/#task-4039", wait_until="load")
        page.wait_for_function("() => document.querySelectorAll('.entry[data-task]').length > 0", timeout=20000)
        page.wait_for_timeout(500)
        expand_composer(page)
        page.wait_for_timeout(150)
        info = page.evaluate("""() => {
            const nav = document.getElementById('navHist');
            const sbar = document.getElementById('sessionBar');
            const chart = document.querySelector('.report-chart .rc-card');
            const card = chart ? chart.getBoundingClientRect() : null;
            return {
                focusHidden: document.getElementById('focusBar').hidden,
                navPrev: !!(nav && document.getElementById('navPrevBtn')),
                navNext: !!(nav && document.getElementById('navNextBtn')),
                sessionBound: !!(sbar && sbar.classList.contains('bound') && getComputedStyle(sbar).display !== 'none'),
                chart: !!chart,
                chartFits: !!chart && chart.scrollWidth <= chart.clientWidth + 1 && (!card || card.right <= window.innerWidth + 1),
                chartRightGap: (() => {
                    const host = chart && chart.closest('.entry-main, .reply, .body');
                    const cr = chart && chart.getBoundingClientRect();
                    const hr = host && host.getBoundingClientRect();
                    return cr && hr ? Math.max(0, Math.round(hr.right - cr.right)) : 999;
                })(),
                overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
                autoBtn: document.querySelectorAll('.rc-auto-btn').length,
                terminal: (() => {
                    const el = document.querySelector('.aui-terminal-block, .aui-layer-terminal');
                    return el ? {kind: el.getAttribute('data-terminal'), token: el.getAttribute('data-terminal-token'), left: Math.round(el.getBoundingClientRect().left), width: Math.round(el.getBoundingClientRect().width)} : null;
                })(),
                blockLefts: [...document.querySelectorAll('.reply-body > *, .report-narrative > *, .report-narrative .aui-layer, .reply-body .aui-layer')].slice(0, 16).map(e => Math.round(e.getBoundingClientRect().left)),
                headerTop: Math.round(document.getElementById('focusBar').getBoundingClientRect().top),
                feedTop: Math.round(document.getElementById('feedScroll').getBoundingClientRect().top),
                rightGap: (() => {
                    const p = document.querySelector('.reply-body p, .body p');
                    const host = p && p.closest('.reply-body, .body');
                    return p && host ? Math.max(0, Math.round(host.getBoundingClientRect().right - p.getBoundingClientRect().right)) : 0;
                })(),
            };
        }""")
        if info["focusHidden"]:
            problems.append(f"{label}: deep-linked focus must show the focus bar")
        if not info["navPrev"] or not info["navNext"]:
            problems.append(f"{label}: global navigation history controls (#navPrevBtn/#navNextBtn) must exist, saw {info}")
        if not info["sessionBound"]:
            problems.append(f"{label}: persistent composer #sessionBar must show bound session context, saw {info}")
        if info["headerTop"] >= info["feedTop"]:
            problems.append(f"{label}: focus header must sit above the feed, saw headerTop={info['headerTop']} feedTop={info['feedTop']}")
        if not info["chart"] or not info["chartFits"]:
            problems.append(f"{label}: test summary chart must render inside the viewport, saw {info}")
        term = info.get("terminal")
        if not term or term.get("kind") != "err" or term.get("token") not in ("FAIL", "失败"):
            problems.append(f"{label}: terminal red outcome was not sensed/rendered: {term}")
        lefts = info.get("blockLefts") or []
        if lefts and max(lefts) - min(lefts) > 1:
            problems.append(f"{label}: adjacent auto-ui blocks misalign horizontally: {lefts}")
        if info.get("chartRightGap", 999) > 48:
            problems.append(f"{label}: report chart leaves {info.get('chartRightGap')}px blank on the right")
        if info["autoBtn"] < 1:
            problems.append(f"{label}: PASS/FAIL status table must offer a chart toggle")
        if info["overflow"] > 1:
            problems.append(f"{label}: focused report overflows horizontally by {info['overflow']}px")
        context.close()

    # On-demand full body fetch from a body_cut preview in the feed.
    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    page.goto("http://127.0.0.1:18792/", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry[data-task]').length > 0", timeout=20000)
    # A body_cut preview either auto-hydrates when visible (IntersectionObserver)
    # or exposes a manual Load now control; both must end with the full body.
    page.evaluate("() => document.querySelector('.entry[data-task=\"8100\"]')?.scrollIntoView({block:'center'})")
    page.wait_for_timeout(250)
    btn = page.locator('[data-load-full="8101"]')
    if btn.count() > 0:
        btn.first.click()
    try:
        page.wait_for_function("() => document.querySelector('.entry[data-task=\"8100\"]').textContent.includes('FULL_REPORT_MARKER')", timeout=8000)
        page.wait_for_function("() => !document.querySelector('.entry[data-task=\"8100\"] .cut-notice')", timeout=4000)
    except Exception:
        problems.append("full-body hydration must replace the preview and remove the cut notice")
    context.close()
    return problems


def lazy_run_output(browser):
    """Agent execution output renders lazily: offscreen live panels keep no event
    DOM, scrolling one into view hydrates it, and an open result reader suspends
    all timeline DOM work behind it."""
    problems = []
    context = browser.new_context(viewport={"width": 1440, "height": 900})
    page = context.new_page()
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.goto("http://127.0.0.1:18792/", wait_until="load")
    page.wait_for_function("() => document.querySelectorAll('.entry[data-task]').length > 0", timeout=20000)
    page.wait_for_timeout(500)
    page.evaluate("() => { const sc = document.getElementById('feedScroll'); sc.scrollTop = 0; }")
    page.wait_for_timeout(300)
    panels = page.evaluate("""() => {
        const f = document.getElementById('feedScroll').getBoundingClientRect();
        return {
            feedTop: Math.round(f.top), feedBottom: Math.round(f.bottom),
            panels: [...document.querySelectorAll('#timeline section.run[data-run]')].map(s => {
                const r = s.getBoundingClientRect();
                return {key: s.getAttribute('data-run'),
                        hydrated: s.getAttribute('data-run-hydrated') === '1',
                        events: s.querySelectorAll('.run-body [data-ev]').length,
                        top: Math.round(r.top), bottom: Math.round(r.bottom)};
            }),
        };
    }""")
    offscreen = [p for p in panels["panels"] if p["top"] > panels["feedBottom"] + 300]
    if not offscreen:
        problems.append(f"feed-at-top fixture must have live run panels below the fold, saw {panels['panels']}")
    eager = [p for p in offscreen if p["hydrated"] or p["events"]]
    if eager:
        problems.append(f"offscreen live run output must stay lazy (no events DOM), saw {eager[:2]}")
    visible = [p for p in panels["panels"]
               if p["bottom"] > panels["feedTop"] - 240 and p["top"] < panels["feedBottom"] + 240]
    if visible and not any(p["hydrated"] and p["events"] for p in visible):
        problems.append(f"onscreen live run output must hydrate on first paint, saw {visible}")
    # Scrolling an offscreen live run into view hydrates it on demand.
    page.evaluate("() => document.querySelector('.entry[data-task=\"7000\"]')?.scrollIntoView({block: 'start'})")
    page.wait_for_timeout(450)
    live = page.evaluate("""() => {
        const e = document.querySelector('.entry[data-task="7000"]');
        const s = e && e.querySelector('section.run[data-run^="7000:"]');
        return s ? {hydrated: s.getAttribute('data-run-hydrated') === '1',
                    events: s.querySelectorAll('.run-body [data-ev]').length} : null;
    }""")
    if not live or not live["hydrated"] or live["events"] < 1:
        problems.append(f"scrolling live task #7000 into view must hydrate its output, saw {live}")
    # Opening the result reader suspends timeline DOM updates while it covers the feed.
    page.evaluate("() => document.querySelector('[data-open-doc]')?.click()")
    page.wait_for_timeout(200)
    if not page.evaluate("() => document.body.classList.contains('doc-open')"):
        problems.append("clicking Read must open the result reader")
    else:
        mutations = page.evaluate("""() => new Promise(resolve => {
            const tl = document.getElementById('timeline');
            let n = 0;
            const obs = new MutationObserver(ms => { n += ms.length; });
            obs.observe(tl, {subtree: true, childList: true, attributes: true, characterData: true});
            window.__relay.render();
            setTimeout(() => { obs.disconnect(); resolve(n); }, 180);
        })""")
        if mutations:
            problems.append(f"open result reader must suspend timeline DOM updates, saw {mutations} mutations")
        page.eval_on_selector("#docCloseBtn", "el => el.click()")
        page.wait_for_timeout(250)
        if page.evaluate("() => document.body.classList.contains('doc-open')"):
            problems.append("closing the result reader must remove the doc-open state")
    if errors:
        problems.append(f"lazy run output console errors: {errors[:2]}")
    context.close()
    return problems


def main():
    server = load_server.serve(18792)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    launch = {"headless": True}
    if CHROME:
        launch["executable_path"] = CHROME
    results = {}
    scope_problems = []
    with sync_playwright() as p:
        browser = p.chromium.launch(**launch)
        for name, viewport in (("desktop", {"width": 1440, "height": 900}),
                               ("mobile", {"width": 390, "height": 844})):
            results[name] = measure(browser, name, viewport)
        check = browser.new_context(viewport={"width": 1440, "height": 900}).new_page()
        check.goto("http://127.0.0.1:18792/", wait_until="load")
        check.wait_for_function("() => document.querySelectorAll('.entry').length > 0", timeout=20000)
        scope_problems += scope(check, "#byte-devops", 5, 3)
        scope_problems += scope(check, "#chatroom", 3, 5)
        scope_problems += probe_and_density(check)
        scope_problems += anchor_and_rows(check)
        scope_problems += trace_and_navigation(browser)
        scope_problems += report_structure(check)
        scope_problems += navigation_features(browser)
        scope_problems += board_view(browser)
        scope_problems += mention_scope(browser)
        scope_problems += live_regressions(browser)
        scope_problems += send_while_polling(browser)
        scope_problems += mobile_layout_and_features(browser)
        scope_problems += parallel_timing_demo(browser)
        scope_problems += phase_timeline_demo(browser)
        scope_problems += update_nav_charts_and_cut_body(browser)
        scope_problems += lazy_run_output(browser)
        shot_dir = os.environ.get("UI_SHOT_DIR", "")
        if shot_dir:
            os.makedirs(shot_dir, exist_ok=True)
            for name, viewport in (("desktop", {"width": 1440, "height": 900}),
                                   ("mobile", {"width": 390, "height": 844})):
                for kind, url, wait in (("feed", "http://127.0.0.1:18792/", 500),
                                        ("focus", "http://127.0.0.1:18792/#task-4039", 900),
                                        ("parallel", "http://127.0.0.1:18792/#task-7200", 900),
                                        ("lineage", "http://127.0.0.1:18792/#task-7300", 900),
                                        ("phases", "http://127.0.0.1:18792/#task-7600", 900)):
                    ctx = browser.new_context(viewport=viewport)
                    shot = ctx.new_page()
                    shot.goto(url, wait_until="load")
                    shot.wait_for_function("() => document.querySelectorAll('.entry[data-task]').length > 0", timeout=20000)
                    shot.wait_for_timeout(wait)
                    if kind in ("feed", "parallel", "lineage", "phases"):
                        shot.evaluate("() => { const sc=document.getElementById('feedScroll'); sc.scrollTop=0; }")
                        shot.wait_for_timeout(150)
                    shot.screenshot(path=str(pathlib.Path(shot_dir) / f"{kind}-{name}.png"))
                    ctx.close()
        browser.close()
    server.shutdown()

    failures = []
    for name, r in results.items():
        budget = BUDGET[name]
        if r["firstPaintMs"] > budget["firstPaintMs"]:
            failures.append(f"{name}: first paint {r['firstPaintMs']} > {budget['firstPaintMs']}")
        render_median = sorted(r["renderMs"])[len(r["renderMs"]) // 2]
        if render_median > budget["renderMs"]:
            failures.append(f"{name}: render median {render_median} (samples {r['renderMs']}) > {budget['renderMs']}")
        if r["scrollP95"] > budget["scrollP95"]:
            failures.append(f"{name}: scroll p95 {r['scrollP95']} > {budget['scrollP95']}")
        if r["errors"]:
            failures.append(f"{name}: console errors {r['errors'][:2]}")

    failures += scope_problems
    print(json.dumps({"results": results, "budget": BUDGET, "checks": scope_problems,
                      "failures": failures}, indent=2))
    if failures:
        print("PERF BUDGET FAILED", file=sys.stderr)
        for f in failures:
            print(f"  - {f}", file=sys.stderr)
        return 1
    print("PERF BUDGET OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
