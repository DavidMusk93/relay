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
  assert.equal(parsePhaseTimeline('{"phases":[{"id":"a","start_s":0,"end_s":1},{"id":"a","start_s":0,"end_s":1}]}'), null, 'duplicate ids are rejected');
  assert.equal(parsePhaseTimeline('{"phases":[{"id":"a","start_s":5,"end_s":1}]}'), null, 'end before start is rejected');
  assert.equal(parsePhaseTimeline('{"phases":[{"id":"a","start_s":0,"end_s":1,"wall_s":-1}]}'), null, 'negative wall is rejected');
  assert.equal(parsePhaseTimeline('{"phases":[{"id":"a","start_s":0,"end_s":1,"exit":0.5}]}'), null, 'fractional exit is rejected');
  assert.equal(parsePhaseTimeline('{"phases":[{"id":"a","start_s":0,"end_s":1,"parent":"b"},{"id":"b","start_s":0,"end_s":1,"parent":"a"}]}'), null, 'parent cycles are rejected');
  assert.equal(parsePhaseTimeline('{"phases":[{"id":"a","start_s":-1,"end_s":1}]}'), null, 'negative timestamps are rejected');
  assert.equal(parsePhaseTimeline('{"outer_wall_s":5,"phases":[{"id":"a","start_s":0,"end_s":10}]}'), null, 'outer wall shorter than a phase is rejected');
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

const decodeAttr = (s) => s.replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&amp;/g, '&');
const tipOf = (html, id) => {
  const re = new RegExp(`data-phase-id="${id}"[^>]*data-pt-tip="([^"]+)"`);
  const m = html.match(re);
  assert.ok(m, `missing data-pt-tip for ${id}`);
  return JSON.parse(decodeAttr(m[1]));
};

test('renderPhaseTimeline renders the DOM contract, tooltips, lanes, nesting, zero ticks, and error state', () => {
  const html = renderPhaseTimeline(JSON.stringify(PHASES_118491));
  assert.ok(html);
  assert.match(html, /class="phase-timeline"/);
  assert.match(html, /data-phase-timeline="1"/);
  assert.match(html, /data-phase-lanes="2"/);
  assert.match(html, /data-phase-outer-wall="1304\.3"/);
  assert.match(html, /data-phase-active="1910\.3"/);
  assert.match(html, /data-phase-overlap="641\.1"/);
  assert.match(html, /class="pt-meta" title="outer = job wall time · active = sum of top-level phase wall time · overlap = active − merged top-level phase span">outer 1304\.3s · 2 lanes · active 1910\.3s · overlap 641\.1s</);
  assert.match(html, /class="pt-legend" data-pt-legend="1">L1–L2 = concurrent execution lanes · same lane runs serially · different lanes overlap in wall time · ↳ = nested child phase</);
  assert.match(html, /data-lane="0"><span class="pt-lane-lbl" tabindex="0" data-pt-tip="[^"]+" aria-label="L1 · lane 1 of 2 · concurrent execution lane">L1</);
  assert.match(html, /data-lane="1"><span class="pt-lane-lbl" tabindex="0" data-pt-tip="[^"]+" aria-label="L2 · lane 2 of 2 · concurrent execution lane">L2</);
  assert.match(html, /data-phase-id="ctest-fringedb" data-phase-lane="0" data-phase-start="276\.7" data-phase-end="874\.3" data-phase-wall="597\.7" data-phase-parent="" data-phase-exit="0" tabindex="0" role="img"/);
  assert.match(html, /data-phase-id="ctest-stream-engine" data-phase-lane="1" data-phase-start="276\.7" data-phase-end="1194\.9" data-phase-wall="918\.2"/);
  const nested = [...html.matchAll(/data-phase-id="[^"]+"[^>]*data-phase-parent="product-compilation"/g)];
  assert.equal(nested.length, 9);
  const bTip = tipOf(html, 'ctest-stream-engine');
  assert.equal(bTip.k, 'phase');
  assert.equal(bTip.id, 'ctest-stream-engine');
  assert.equal(bTip.span, '276.7s → 1194.9s');
  assert.equal(bTip.wall, '918.2s');
  assert.equal(bTip.exit, '0');
  assert.equal(bTip.lane, 'L2 (lane 2 of 2)');
  assert.equal(bTip.parent, 'none');
  assert.match(bTip.note, /Top-level phase in lane L2/);
  const cTip = tipOf(html, 'test-build-stream-engine');
  assert.equal(cTip.span, '238.4s → 270.6s');
  assert.equal(cTip.wall, '32.2s');
  assert.equal(cTip.parent, 'product-compilation');
  assert.match(cTip.note, /Nested child phase inside product-compilation; inherits lane L1/);
  assert.match(html, /aria-label="ctest-stream-engine · 918\.2s · \[276\.7-&gt;1194\.9\] · 918\.2s · exit 0 · lane 2 · parent none"/);
  assert.match(html, /data-phase-id="test-build-stream-engine"[^>]*aria-label="test-build-stream-engine · 32\.2s · \[238\.4-&gt;270\.6\] · 32\.2s · exit 0 · lane 1 · parent product-compilation"/);
  assert.match(html, /class="pt-lane-lbl pt-child-lbl" tabindex="0" data-pt-tip="[^"]+" aria-label="↳ test-build-stream-engine · 32\.2s"/);
  assert.match(html, /data-phase-id="image-inventory"[^>]*class="pt-bar pt-child pt-zero[^"]*"|class="pt-bar pt-child pt-zero[^"]*"[^>]*data-phase-id="image-inventory"/);
  assert.match(html, /class="pt-bar pt-child pt-zero[^"]*"/);
  assert.match(html, /class="pt-details"><summary>All phases \(15\)<\/summary>/);
  assert.equal((html.match(/class="pt-list-row/g) || []).length, 15);
  assert.match(html, /class="pt-list-row[^"]*" data-phase-ref="product-compilation"><span class="pt-list-id" title="product-compilation">product-compilation<\/span>/);
  assert.match(html, /data-pt-tip="[^"]+" class="pt-list-row[^"]*" data-phase-ref="product-compilation"/);
  assert.match(html, /↳ image-inventory · 0s/);
  assert.equal(fmtPhaseSec(641.12), '641.1');
  const laneTip = JSON.parse(decodeAttr(html.match(/data-lane="0"><span class="pt-lane-lbl" tabindex="0" data-pt-tip="([^"]+)"/)[1]));
  assert.equal(laneTip.k, 'lane');
  assert.equal(laneTip.id, 'L1');
  assert.match(laneTip.note, /Concurrent execution lane 1 of 2/);

  const synHtml = renderPhaseTimeline(JSON.stringify(SYNTHETIC));
  assert.ok(synHtml);
  assert.match(synHtml, /class="pt-legend" data-pt-legend="1">L1 = single serial lane · no overlapping top-level phases · ↳ = nested child phase</);
  assert.match(synHtml, /data-phase-id="root"[^>]*data-phase-exit="1"[^>]*aria-label="root · 10s · exit 1 · \[0-&gt;10\] · 10s · exit 1 · lane 1 · parent none"/);
  assert.match(synHtml, /class="pt-bar pt-err"[^>]*data-phase-id="root"|data-phase-id="root"[^>]*class=/);
  assert.match(synHtml, /data-phase-id="instant"[^>]*data-phase-wall="0"/);
  assert.match(synHtml, /pt-zero/);

  // Four concurrent lanes (the CF CI compilation shape) must name L1–L4 and
  // explain each lane instead of leaving bare L1..L4 labels.
  const four = renderPhaseTimeline(JSON.stringify({
    title: 'cf ci compile', run: 'r4', outer_wall_s: 40,
    phases: [
      { id: 'l1-work', start_s: 0, end_s: 30, wall_s: 30, exit: 0, parent: null },
      { id: 'l2-work', start_s: 0, end_s: 25, wall_s: 25, exit: 0, parent: null },
      { id: 'l3-work', start_s: 0, end_s: 20, wall_s: 20, exit: 0, parent: null },
      { id: 'l4-work', start_s: 0, end_s: 15, wall_s: 15, exit: 0, parent: null },
    ],
  }));
  assert.ok(four);
  assert.match(four, /data-phase-lanes="4"/);
  assert.match(four, /class="pt-legend" data-pt-legend="1">L1–L4 = concurrent execution lanes/);
  for (let i = 1; i <= 4; i++) {
    assert.match(four, new RegExp(`aria-label="L${i} · lane ${i} of 4 · concurrent execution lane">L${i}<`));
  }

  const css = fs.readFileSync(path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'style.css'), 'utf8');
  assert.match(css, /\.pt-bar\{[^}]*min-width:3px/);
  assert.match(css, /\.pt-bar\{[^}]*padding:0[;}]/);
  assert.match(css, /\.pt-bar\.pt-zero\{[^}]*min-width:2px/);
  assert.match(css, /\.pt-bar\.pt-zero\{[^}]*z-index:2/);
  assert.match(css, /\.pt-bar\.pt-narrow\{[^}]*min-width:2px/);
  assert.match(css, /\.pt-bar\.pt-narrow \.pt-bar-txt\{display:none\}/);
  assert.match(css, /\.pt-hit\{[^}]*position:absolute[^}]*cursor:help\}/);
  assert.match(css, /\.pt-bar-txt\{[^}]*padding:0 4px/);
  assert.match(css, /\.pt-bar\.pt-err\{[^}]*background:var\(--danger\)/);
  assert.match(css, /\.phase-timeline\{[^}]*overflow:hidden/);
  assert.match(css, /\.pt-tip\{[^}]*position:fixed[^}]*max-width:min\(320px,calc\(100vw - 16px\)\)/);
  assert.match(css, /\.pt-tip\.show\{display:block\}/);
  assert.match(css, /\.pt-bar:hover,\.pt-bar:focus-visible/);
});

test('flat multi-lane cold runs keep the longest same-start phase in L1 and mark narrow bars', () => {
  const cold = {
    title: 'cold flat products run', run: 'cold-flat', outer_wall_s: 100,
    phases: [
      { id: 'zero', start_s: 0, end_s: 0, wall_s: 0, exit: 0, parent: null },
      { id: 'tiny-first', start_s: 0, end_s: 0.5, wall_s: 0.5, exit: 0, parent: null },
      { id: 'main', start_s: 0, end_s: 60, wall_s: 60, exit: 0, parent: null },
      { id: 'other', start_s: 60, end_s: 100, wall_s: 40, exit: 0, parent: null },
      { id: 'main-kid', start_s: 1, end_s: 2, wall_s: 1, exit: 0, parent: 'main' },
      { id: 'zero-kid', start_s: 0, end_s: 0, wall_s: 0, exit: 0, parent: 'zero' },
    ],
  };
  const layout = computePhaseLayout(parsePhaseTimeline(JSON.stringify(cold)));
  assert.equal(layout.lanes, 2);
  const byId = new Map(layout.topPhases.map(n => [n.id, n]));
  assert.equal(byId.get('main').lane, 0, 'longest phase at the shared start time owns L1');
  assert.equal(byId.get('zero').lane, 1, 'short same-start phases fall behind the main phase');
  assert.equal(byId.get('tiny-first').lane, 1);
  assert.equal(byId.get('other').lane, 0, 'serial phase after main reuses L1');
  assert.deepEqual(layout.nestedPhases.map(n => n.id), ['main-kid', 'zero-kid'], 'nested children follow their root lane order');
  const html = renderPhaseTimeline(JSON.stringify(cold));
  assert.match(html, /class="pt-bar pt-zero pt-narrow"[^>]*data-phase-id="zero"/);
  assert.match(html, /class="pt-bar pt-narrow"[^>]*data-phase-id="tiny-first"/);
  assert.match(html, /class="pt-bar"[^>]*data-phase-id="main"/);
  assert.match(html, /class="pt-details"><summary>All phases \(6\)<\/summary>/);
  const firstRow = html.match(/class="pt-list-row[^"]*" data-phase-ref="([^"]+)"/);
  assert.equal(firstRow && firstRow[1], 'main', 'phase list is ordered by lane so L1 leads');
  assert.ok(html.indexOf('data-child-parent="main"') < html.indexOf('data-child-parent="zero"'), 'child rows follow L1 before L2');
  assert.match(html, /class="pt-bar[^"]*pt-narrow"[^>]*data-phase-id="tiny-first"[^>]*><span class="pt-bar-txt">/);
  assert.match(html, /style="left:min\(0%, calc\(100% - 2px\)\);width:0\.5%"[^>]*data-phase-id="tiny-first"/);
  assert.match(html, /class="pt-hit" aria-hidden="true" style="left:0%;width:1%"/, 'narrow bar gets a track-relative hover target');
  assert.match(html, /class="pt-hit" aria-hidden="true" style="left:0%;width:0\.75%"[^>]*data-pt-tip="[^"]*zero/, 'shared-start zero tick also gets a hit target');
  const edgeHtml = renderPhaseTimeline(JSON.stringify({
    title: 'edge', outer_wall_s: 10,
    phases: [{ id: 'end-tick', start_s: 10, end_s: 10, wall_s: 0, exit: 0, parent: null }],
  }));
  assert.match(edgeHtml, /class="pt-bar pt-zero pt-narrow" style="left:min\(100%, calc\(100% - 2px\)\);width:0%"/, 'a zero tick at the outer wall stays inside the track');
  assert.match(edgeHtml, /class="pt-hit" aria-hidden="true" style="left:99\.25%;width:0\.75%"/);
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

  const autoDetected = fmtBody('```text\n' + JSON.stringify(PHASES_118491) + '\n```');
  assert.match(autoDetected, /class="phase-timeline"/);
  assert.doesNotMatch(autoDetected, /class="aui-json"/);
  assert.deepEqual(lintRenderedMarkdown(autoDetected), []);

  const plainJson = fmtBody('```text\n{"alpha":1,"beta":2}\n```');
  assert.doesNotMatch(plainJson, /class="phase-timeline"/);
  assert.match(plainJson, /class="aui-json"/);

  const extraKeys = fmtBody('```text\n{"phases":[{"id":"x","start_s":0,"end_s":1}],"extra":"field"}\n```');
  assert.doesNotMatch(extraKeys, /class="phase-timeline"/, 'unrelated JSON keeps its lossless tree');
  assert.match(extraKeys, /class="aui-json"/);

  const invalidEntry = fmtBody('```text\n' + JSON.stringify({
    title: 'x',
    phases: [{ id: 'ok', start_s: 0, end_s: 1 }, { id: '', start_s: 2, end_s: 3 }],
  }) + '\n```');
  assert.doesNotMatch(invalidEntry, /class="phase-timeline"/, 'a partial payload must not drop invalid phases');
  assert.match(invalidEntry, /class="aui-json"/);

  const malformed = [
    { title: 'x', phases: [{ id: 'a', start_s: 5, end_s: 1 }] },
    { title: 'x', phases: [{ id: 'a', start_s: 0, end_s: 1, wall_s: -1 }] },
    { title: 'x', phases: [{ id: 'a', start_s: 0, end_s: 1, exit: 0.5 }] },
    { title: 'x', phases: [{ id: 'a', start_s: 0, end_s: 1 }, { id: 'a', start_s: 2, end_s: 3 }] },
    { title: 'x', phases: [{ id: 'a', start_s: 0, end_s: 1, parent: 'b' }, { id: 'b', start_s: 0, end_s: 1, parent: 'a' }] },
  ];
  for (const payload of malformed) {
    const html = fmtBody('```text\n' + JSON.stringify(payload) + '\n```');
    assert.doesNotMatch(html, /class="phase-timeline"/, 'malformed payload keeps the lossless JSON tree');
    assert.match(html, /class="aui-json"/);
  }

  const explicitMalformed = fmtBody('```relay-phases\n' + JSON.stringify({ title: 'x', phases: [{ id: 'a', start_s: 5, end_s: 1 }] }) + '\n```');
  assert.doesNotMatch(explicitMalformed, /class="phase-timeline"/, 'explicit fence rejects the same malformed payload');

  const dangling = JSON.stringify({
    title: 'dangling', phases: [{ id: 'a', start_s: 0, end_s: 1, wall_s: 1, exit: 0, parent: 'missing' }],
  });
  assert.match(fmtBody('```relay-phases\n' + dangling + '\n```'), /class="phase-timeline"/);
  assert.match(fmtBody('```text\n' + dangling + '\n```'), /class="phase-timeline"/, 'dangling parents route the same in both fences');

  const bare = fmtBody(JSON.stringify(PHASES_118491));
  assert.match(bare, /class="phase-timeline"/);
  assert.doesNotMatch(bare, /class="aui-json"/);
  assert.deepEqual(lintRenderedMarkdown(bare), []);

  const mixed = ('Long narrative paragraph about the build and its phases. '.repeat(8))
    + '\n\n' + JSON.stringify(PHASES_118491) + '\n\nOutro line.';
  const mixedHtml = fmtBody(mixed);
  assert.match(mixedHtml, /class="phase-timeline"/, 'mixed prose still routes the bare phase payload');
  assert.deepEqual(lintRenderedMarkdown(mixedHtml), []);

  assert.match(fmtBody('## Phases\n' + JSON.stringify(PHASES_118491)), /class="phase-timeline"/, 'payload after a heading routes');
  assert.match(fmtBody('Output:\n' + JSON.stringify(PHASES_118491)), /class="phase-timeline"/, 'payload after a label line routes');

  const inline = 'The payload `' + JSON.stringify({ phases: [{ id: 'a', start_s: 0, end_s: 1 }] }) + '` is valid.';
  const inlineHtml = fmtBody(inline);
  assert.doesNotMatch(inlineHtml, /class="phase-timeline"/, 'inline code keeps phase JSON as code');
  assert.match(inlineHtml, /<code[^>]*>.*phases/s);

  const prettyPayload = JSON.stringify(PHASES_118491, null, 2).replace('"run":', '\n"run":');
  assert.match(fmtBody('## Phases\n' + prettyPayload), /class="phase-timeline"/, 'pretty payload with blank lines routes');
  const repeated = JSON.stringify(SYNTHETIC) + '\n' + JSON.stringify(SYNTHETIC);
  const repeatedHtml = fmtBody(repeated);
  assert.equal((repeatedHtml.match(/class="phase-timeline"/g) || []).length, 2, 'adjacent bare payloads both render');

  const nestedArray = '[\n  ' + JSON.stringify(SYNTHETIC) + '\n]';
  const nestedHtml = fmtBody('```text\n' + nestedArray + '\n```');
  assert.doesNotMatch(nestedHtml, /class="phase-timeline"/, 'nested JSON array object is not extracted');
  const bareWrapper = 'Result:\n{ "wrapper":\n' + JSON.stringify(SYNTHETIC) + '\n}';
  const bareWrapperHtml = fmtBody(bareWrapper);
  assert.doesNotMatch(bareWrapperHtml, /class="phase-timeline"/, 'nested bare JSON object is not extracted');

  const terminalWords = fmtBody(JSON.stringify({
    title: 'done', run: 'ok', outer_wall_s: 10,
    phases: [{ id: 'ok-phase', start_s: 0, end_s: 5, wall_s: 5, exit: 0, parent: null }],
  }));
  assert.match(terminalWords, /class="phase-timeline"/);
  assert.doesNotMatch(terminalWords, /aui-terminal/, 'structured phase JSON is not a terminal prose outcome');
});

test('invalid relay-phases JSON falls back to the existing code block without page errors', () => {
  const html = fmtBody('## Bad block\n\n```relay-phases\n{this is not json\n```');
  assert.ok(!html.includes('phase-timeline'));
  assert.match(html, /class="code"/);
  assert.match(html, /data-code="/);
  assert.ok(html.includes('this is not json'));
  assert.deepEqual(lintRenderedMarkdown(html), []);
});
