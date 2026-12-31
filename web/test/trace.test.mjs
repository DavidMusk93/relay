import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseProgress, merge, parseEvents, phaseOf, signalBars, summarizeActivity } from '../dist/lib/trace.js';

test('parseProgress reads the header and returns the trace lines', () => {
  const p = parseProgress('#42 · 132s · turn 4 · bash make test\n+0s runner started');
  assert.equal(p.secs, 132);
  assert.equal(p.status, 'turn 4 · bash make test');
  assert.deepEqual(p.lines, ['+0s runner started']);
  const legacy = parseProgress('#7 (12s) — writing');
  assert.equal(legacy.secs, 12);
  assert.equal(legacy.status, 'writing');
});

test('merge overlaps the tail of the previous trace with the next one', () => {
  assert.deepEqual(merge(['a', 'b'], ['b', 'c']), ['a', 'b', 'c']);
  assert.deepEqual(merge([], ['x']), ['x']);
  assert.deepEqual(merge(['a'], ['z']), ['a', 'z']);
  assert.deepEqual(merge(['a', 'a'], ['a']), ['a', 'a']);
});

test('parseEvents maps the trace grammar to typed events', () => {
  const evs = parseEvents([
    '+0s -> bash · make test',
    '+1s <- bash ok 1.2s · 64/64 passed',
    '+1s | line one',
    '+2s ± - old',
    '+2s ± + new',
    '+3s >> text one',
    '+3s >> text two',
    '+4s :: usage in 1k out 10',
    '+5s !! warning here',
    '+6s note without a tag',
  ]);
  assert.deepEqual(evs.map(e => e.kind), ['tool', 'text', 'meta', 'warn', 'raw']);
  const tool = evs[0];
  assert.equal(tool.name, 'bash');
  assert.equal(tool.detail, 'make test');
  assert.match(tool.result, /bash ok 1\.2s/);
  assert.deepEqual(tool.out, ['line one']);
  assert.deepEqual(tool.diff, ['- old', '+ new']);
  assert.deepEqual(evs[1].lines, ['text one', 'text two']);
  assert.equal(evs[2].text, 'usage in 1k out 10');
});

test('output lines after a result belong to the tool that produced them', () => {
  const evs = parseEvents(['+0s -> bash · ls', '+1s <- bash ok 1ms · total 4', '+1s | a.txt', '+2s >> later text', '+3s | orphan line']);
  assert.equal(evs[0].kind, 'tool');
  assert.deepEqual(evs[0].out, ['a.txt']);
  assert.equal(evs[1].kind, 'text');
  assert.equal(evs[2].kind, 'out');
});

test('phaseOf maps status text', () => {
  assert.equal(phaseOf('turn 1 · writing (12 chars)'), 'writing');
  assert.equal(phaseOf('finished bash'), 'done');
  assert.equal(phaseOf('turn 1 · waiting on runner'), 'stalled');
  assert.equal(phaseOf('something else'), 'working');
});

test('signalBars draws 24 buckets', () => {
  const html = signalBars(['+0s a', '+5s b', '+10s c']);
  assert.equal((html.match(/<i /g) || []).length, 24);
  assert.match(html, /class="on"/);
});

test('summarizeActivity extracts stage, changed files, and test/lint checks', () => {
  const evs = parseEvents([
    '+1s -> edit · rs/relay-loop/src/main.rs',
    '+1s ± - old',
    '+1s ± + new1',
    '+1s ± + new2',
    '+2s -> bash · cargo test --offline',
    '+3s <- bash ok 420ms',
    '+4s -> bash · code-lint check src/a.rs',
    '+5s <- bash failed 80ms',
  ]);
  const s = summarizeActivity(evs);
  assert.equal(s.stage, 'Testing');
  assert.equal(s.files.length, 1);
  assert.equal(s.files[0].path, 'rs/relay-loop/src/main.rs');
  assert.equal(s.files[0].adds, 2);
  assert.equal(s.files[0].dels, 1);
  assert.equal(s.checks.length, 2);
  assert.equal(s.checks[0].ok, true);
  assert.equal(s.checks[0].dur, '420ms');
  assert.equal(s.checks[1].ok, false);
});

test('parseEvents matches parallel tool calls to their own results in order', () => {
  const evs = parseEvents([
    '+10s -> nowledge-mem.memory_search · query A',
    '+10s -> nowledge-mem.memory_search · query B',
    '+12s <- nowledge-mem.memory_search ok 2.0s · res A',
    '+12s | out A',
    '+15s <- nowledge-mem.memory_search ok 5.0s · res B',
    '+15s | out B',
    '+16s >> Next step commentary',
    '+17s -> bash · ls',
    '+18s <- bash ok 10ms · file.txt',
  ]);
  assert.deepEqual(evs.map(e => e.kind), ['tool', 'tool', 'text', 'tool']);
  assert.equal(evs[0].detail, 'query A');
  assert.deepEqual(evs[0].out, ['out A']);
  assert.equal(evs[1].detail, 'query B');
  assert.deepEqual(evs[1].out, ['out B']);
  assert.deepEqual(evs[2].lines, ['Next step commentary']);
  assert.equal(evs[3].name, 'bash');
});

// --- live UI parallel timing: spans, lanes, fallback, lineage -----------------

import {
  buildTraceTimeline,
  summarizeTraceSpan,
  traceGanttHtml,
  traceSpanLabel,
  traceLaneChip,
  buildLineageTimeline,
  lineageFlowHtml,
  lineageEdgeRelation,
  formatSpanDuration,
} from '../dist/lib/trace.js';

test('parallel overlapping tools render in separate gantt lanes with [t,endT] durations', () => {
  const evs = parseEvents([
    '+10s -> nowledge-mem.memory_search · query A',
    '+10s -> nowledge-mem.memory_search · query B',
    '+12s <- nowledge-mem.memory_search ok 2.0s · res A',
    '+15s <- nowledge-mem.memory_search ok 5.0s · res B',
    '+16s >> done',
  ]);
  const tl = buildTraceTimeline(evs, { secs: 16 });
  assert.equal(tl.lanes, 2);
  assert.equal(tl.parallel, true);
  assert.equal(tl.end, 16);
  assert.equal(tl.busy, 7);
  const tools = tl.spans.filter(s => s.kind === 'tool');
  assert.deepEqual(tools.map(s => [s.start, s.end, s.duration, s.lane]), [[10, 12, 2, 0], [10, 15, 5, 1]]);
  assert.equal(traceSpanLabel(tools[0]), '[10s→12s] · 2s');
  assert.equal(traceSpanLabel(tools[1]), '[10s→15s] · 5s');

  const html = traceGanttHtml(evs, { secs: 16 });
  assert.match(html, /class="trace-gantt parallel"/);
  assert.match(html, /data-gantt-lanes="2"/);
  assert.match(html, /class="tg-lane" data-lane="0"/);
  assert.match(html, /class="tg-lane" data-lane="1"/);
  assert.match(html, /data-start="10" data-end="15" data-duration="5" data-lane="1"/);
  assert.match(html, /left:62\.5%/);
  assert.match(html, /data-marks="1"/);
  assert.match(html, /<span class="tg-bar-txt">nowledge-mem\.memory_search<\/span>/);
});

test('narrow gantt/flow bars keep exact time geometry instead of padding-inflated overlap', () => {
  const events = [
    { kind: 'tool', t: 0, endT: 0.05, name: 'tiny' },
    { kind: 'tool', t: 0.05, endT: 5, name: 'long' },
  ];
  const gantt = traceGanttHtml(events, { secs: 5 });
  assert.match(gantt, /class="tg-bar st-done tg-narrow"/);
  assert.match(gantt, /<span class="tg-bar-txt">tiny<\/span>/);
  assert.match(gantt, /class="tg-bar st-done tg-narrow" style="left:min\(0%, calc\(100% - 2px\)\);width:1%"/);
  assert.match(gantt, /class="tg-bar st-done tg-narrow"[^>]*aria-label="tiny · \[0s→0\.05s\]/);
  assert.match(gantt, /class="tg-bar st-done tg-narrow"[^>]*tabindex="0" role="img"/);
  const lt = buildLineageTimeline([
    { id: 1, agent: 'a', status: 'done', ts: 1_000_000, secs: 5 },
    { id: 2, agent: 'b', status: 'done', ts: 1_005_000, secs: 0.01 },
  ]);
  const flow = lineageFlowHtml(lt);
  assert.match(flow, /class="dg-flow-txt">#1 @a<\/span>/);
  assert.match(flow, /class="dg-flow-bar st-done dg-narrow"[^>]*data-open="2"[^>]*style="left:min\(99\.8%, calc\(100% - 2px\)\);width:0\.2%"/);
  assert.match(flow, /data-open="2"[^>]*aria-label="#2 @b/);
  const css = fs.readFileSync(path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'style.css'), 'utf8');
  assert.match(css, /\.tg-bar\{[^}]*padding:0[;}]/);
  assert.match(css, /\.tg-bar-txt\{[^}]*padding:0 4px/);
  assert.match(css, /\.tg-bar\.tg-narrow\{[^}]*min-width:2px/);
  assert.match(css, /\.tg-bar\.tg-narrow \.tg-bar-txt\{display:none\}/);
  assert.match(css, /\.dg-flow-bar\{[^}]*padding:0[;}]/);
  assert.match(css, /\.dg-flow-txt\{[^}]*padding:0 4px/);
  assert.match(css, /\.dg-flow-bar\.dg-narrow\{[^}]*min-width:2px/);
  assert.match(css, /\.dg-flow-bar\.dg-narrow \.dg-flow-txt\{display:none\}/);
});

test('parallel gantt meta reports active time vs wall overlap and run header lane chip', () => {
  const evs = parseEvents([
    '+1s -> nowledge-mem.memory_search · query alpha',
    '+1s -> nowledge-mem.memory_search · query beta',
    '+2s -> bash · make test',
    '+4s <- nowledge-mem.memory_search ok 3s · alpha hit',
    '+6s <- nowledge-mem.memory_search ok 5s · beta hit',
    '+8s <- bash ok 6s · 64/64 seeds passed',
    '+12s >> done',
  ]);
  const tl = buildTraceTimeline(evs, { secs: 20, live: true });
  assert.equal(tl.lanes, 3);
  assert.equal(tl.busy, 14);
  assert.equal(tl.wall, 20);
  const html = traceGanttHtml(evs, { secs: 20, live: true });
  assert.match(html, /data-gantt-lanes="3"/);
  assert.match(html, /data-gantt-overlap="0"/);
  assert.match(html, /3 lanes/);
  assert.match(html, /active 14s/);
  assert.ok(!/overlap \d/.test(html), 'tool time below wall has no overlap gain');

  // Three parallel tools whose summed duration exceeds wall time.
  const tight = parseEvents([
    '+1s -> a · alpha',
    '+1s -> b · beta',
    '+2s -> c · gamma',
    '+4s <- a ok 3s',
    '+6s <- b ok 5s',
    '+8s <- c ok 6s',
  ]);
  const tightHtml = traceGanttHtml(tight, { secs: 8 });
  assert.match(tightHtml, /data-gantt-overlap="6"/);
  assert.match(tightHtml, /overlap 6s/);
  assert.equal(traceLaneChip(tight, { secs: 8 }), '∥ 3 lanes · active 14s');
  assert.equal(traceLaneChip(parseEvents(['+0s -> bash · one', '+2s <- bash ok 2s']), { secs: 2 }), '');
});

test('missing endT falls back to run elapsed and is marked approximate', () => {
  const live = parseEvents(['+2s -> bash · long job', '+4s | partial output']);
  const tl = buildTraceTimeline(live, { secs: 20, live: true });
  const tool = tl.spans[0];
  assert.equal(tool.start, 2);
  assert.equal(tool.end, 20);
  assert.equal(tool.duration, 18);
  assert.equal(tool.fallback, true);
  assert.equal(tool.state, 'running');
  const html = traceGanttHtml(live, { secs: 20, live: true });
  assert.match(html, /st-running fallback/);
  assert.match(html, /data-endT missing|endT missing/);

  // Without an explicit run secs, fallback still anchors to the newest observed trace timestamp.
  const finished = parseEvents(['+2s -> bash · long job', '+6s >> note']);
  const tl2 = buildTraceTimeline(finished);
  assert.equal(tl2.spans[0].end, 6);
  assert.equal(tl2.spans[0].duration, 4);
  assert.equal(tl2.spans[0].fallback, true);
});

test('single-thread serial tools keep one lane and non-zero completed span telemetry', () => {
  const evs = parseEvents([
    '+0s -> bash · one',
    '+2s <- bash ok 1ms',
    '+2s -> read · file',
    '+5s <- read ok 1ms',
    '+6s >> done',
  ]);
  const tl = buildTraceTimeline(evs, { secs: 6 });
  assert.equal(tl.lanes, 1);
  assert.equal(tl.parallel, false);
  assert.equal(tl.busy, 5);
  const tools = tl.spans.filter(s => s.kind === 'tool');
  assert.deepEqual(tools.map(s => [s.start, s.end, s.lane]), [[0, 2, 0], [2, 5, 0]]);
  const html = traceGanttHtml(evs, { secs: 6 });
  assert.match(html, /data-gantt-lanes="1"/);
  assert.ok(!/data-lane="1"/.test(html), 'serial trace must not emit a second lane');

  // Completed lineage nodes derive duration from trace events instead of returning 0/''.
  const done = summarizeTraceSpan(evs, { secs: 0, live: false });
  assert.equal(done.secs, 6);
  assert.equal(done.dur, '6s');
});

test('lineage timeline expresses distributed spans, parallel lanes, and edge timing relations', () => {
  const lt = buildLineageTimeline([
    { id: 1, agent: 'lead', status: 'done', ts: 1_000_000, secs: 4 },
    { id: 2, agent: 'fd', status: 'done', ts: 1_004_000, secs: 6 },
    { id: 3, agent: 'velox', status: 'done', ts: 1_005_000, secs: 3 },
    { id: 4, agent: 'e2e', status: 'done', ts: 1_012_000, secs: 2 },
  ]);
  assert.equal(lt.lanes, 2);
  assert.equal(lt.maxParallel, 2);
  assert.equal(lt.spanMs, 14000);
  const n2 = lt.byId.get(2);
  const n3 = lt.byId.get(3);
  const n4 = lt.byId.get(4);
  assert.deepEqual(n2.parallelWith, [3]);
  assert.equal(n2.parallel, true);
  assert.equal(n3.parallel, true);
  assert.equal(n4.parallel, false);
  assert.equal(n2.lane, 0);
  assert.equal(n3.lane, 1);
  assert.equal(n2.offsetSec, 4);
  assert.equal(n2.endOffsetSec, 10);
  assert.equal(n2.leftPct, 28.57);
  assert.equal(n2.widthPct, 42.86);
  assert.equal(n4.offsetSec, 12);

  const flow = lineageFlowHtml(lt);
  assert.match(flow, /data-dg-flow="1"/);
  assert.match(flow, /data-dg-lanes="2"/);
  assert.match(flow, /data-open="2" data-dg-node="2" data-dg-lane="0"/);
  assert.match(flow, /data-open="3" data-dg-node="3" data-dg-lane="1"/);
  assert.match(flow, /parallel/);
  assert.match(flow, /class="dg-flow-txt">#2 @fd<\/span>/);

  const par = lineageEdgeRelation(n2, n3);
  assert.equal(par.parallel, true);
  assert.equal(par.overlapSec, 3);
  assert.equal(par.text, '∥ 3s');
  const seq = lineageEdgeRelation(n2, n4);
  assert.equal(seq.parallel, false);
  assert.equal(seq.gapSec, 2);
  assert.equal(seq.text, '+2s');

  // Missing message timestamps fall back to a shared origin without crashing.
  const fallback = buildLineageTimeline([
    { id: 10, agent: 'a', status: 'live', secs: 3 },
    { id: 11, agent: 'b', status: 'live', secs: 4 },
  ]);
  assert.equal(fallback.byId.get(10).startMs, 0);
  assert.equal(fallback.byId.get(11).endMs, 4000);
  assert.equal(fallback.lanes, 2);
});

test('timing helpers handle minute durations, untimed events, and empty lineage', () => {
  assert.equal(formatSpanDuration(125), '2m 5s');
  assert.equal(formatSpanDuration(120), '2m');
  assert.equal(formatSpanDuration(3725), '1h 2m');

  const evs = parseEvents(['untimed line', '+1s -> bash · ok', '+2s <- bash ok']);
  const tl = buildTraceTimeline(evs);
  assert.equal(tl.spans[0].state, 'untimed');
  assert.equal(tl.spans[0].start, null);
  assert.match(traceGanttHtml(evs), /Span timeline/);

  const empty = buildLineageTimeline([]);
  assert.equal(empty.lanes, 0);
  assert.equal(empty.spans.length, 0);
  assert.equal(lineageFlowHtml(empty), '');
});
