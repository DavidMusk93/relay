import test from 'node:test';
import assert from 'node:assert/strict';
import { fmtBody, mdBlock, codeStore } from '../dist/lib/markdown.js';

test('paragraphs, headings, lists and quotes', () => {
  const html = mdBlock('## Title\n\npara one\nline two\n\n- a\n- b\n\n1. one\n2. two\n\n> quote\n\n---');
  assert.match(html, /<h2>Title<\/h2>/);
  assert.match(html, /<p>para one<br>line two<\/p>/);
  assert.match(html, /<ul><li>a<\/li><li>b<\/li><\/ul>/);
  assert.match(html, /<ol><li>one<\/li><li>two<\/li><\/ol>/);
  assert.match(html, /<blockquote>quote<\/blockquote>/);
  assert.match(html, /<hr>/);
});

test('a bold-only line is a heading', () => {
  assert.match(mdBlock('**Findings**\n\n- x'), /<h4>Findings<\/h4>/);
});

test('pipe tables render as tables with inline markdown in cells', () => {
  const html = mdBlock('| case | result |\n| --- | :---: |\n| **model** | `pass` |\n| mTLS | fail |');
  assert.match(html, /<div class="md-table"><table><thead><tr><th>case<\/th><th>result<\/th><\/tr><\/thead>/);
  assert.match(html, /<td><strong>model<\/strong><\/td><td><code>pass<\/code><\/td>/);
  assert.match(html, /<td>mTLS<\/td><td>fail<\/td>/);
});

test('fenced code keeps the text and is copyable through codeStore', () => {
  const html = fmtBody('before\n\n```bash\nmake test\n```\n\nafter');
  const m = html.match(/data-code="(c\d+)"/);
  assert.ok(m, 'copy button has a code id');
  assert.equal(codeStore.get(m[1]), 'make test');
  assert.match(html, /<figcaption><span>bash<\/span>/);
  assert.match(html, /<code>make test<\/code>/);
});

test('a diff fence colours added and removed lines', () => {
  const html = fmtBody('```diff\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n```');
  assert.match(html, /class="code diff"/);
  assert.match(html, /<span class="diff-del">-old<\/span>/);
  assert.match(html, /<span class="diff-add">\+new<\/span>/);
  assert.match(html, /<span class="diff-hunk">@@ -1 \+1 @@<\/span>/);
});

test('URLs and group/repo!iid become links', () => {
  const html = mdBlock('see https://example.com/a?b=1 and tide/velox!255 now');
  assert.match(html, /<a class="md-link" href="https:\/\/example\.com\/a\?b=1" target="_blank" rel="noopener noreferrer">/);
  assert.match(html, /href="https:\/\/code\.byted\.org\/tide\/velox\/-\/merge_requests\/255"/);
});

test('inline code that looks like a path is a copyable chip; other code is plain', () => {
  const html = mdBlock('edit `scripts/relay_ops.py` and `CDN_OK`');
  assert.match(html, /<code class="path" data-copy-path="scripts\/relay_ops\.py"/);
  assert.match(html, /<code>CDN_OK<\/code>/);
});

test('inline code protects its content from links and bold', () => {
  const html = mdBlock('`https://example.com/x` and `**not bold**`');
  assert.doesNotMatch(html, /<a class="md-link"/);
  assert.doesNotMatch(html, /<strong>/);
  assert.match(html, /<code class="path" data-copy-path="https:\/\/example.com\/x"|<code>https:\/\/example.com\/x<\/code>/);
});

test('mentions and channels become mention spans, hostile html is escaped', () => {
  const html = mdBlock('ping @se in #byte-devops <script>alert(1)</script>');
  assert.match(html, /<span class="mention" data-m="@se">@se<\/span>/);
  assert.match(html, /<span class="mention" data-m="#byte-devops">#byte-devops<\/span>/);
  assert.doesNotMatch(html, /<script>/);
  assert.match(html, /&lt;script&gt;/);
});
