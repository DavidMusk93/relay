import test from 'node:test';
import assert from 'node:assert/strict';
import { parseProgress, merge, parseEvents, phaseOf, signalBars } from '../dist/lib/trace.js';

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
