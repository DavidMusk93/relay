import test from 'node:test';
import assert from 'node:assert/strict';
import { applyMarkdownAction, compareSortText, markdownTableText, parseSortValue } from '../dist/lib/interact.js';

test('composer markdown actions wrap selection or insert placeholders with caret inside', () => {
  const bold = applyMarkdownAction('fix build', 0, 3, 'bold');
  assert.equal(bold.value, '**fix** build');
  assert.equal(bold.value.slice(bold.start, bold.end), 'fix');
  const emptyBold = applyMarkdownAction('', 0, 0, 'bold');
  assert.equal(emptyBold.value, '**bold**');
  assert.deepEqual([emptyBold.start, emptyBold.end], [2, 6]);
  const code = applyMarkdownAction('run make test', 0, 0, 'code');
  assert.equal(code.value, '`code`run make test');
  const multiCode = applyMarkdownAction('line1\nline2', 0, 11, 'code');
  assert.equal(multiCode.value, '```\nline1\nline2\n```');
});

test('line prefix actions transform touched lines and preserve selection', () => {
  const list = applyMarkdownAction('one\ntwo\nthree', 0, 7, 'list');
  assert.equal(list.value, '- one\n- two\nthree');
  const check = applyMarkdownAction('- old\nnext', 0, 5, 'checklist');
  assert.equal(check.value, '- [ ] old\nnext');
  const quote = applyMarkdownAction('a\nb', 0, 3, 'quote');
  assert.equal(quote.value, '> a\n> b');
  const head = applyMarkdownAction('Title\nbody', 0, 5, 'heading');
  assert.equal(head.value, '## Title\nbody');
});

test('table sorting compares numbers with units and falls back to text', () => {
  assert.deepEqual(parseSortValue('1,234 ms'), { kind: 'num', value: 1234 });
  assert.equal(compareSortText('25 ms', '7 ms'), 1);
  assert.equal(compareSortText('25 ms', '7 ms', 'descending'), -1);
  assert.equal(compareSortText('PASS', 'FAIL'), 1);
  assert.equal(compareSortText('', '7'), 1, 'missing values sort last');
});

test('markdownTableText builds a copyable GFM table with escaped pipes', () => {
  const md = markdownTableText([['name', 'status'], ['a|b', 'PASS'], ['c']]);
  assert.equal(md, '| name | status |\n| --- | --- |\n| a\\|b | PASS |\n| c |  |');
});
