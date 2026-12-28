import test from 'node:test';
import assert from 'node:assert/strict';
import {
  composerHistoryKey,
  normalizeComposerHistory,
  pushComposerHistory,
  stepComposerHistory,
  LIVE_DRAFT_INDEX,
} from '../dist/lib/composer-history.js';

test('composer history binds to addressed agents and falls back to the room', () => {
  assert.equal(composerHistoryKey(['@qe'], '#chatroom'), '@qe');
  assert.equal(composerHistoryKey(['@b', '@a', '@a'], '#chatroom'), '@a,@b');
  assert.equal(composerHistoryKey([], '#chatroom'), '#chatroom');
  assert.equal(composerHistoryKey([], ''), 'channel');
});

test('pushComposerHistory dedupes, bounds, and keeps targets independent', () => {
  let map = {};
  for (let i = 0; i < 60; i++) map = pushComposerHistory(map, '@qe', `task ${i}`);
  assert.equal(map['@qe'].length, 50);
  assert.equal(map['@qe'][0], 'task 10');
  assert.equal(map['@qe'][49], 'task 59');
  map = pushComposerHistory(map, '@qe', 'task 30');
  assert.equal(map['@qe'][49], 'task 30');
  assert.equal(map['@qe'].length, 50);
  map = pushComposerHistory(map, '@fd', 'review this');
  assert.deepEqual(map['@fd'], ['review this']);
  assert.equal(pushComposerHistory(map, '@fd', '   '), map);
});

test('normalizeComposerHistory drops invalid entries and trims old overflow', () => {
  const raw = {
    '@qe': [' a ', '', 'b', null],
    '@fd': 'not-an-array',
    '#chatroom': Array.from({ length: 60 }, (_, i) => `m${i}`),
  };
  const map = normalizeComposerHistory(raw);
  assert.deepEqual(map['@qe'], ['a', 'b']);
  assert.equal(map['@fd'], undefined);
  assert.equal(map['#chatroom'].length, 50);
  assert.equal(map['#chatroom'][0], 'm10');
  assert.deepEqual(normalizeComposerHistory(null), {});
});

test('stepComposerHistory recalls newest first, clamps edges, and restores the draft', () => {
  const entries = ['first', 'second', 'third'];
  let cursor = { index: LIVE_DRAFT_INDEX, draft: 'in progress' };

  let r = stepComposerHistory(entries, cursor, 'down');
  assert.equal(r.value, null, 'down from live draft is not handled');

  r = stepComposerHistory(entries, cursor, 'up');
  assert.equal(r.value, 'third');
  assert.deepEqual(r.cursor, { index: 2, draft: 'in progress' });

  r = stepComposerHistory(entries, r.cursor, 'up');
  assert.equal(r.value, 'second');
  r = stepComposerHistory(entries, r.cursor, 'up');
  assert.equal(r.value, 'first');
  r = stepComposerHistory(entries, r.cursor, 'up');
  assert.equal(r.value, 'first', 'top edge stays on oldest entry');

  r = stepComposerHistory(entries, r.cursor, 'down');
  assert.equal(r.value, 'second');
  r = stepComposerHistory(entries, r.cursor, 'down');
  assert.equal(r.value, 'third');
  r = stepComposerHistory(entries, r.cursor, 'down');
  assert.equal(r.value, 'in progress', 'down past newest restores the live draft');
  assert.equal(r.cursor.index, LIVE_DRAFT_INDEX);

  r = stepComposerHistory([], r.cursor, 'up');
  assert.equal(r.value, null);
});
