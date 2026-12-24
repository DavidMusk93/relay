import test from 'node:test';
import assert from 'node:assert/strict';
import {
  parseDirectiveNote,
  splitDirectiveLine,
  renderDirectivePill,
  resolveEscalationMessageId,
} from '../dist/lib/directives.js';
import { fmtBody, mdBlock, lintRenderedMarkdown } from '../dist/lib/markdown.js';

/* Regression #35562: `escalating review -> @opencode (depth 1)` rendered as raw
 * prose while `dispatched @x (depth N, message #M)` rendered as a jump pill.
 * Both families now share one grammar, one pill shape, and one jump affordance. */

test('dispatch note parses into a jumpable pill', () => {
  const note = parseDirectiveNote('dispatched @flowkit (depth 1, message #13235)');
  assert.deepEqual({ ...note, raw: undefined }, {
    kind: 'dispatch', target: '@flowkit', depth: 1, messageId: 13235, tier: '', raw: undefined,
  });
  const html = renderDirectivePill(note);
  assert.match(html, new RegExp('^<button type="button" class="meta-pill dispatch-pill" data-note-kind="dispatch" data-open="13235"'));
  assert.match(html, /delegate @flowkit · #13235/);
});

test('present-tense escalation note parses and renders the same pill shape', () => {
  const note = parseDirectiveNote('escalating review -> @opencode (depth 1)');
  assert.equal(note.kind, 'escalation');
  assert.equal(note.target, '@opencode');
  assert.equal(note.tier, 'review');
  assert.equal(note.depth, 1);
  assert.equal(note.messageId, 0);
  const html = renderDirectivePill(note);
  assert.match(html, new RegExp('^<span class="meta-pill esc-pill" data-note-kind="escalation"'));
  assert.match(html, /review @opencode · depth 1/);
  assert.match(html, new RegExp('title="Review escalated to @opencode \\(depth 1\\)"'));
});

test('escalation and dispatch pills share icon-slot, verb, target, and reference layout', () => {
  const skeleton = (note, cls, verb) => {
    const html = renderDirectivePill(parseDirectiveNote(note));
    assert.ok(html.includes(`class="meta-pill ${cls}"`), `${note} keeps its family class`);
    assert.ok(html.includes('data-open="9001"'), `${note} must be jumpable`);
    assert.match(html, new RegExp('<span class="dp-dir">.</span> ' + verb + ' @se · #9001'));
    // The only differences allowed between the families are the family class,
    // the icon glyph, and the verb; everything else must stay byte-identical.
    return html
      .replace(/ (dispatch|esc)-pill/, ' pill')
      .replace(new RegExp('data-note-kind="\\w+"'), 'data-note-kind="kind"')
      .replace(new RegExp('title="[^"]*"'), 'title="t"')
      .replace(/>[^<]<\/span> \w+ @se/, '>ICON</span> VERB @se');
  };
  assert.equal(
    skeleton('dispatched @se (depth 2, message #9001)', 'dispatch-pill', 'delegate'),
    skeleton('escalated review -> @se (depth 2, message #9001)', 'esc-pill', 'review'),
    'delegation and escalation pills must be structurally identical',
  );
});

test('past-tense, unicode-arrow, and tiered escalation spellings all parse', () => {
  for (const line of [
    'escalated review -> @sota (depth 3, message #40001)',
    'escalating review → @sota (depth 3, message #40001)',
    'escalated -> @sota (depth 3, message #40001)',
    'escalating sota => @sota (depth 3, message #40001)',
  ]) {
    const note = parseDirectiveNote(line);
    assert.ok(note, `${line} must parse`);
    assert.equal(note.kind, 'escalation');
    assert.equal(note.target, '@sota');
    assert.equal(note.messageId, 40001);
  }
});

test('bookkeeping notes and prose are not directives', () => {
  for (const line of [
    'escalation skipped: thread #25007 reached auto-review budget (3/3)',
    'escalating review of the storage engine is still open',
    'dispatched @fd to look at it',
    'contract: 2/3 closed',
  ]) {
    assert.equal(parseDirectiveNote(line), null, `${line} must stay prose`);
  }
});

test('#35562 message opener splits into address, pill, and trailing prose', () => {
  const body = '@opendesign escalating review -> @opencode (depth 1) fe 的markdown 渲染escalating 没有与dispatch 对齐，强化相关lint，部署fe';
  const line = splitDirectiveLine(body);
  assert.equal(line.prefix, '@opendesign');
  assert.equal(line.note.kind, 'escalation');
  assert.equal(line.note.target, '@opencode');
  assert.equal(line.note.depth, 1);
  assert.equal(line.rest, 'fe 的markdown 渲染escalating 没有与dispatch 对齐，强化相关lint，部署fe');
  const html = mdBlock(body);
  assert.match(html, new RegExp('data-note-kind="escalation"'), 'the escalation directive must render as a pill');
  assert.match(html, /@opendesign/, 'the addressed agent stays visible');
  assert.match(html, /强化相关lint/, 'trailing prose survives');
  assert.deepEqual(lintRenderedMarkdown(html), []);
});

test('markdown bodies render both note families as pills, never as prose', () => {
  const html = fmtBody([
    'dispatched @flowkit (depth 1, message #13235)',
    '',
    'escalating review -> @opencode (depth 2)',
    '',
    '- escalated review -> @sota (depth 3, message #40001)',
  ].join('\n'));
  assert.equal((html.match(/data-note-kind="dispatch"/g) || []).length, 1);
  assert.equal((html.match(/data-note-kind="escalation"/g) || []).length, 2);
  assert.match(html, new RegExp('<li><button type="button" class="meta-pill esc-pill"'), 'list items get the pill too');
  assert.deepEqual(lintRenderedMarkdown(html), []);
});

test('render lint flags directives that leaked as raw prose', () => {
  const leakedEscalation = lintRenderedMarkdown('<p>escalating review -&gt; @opencode (depth 1)</p>');
  assert.ok(leakedEscalation.some(e => e.includes('unrendered relay directive')), `got ${leakedEscalation}`);
  const leakedDispatch = lintRenderedMarkdown('<ul><li>dispatched @fd (depth 2, message #77)</li></ul>');
  assert.ok(leakedDispatch.some(e => e.includes('unrendered relay directive')), `got ${leakedDispatch}`);
  const rendered = lintRenderedMarkdown('<p><span class="meta-pill esc-pill" data-note-kind="escalation"><span class="dp-dir">⚑</span> review @opencode · depth 1</span></p>');
  assert.deepEqual(rendered, [], 'a rendered pill is not a leak');
});

test('resolveEscalationMessageId links the review reply so the pill can jump', () => {
  const messages = [
    { id: 500, to: ['@opendesign'], kind: 'task', reply_to: 0 },
    { id: 501, to: ['@lead'], kind: 'report', from: 'opendesign', reply_to: 500 },
    { id: 502, to: ['@opencode'], kind: 'task', from: 'opendesign', reply_to: 501 },
    { id: 503, to: ['@opencode'], kind: 'review', from: 'opendesign', reply_to: 501 },
    { id: 504, to: ['@se'], kind: 'review', from: 'opendesign', reply_to: 501 },
  ];
  assert.equal(resolveEscalationMessageId(501, '@opencode', messages), 503);
  assert.equal(resolveEscalationMessageId(501, '@se', messages), 504, 'per-target resolution');
  assert.equal(resolveEscalationMessageId(501, '@velox', messages), 0, 'unknown target has no jump');
  assert.equal(resolveEscalationMessageId(500, '@opencode', messages), 0, 'only direct replies of the report count');
  assert.equal(resolveEscalationMessageId(501, '@opencode', null), 0, 'missing message list is safe');
});

test('escalation pill jumps to the resolved review request', () => {
  const note = parseDirectiveNote('escalating review -> @opencode (depth 1)');
  const mid = resolveEscalationMessageId(501, note.target, [
    { id: 503, to: ['@opencode'], kind: 'review', reply_to: 501 },
  ]);
  const html = renderDirectivePill({ ...note, messageId: mid });
  assert.match(html, new RegExp('^<button type="button" class="meta-pill esc-pill" data-note-kind="escalation" data-open="503"'));
  assert.match(html, /review @opencode · #503/);
});
