import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parsePhaseTimeline, computePhaseLayout, renderPhaseTimeline, fmtPhaseSec } from '../dist/lib/phase-timeline.js';
import { fmtBody, lintRenderedMarkdown } from '../dist/lib/markdown.js';

const PHASES_118491 = {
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
};

const SYNTHETIC = {
  title: 'synthetic phase run',
  run: 'run-synthetic-1',
  outer_wall_s: 20,
  phases: [
    { id: 'root', start_s: 0, end_s: 10, wall_s: 10, exit: 1, parent: null },
    { id: 'instant', start_s: 5, end_s: 5, wall_s: 0, exit: 0, parent: 'root' },
    { id: 'child-ok', start_s: 2, end_s: 8, wall_s: 6, exit: 0, parent: 'root' },
    { id: 'next', start_s: 10, end_s: 18, wall_s: 8, exit: 0, parent: null },
  ],
};

test('parsePhaseTimeline parses the real products CI block and rejects invalid input', () => {
  const parsed = parsePhaseTimeline(JSON.stringify(PHASES_118491));
  assert.ok(parsed);
  assert.equal(parsed.title, 'products CI phase wall time');
  assert.equal(parsed.run, 'products-c375cfcac8ab-Se2e1e14da02');
  assert.equal(parsed.outer_wall_s, 1304.3);
  assert.equal(parsed.phases.length, 15);
  assert.equal(parsed.phases.find(p => p.id === 'product-compilation').parent, null);
  assert.equal(parsed.phases.find(p => p.id === 'product-compilation').wall_s, 246.6);
  assert.equal(parsePhaseTimeline('{not json'), null);
  assert.equal(parsePhaseTimeline('[]'), null);
  assert.equal(parsePhaseTimeline('{"phases":"nope"}'), null);
  assert.equal(parsePhaseTimeline('{"phases":[]}'), null);
  assert.equal(parsePhaseTimeline('{"outer_wall_s":2,"phases":[{"id":"","start_s":0,"end_s":1,"wall_s":1}]}'), null);
});

test('computePhaseLayout assigns overlap lanes, active sum, union span, and overlap for real and synthetic runs', () => {
  const real = computePhaseLayout(parsePhaseTimeline(JSON.stringify(PHASES_118491)));
  assert.equal(real.lanes, 2);
  assert.equal(real.active, 1910.3);
  assert.equal(real.unionSpan, 1269.2);
  assert.equal(real.overlap, 641.1);
  assert.equal(real.outerWall, 1304.3);
  const byId = new Map(real.topPhases.map(n => [n.id, n]));
  const a = byId.get('ctest-fringedb');
  const b = byId.get('ctest-stream-engine');
  assert.equal(a.start_s, 276.7);
  assert.equal(b.start_s, 276.7);
  assert.notEqual(a.lane, b.lane);
  assert.equal(real.topPhases[0].id, 'product-compilation');
  assert.equal(byId.get('abi-fringedb').lane, byId.get('ctest-fringedb').lane, 'touching intervals reuse a lane');
  assert.equal(byId.get('product-verify').lane, byId.get('ctest-fringedb').lane);
  assert.equal(real.nestedPhases.length, 9);
  assert.equal(real.childrenByParent.get('product-compilation').length, 9);
  assert.ok(real.nestedPhases.every(n => n.lane === byId.get('product-compilation').lane));

  const syn = computePhaseLayout(parsePhaseTimeline(JSON.stringify(SYNTHETIC)));
  assert.equal(syn.lanes, 1);
  assert.equal(syn.active, 18);
  assert.equal(syn.unionSpan, 18);
  assert.equal(syn.overlap, 0);
  assert.equal(syn.nestedPhases.length, 2);
  assert.ok(syn.nestedPhases.every(n => n.parent === 'root'));

  const overlap = computePhaseLayout({
    title: 'overlap', run: '', outer_wall_s: 20,
    phases: [
      { id: 'A', start_s: 0, end_s: 10, wall_s: 10, exit: 0, parent: null },
      { id: 'B', start_s: 5, end_s: 15, wall_s: 10, exit: 0, parent: null },
      { id: 'C', start_s: 10, end_s: 20, wall_s: 10, exit: 0, parent: null },
    ],
  });
  assert.equal(overlap.lanes, 2);
  assert.equal(overlap.active, 30);
  assert.equal(overlap.unionSpan, 20);
  assert.equal(overlap.overlap, 10);
});

test('renderPhaseTimeline renders the DOM contract, tooltips, lanes, nesting, zero ticks, and error state', () => {
  const html = renderPhaseTimeline(JSON.stringify(PHASES_118491));
  assert.ok(html);
  assert.match(html, /class="phase-timeline"/);
  assert.match(html, /data-phase-timeline="1"/);
  assert.match(html, /data-phase-lanes="2"/);
  assert.match(html, /data-phase-outer-wall="1304\.3"/);
  assert.match(html, /data-phase-active="1910\.3"/);
  assert.match(html, /data-phase-overlap="641\.1"/);
  assert.match(html, /class="pt-meta">outer 1304\.3s · 2 lanes · active 1910\.3s · overlap 641\.1s</);
  assert.match(html, /data-phase-id="ctest-fringedb" data-phase-lane="0" data-phase-start="276\.7" data-phase-end="874\.3" data-phase-wall="597\.7" data-phase-parent="" data-phase-exit="0"/);
  assert.match(html, /data-phase-id="ctest-stream-engine" data-phase-lane="1" data-phase-start="276\.7" data-phase-end="1194\.9" data-phase-wall="918\.2"/);
  const nested = [...html.matchAll(/data-phase-id="[^"]+"[^>]*data-phase-parent="product-compilation"/g)];
  assert.equal(nested.length, 9);
  assert.match(html, /title="\[276\.7-&gt;1194\.9\] · 918\.2s · exit 0 · lane 2 · parent none"/);
  assert.match(html, /data-phase-id="test-build-stream-engine"[^>]*title="\[238\.4-&gt;270\.6\] · 32\.2s · exit 0 · lane 1 · parent product-compilation"/);
  assert.match(html, /data-phase-id="image-inventory"[^>]*class="pt-bar pt-child pt-zero"|class="pt-bar pt-child pt-zero"[^>]*data-phase-id="image-inventory"/);
  assert.match(html, /↳ image-inventory · 0s/);
  assert.equal(fmtPhaseSec(641.12), '641.1');

  const synHtml = renderPhaseTimeline(JSON.stringify(SYNTHETIC));
  assert.ok(synHtml);
  assert.match(synHtml, /data-phase-id="root"[^>]*data-phase-exit="1"[^>]*title="\[0-&gt;10\] · 10s · exit 1 · lane 1 · parent none"/);
  assert.match(synHtml, /class="pt-bar pt-err"[^>]*data-phase-id="root"|data-phase-id="root"[^>]*class=/);
  assert.match(synHtml, /data-phase-id="instant"[^>]*data-phase-wall="0"/);
  assert.match(synHtml, /pt-zero/);

  const css = fs.readFileSync(path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'style.css'), 'utf8');
  assert.match(css, /\.pt-bar\{[^}]*min-width:3px/);
  assert.match(css, /\.pt-bar\.pt-zero\{[^}]*min-width:2px/);
  assert.match(css, /\.pt-bar\.pt-err\{[^}]*background:var\(--danger\)/);
  assert.match(css, /\.phase-timeline\{[^}]*overflow:hidden/);
});

test('fmtBody dispatches relay-phases, repairs flattened blocks, and lints cleanly', () => {
  const md = '## Phases\n\n```relay-phases\n' + JSON.stringify(PHASES_118491) + '\n```';
  const html = fmtBody(md);
  assert.match(html, /class="phase-timeline"/);
  assert.match(html, /data-phase-id="ctest-stream-engine"/);
  assert.deepEqual(lintRenderedMarkdown(html), []);

  const flat = fmtBody('see\n\n```relay-phases ' + JSON.stringify(PHASES_118491) + '```');
  assert.match(flat, /class="phase-timeline"/);
  assert.deepEqual(lintRenderedMarkdown(flat), []);
});

test('invalid relay-phases JSON falls back to the existing code block without page errors', () => {
  const html = fmtBody('## Bad block\n\n```relay-phases\n{this is not json\n```');
  assert.ok(!html.includes('phase-timeline'));
  assert.match(html, /class="code"/);
  assert.match(html, /data-code="/);
  assert.ok(html.includes('this is not json'));
  assert.deepEqual(lintRenderedMarkdown(html), []);
});
