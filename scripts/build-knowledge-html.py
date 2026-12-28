#!/usr/bin/env python3
"""Generate a self-contained static HTML Knowledge, Skills & Principles Portal.

Supplements nmem with a fast, searchable, zero-CDN HTML site covering:
  - The 9 Working Principles (from AGENTS.md)
  - Skills & Playbooks (from docs/ and optional extra markdown roots)
  - Architecture & Runbooks
  - SQLite3 Execution Audit reference (scripts/relay-audit.py)

Usage:
  scripts/build-knowledge-html.py --out /path/to/index.html [--extra-dir /path/to/docs ...]
"""
from __future__ import annotations

import argparse
import datetime
import html
import json
import re
from pathlib import Path
from typing import Any

PRINCIPLES = [
    ("1", "First principles", "Reproduce failures with a build, DST seed, or test before guessing; keep measured facts separate from hypotheses."),
    ("2", "Feynman", "Explain the change and its failure mode in plain English; if the explanation needs jargon, simplify the design before coding."),
    ("3", "Occam's razor", "Reuse the Raft log, mailbox, systemd, and one HTML page; add no service, dependency, or abstraction without a measured gap."),
    ("4", "Pyramid principle", "Lead MR descriptions, reviews, and final reports with the conclusion, then the evidence, remaining work, and next plan."),
    ("5", "Pareto", "Revertible local edits and focused tests proceed directly; ask before merges to master, deployments, deletions, or external messages."),
    ("6", "Minimal viable step", "Prove new behavior with one DST seed, fixture, or small local run before the full gate; then run the complete gate."),
    ("7", "Cross-validation", "Keep implementation and review independent; the reviewer inspects the diff and fresh command output instead of trusting the author's summary."),
    ("8", "Ablation", "Remove a guard, field, or policy and confirm a test or spec catches the regression; delete rules that change nothing, and encode enforced rules as tests or hooks."),
    ("9", "Compounding", "When the same correction repeats, promote it once into a test, spec, checklist, AGENTS.md line, or nmem memory instead of re-teaching it."),
]

SKILLS = [
    {
        "name": "Root-Cause Diagnostics (relay-diag)",
        "category": "Skills",
        "summary": "Compact <30-line live health report over local mTLS: message volume, state/forward latency, FE render p95, Todo noise ratio, and active tasks.",
        "command": "python3 scripts/relay-diag.py",
    },
    {
        "name": "SQLite3 Execution Audit & Context Extraction",
        "category": "Skills",
        "summary": "Every relay-loop turn is recorded asynchronously into WAL-mode SQLite3 (<session_dir>/audit.db). Query per-agent burn or reconstruct chronological root task context.",
        "command": "python3 scripts/relay-audit.py --summary\npython3 scripts/relay-audit.py --context-root <ROOT_ID>",
    },
    {
        "name": "Fast Layered Dev Gate",
        "category": "Skills",
        "summary": "Run scoped verification (py, web, rust, c, spec, docs) before the full release gate.",
        "command": "./scripts/dev-gate.sh --scope web\n./scripts/dev-gate.sh --scope rust\nmake test && make verify-filc && make docs-check && make release",
    },
    {
        "name": "nmem Immutable Knowledge Protocol",
        "category": "Skills",
        "summary": "Memories are immutable Markdown with ASCII graphs in fenced text blocks; evolve via EVOLVES/replaces/confirms relations and verify exact-ID readback.",
        "command": "nmem m search '<topic>'\nnmem m add --stdin -t '<Title>' -l <label>",
    },
    {
        "name": "TLA+ Model Checking (tla-ts)",
        "category": "Skills",
        "summary": "State machines, retry/backoff loops, and admission/eviction policies get a tla-ts model under web/spec/ before implementation.",
        "command": "make spec-check\nmake spec-mutate",
    },
    {
        "name": "Zero-Jitter Signal-First Web Operations",
        "category": "Skills",
        "summary": "Per-client Raft event cursor prevents cross-tab event loss; Signal toggle hides scheduler/L1 noise; Board view surfaces parent->child task status & blockers.",
        "command": "make web-test && make web-build-check",
    },
]


def extract_md_summary(path: Path) -> tuple[str, str]:
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except Exception:
        return path.stem, ""
    title = path.stem
    summary = ""
    for line in text.splitlines():
        s = line.strip()
        if not s:
            continue
        if s.startswith("# ") and title == path.stem:
            title = s[2:].strip()
            continue
        if s.startswith("#") or s.startswith("```") or s.startswith("|") or s.startswith("---"):
            continue
        summary = re.sub(r"\s+", " ", s)[:220]
        break
    return title, summary


def collect_docs(dirs: list[Path]) -> list[dict[str, Any]]:
    items: list[dict[str, Any]] = []
    seen: set[str] = set()
    for base in dirs:
        if not base.exists():
            continue
        for md in sorted(base.rglob("*.md")):
            if any(part.startswith(".") or part == "node_modules" for part in md.parts):
                continue
            rel = str(md.relative_to(base))
            key = f"{base.name}/{rel}"
            if key in seen:
                continue
            seen.add(key)
            title, summary = extract_md_summary(md)
            cat = "Docs"
            low = rel.lower()
            if "runbook" in low:
                cat = "Runbooks"
            elif "decision" in low or "adr" in low:
                cat = "Decisions"
            elif "design" in low or "philosophy" in low:
                cat = "Architecture"
            elif "solution" in low:
                cat = "Solutions"
            items.append({
                "title": title,
                "path": key,
                "category": cat,
                "summary": summary or f"Markdown reference ({key})",
            })
            if len(items) >= 160:
                return items
    return items


def render_html(docs: list[dict[str, Any]], generated_at: str) -> str:
    payload = json.dumps(
        {
            "principles": [
                {"num": n, "name": name, "desc": desc}
                for n, name, desc in PRINCIPLES
            ],
            "skills": SKILLS,
            "docs": docs,
            "generated_at": generated_at,
        },
        ensure_ascii=False,
    )
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Relay Knowledge Hub — Principles, Skills &amp; Playbooks</title>
<style>
  :root {{
    --bg: #0f1216; --surface: #171c22; --surface-2: #1f2630;
    --ink: #e8edf2; --muted: #9aa7b6; --line: #2a3340;
    --accent: #4c8dff; --ok: #2ea043; --warn: #d29922;
    --mono: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    --sans: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  }}
  * {{ box-sizing: border-box; }}
  body {{ margin: 0; background: var(--bg); color: var(--ink); font-family: var(--sans); line-height: 1.55; }}
  header {{ border-bottom: 1px solid var(--line); padding: 20px 24px; background: var(--surface); position: sticky; top: 0; z-index: 10; }}
  .wrap {{ max-width: 1120px; margin: 0 auto; }}
  .top {{ display: flex; flex-wrap: wrap; align-items: center; gap: 14px; justify-content: space-between; }}
  h1 {{ margin: 0; font-size: 20px; letter-spacing: -0.01em; }}
  .sub {{ color: var(--muted); font-size: 13px; margin-top: 2px; }}
  .controls {{ display: flex; flex-wrap: wrap; gap: 8px; margin-top: 14px; align-items: center; }}
  input[type="search"] {{
    flex: 1 1 260px; background: var(--bg); border: 1px solid var(--line); color: var(--ink);
    border-radius: 8px; padding: 8px 12px; font-size: 14px;
  }}
  .tabs {{ display: flex; flex-wrap: wrap; gap: 6px; }}
  .tab {{
    background: var(--surface-2); border: 1px solid var(--line); color: var(--muted);
    padding: 6px 12px; border-radius: 999px; cursor: pointer; font-size: 12.5px; font-weight: 500;
  }}
  .tab.on {{ background: var(--accent); border-color: var(--accent); color: #fff; }}
  main {{ padding: 24px; }}
  section {{ margin-bottom: 32px; }}
  h2 {{ font-size: 15px; text-transform: uppercase; letter-spacing: 0.06em; color: var(--muted); margin: 0 0 12px; }}
  .grid {{ display: grid; grid-template-columns: repeat(auto-fill, minmax(300px, 1fr)); gap: 12px; }}
  .card {{
    background: var(--surface); border: 1px solid var(--line); border-radius: 12px; padding: 14px 16px;
    display: flex; flex-direction: column; gap: 8px;
  }}
  .card-hd {{ display: flex; align-items: center; gap: 8px; }}
  .badge {{
    font-family: var(--mono); font-size: 11px; padding: 2px 7px; border-radius: 999px;
    background: var(--surface-2); color: var(--accent); border: 1px solid var(--line);
  }}
  .card-title {{ font-weight: 600; font-size: 14.5px; }}
  .card-desc {{ font-size: 13px; color: var(--muted); }}
  pre {{
    margin: 0; background: var(--bg); border: 1px solid var(--line); border-radius: 8px;
    padding: 8px 10px; font-family: var(--mono); font-size: 11.5px; overflow-x: auto; color: #c9d8eb;
  }}
  .path {{ font-family: var(--mono); font-size: 11px; color: var(--muted); word-break: break-all; }}
  footer {{ border-top: 1px solid var(--line); padding: 16px 24px; color: var(--muted); font-size: 12px; text-align: center; }}
  .empty {{ color: var(--muted); font-size: 13px; padding: 12px 0; }}
</style>
</head>
<body>
<header>
  <div class="wrap">
    <div class="top">
      <div>
        <h1>Relay Knowledge Hub</h1>
        <div class="sub">Working Principles · Agent Skills · Runbooks &amp; Architecture (supplement to nmem)</div>
      </div>
      <div class="sub">Generated {html.escape(generated_at)} UTC</div>
    </div>
    <div class="controls">
      <input id="q" type="search" placeholder="Search principles, skills, commands, runbooks…">
      <div class="tabs" id="tabs"></div>
    </div>
  </div>
</header>
<main class="wrap" id="app"></main>
<footer>Relay Knowledge Hub · Zero-dependency static HTML · Source of truth: AGENTS.md, docs/, and nmem</footer>
<script>
const DATA = {payload};
const CATEGORIES = ['All', 'Principles', 'Skills', 'Architecture', 'Runbooks', 'Decisions', 'Solutions', 'Docs'];
let activeCat = 'All';
let query = '';

function esc(s) {{
  return String(s || '').replace(/[&<>"']/g, c => ({{'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}}[c]));
}}
function matches(text) {{
  if (!query) return true;
  return text.toLowerCase().includes(query);
}}
function renderTabs() {{
  const el = document.getElementById('tabs');
  el.innerHTML = CATEGORIES.map(c =>
    `<button type="button" class="tab ${{c === activeCat ? 'on' : ''}}" data-cat="${{c}}">${{c}}</button>`
  ).join('');
  el.querySelectorAll('.tab').forEach(b => b.onclick = () => {{
    activeCat = b.getAttribute('data-cat');
    renderTabs();
    render();
  }});
}}
function render() {{
  const app = document.getElementById('app');
  const sections = [];

  if (activeCat === 'All' || activeCat === 'Principles') {{
    const ps = DATA.principles.filter(p => matches(p.num + ' ' + p.name + ' ' + p.desc));
    if (ps.length) {{
      sections.push(`<section><h2>9 Core Working Principles (${{ps.length}})</h2><div class="grid">${{
        ps.map(p => `<article class="card">
          <div class="card-hd"><span class="badge">#${{esc(p.num)}}</span><span class="card-title">${{esc(p.name)}}</span></div>
          <div class="card-desc">${{esc(p.desc)}}</div>
        </article>`).join('')
      }}</div></section>`);
    }}
  }}

  if (activeCat === 'All' || activeCat === 'Skills') {{
    const sk = DATA.skills.filter(s => matches(s.name + ' ' + s.summary + ' ' + s.command));
    if (sk.length) {{
      sections.push(`<section><h2>Operational Skills &amp; Playbooks (${{sk.length}})</h2><div class="grid">${{
        sk.map(s => `<article class="card">
          <div class="card-hd"><span class="badge">${{esc(s.category)}}</span><span class="card-title">${{esc(s.name)}}</span></div>
          <div class="card-desc">${{esc(s.summary)}}</div>
          <pre><code>${{esc(s.command)}}</code></pre>
        </article>`).join('')
      }}</div></section>`);
    }}
  }}

  const docCats = ['Architecture', 'Runbooks', 'Decisions', 'Solutions', 'Docs'];
  if (activeCat === 'All' || docCats.includes(activeCat)) {{
    const ds = DATA.docs.filter(d =>
      (activeCat === 'All' || d.category === activeCat) &&
      matches(d.title + ' ' + d.summary + ' ' + d.path + ' ' + d.category)
    );
    if (ds.length) {{
      sections.push(`<section><h2>Knowledge &amp; Reference Docs (${{ds.length}})</h2><div class="grid">${{
        ds.map(d => `<article class="card">
          <div class="card-hd"><span class="badge">${{esc(d.category)}}</span><span class="card-title">${{esc(d.title)}}</span></div>
          <div class="card-desc">${{esc(d.summary)}}</div>
          <div class="path">${{esc(d.path)}}</div>
        </article>`).join('')
      }}</div></section>`);
    }}
  }}

  app.innerHTML = sections.join('') || '<div class="empty">No matching knowledge items.</div>';
}}

document.getElementById('q').addEventListener('input', e => {{
  query = (e.target.value || '').trim().toLowerCase();
  render();
}});
renderTabs();
render();
</script>
</body>
</html>
"""


def main() -> int:
    ap = argparse.ArgumentParser(description="Build static HTML Knowledge Hub")
    ap.add_argument("--out", required=True, help="Output HTML file path")
    ap.add_argument("--extra-dir", action="append", default=[], help="Extra markdown directory to index")
    args = ap.parse_args()

    repo_root = Path(__file__).resolve().parent.parent
    dirs = [repo_root / "docs"] + [Path(d) for d in args.extra_dir]
    docs = collect_docs(dirs)
    generated_at = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M")
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(render_html(docs, generated_at), encoding="utf-8")
    print(f"knowledge-html: wrote {out_path} ({len(PRINCIPLES)} principles, {len(SKILLS)} skills, {len(docs)} docs)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
