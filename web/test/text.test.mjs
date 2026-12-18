import test from 'node:test';
import assert from 'node:assert/strict';
import { esc, initials, utf8Bytes, relTime, hue, oneLine, plainTitle, clip } from '../dist/lib/text.js';

test('esc handles the five HTML characters and nullish input', () => {
  assert.equal(esc('<a href="x">&\'</a>'), '&lt;a href=&quot;x&quot;&gt;&amp;&#39;&lt;/a&gt;');
  assert.equal(esc(null), '');
  assert.equal(esc(undefined), '');
});

test('initials takes two letters from the name', () => {
  assert.equal(initials('se'), 'S');
  assert.equal(initials('pi-od'), 'PO');
  assert.equal(initials('fringedb.db'), 'FD');
  assert.equal(initials(''), '?');
});

test('utf8Bytes counts bytes, not code points', () => {
  assert.equal(utf8Bytes('abc'), 3);
  assert.equal(utf8Bytes('中文'), 6);
});

test('relTime buckets seconds, minutes, hours and days', () => {
  const now = Date.now();
  assert.equal(relTime(0), '');
  assert.equal(relTime(now - 30_000), '30s');
  assert.equal(relTime(now - 10 * 60_000), '10m');
  assert.equal(relTime(now - 5 * 3600_000), '5h');
  assert.equal(relTime(now - 3 * 86400_000), '3d');
});

test('hue is stable and sticky for lead and system', () => {
  assert.equal(hue('lead'), '#ff4a00');
  assert.equal(hue('system'), '#c42b1c');
  assert.equal(hue('se'), hue('se'));
  assert.match(hue('velox'), /^#[0-9a-f]{6}$/);
});

test('oneLine flattens whitespace and clips with an ellipsis', () => {
  assert.equal(oneLine(' a\n\tb   c ', 40), 'a b c');
  assert.equal(oneLine('abcdef', 3), 'abc…');
});

test('plainTitle strips light markdown markers', () => {
  assert.equal(plainTitle('## **Findings** on `web/app.ts`', 80), 'Findings on web/app.ts');
});

test('clip marks the truncation', () => {
  assert.equal(clip('short', 20), 'short');
  assert.equal(clip('0123456789', 4), '0123\n…[truncated 6 chars]');
});
