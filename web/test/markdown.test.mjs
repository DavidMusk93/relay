import test from 'node:test';
import assert from 'node:assert/strict';
import { fmtBody, mdBlock, codeStore, extractMdPaths, lintRenderedMarkdown, testSummaryChart, detectTerminalOutcome } from '../dist/lib/markdown.js';

test('paragraphs, headings, lists and quotes', () => {
  const html = mdBlock('## Title\n\npara one\nline two\n\n- a\n- b\n\n1. one\n2. two\n\n> quote\n\n---');
  assert.match(html, /<h2>Title<\/h2>/);
  assert.match(html, /<p>para one<br>line two<\/p>/);
  assert.match(html, /<ul><li>a<\/li><li>b<\/li><\/ul>/);
  assert.match(html, /<ol class="md-steps"><li>one<\/li><li>two<\/li><\/ol>/);
  assert.match(html, /<blockquote>quote<\/blockquote>/);
  assert.match(html, /<hr>/);
});

test('a bold-only line is a heading', () => {
  assert.match(mdBlock('**Findings**\n\n- x'), /<h4>Findings<\/h4>/);
});

test('pipe tables render as tables with inline markdown and alignment in cells', () => {
  const html = mdBlock('| case | result |\n| --- | :---: |\n| **model** | `pass` |\n| mTLS | fail |');
  assert.match(html, /<div class="md-table">(?:<div class="rc-auto-bar">[\s\S]*?<\/div>)?<div class="md-table-scroll"><table><thead><tr><th>case<\/th><th style="text-align:center">result<\/th><\/tr><\/thead>/);
  assert.match(html, /<td><strong>model<\/strong><\/td><td style="text-align:center"><code>pass<\/code><\/td>/);
  assert.match(html, /<td>mTLS<\/td><td style="text-align:center">fail<\/td>/);
});

test('fenced code keeps the text and is copyable through codeStore', () => {
  const html = fmtBody('before\n\n```bash\nmake test\n```\n\nafter');
  const m = html.match(/data-code="(c\d+)"/);
  assert.ok(m, 'copy button has a code id');
  assert.equal(codeStore.get(m[1]), 'make test');
  assert.match(html, /<figcaption><span>bash<\/span>/);
  assert.match(html, /<code><span class="tok-kw">make<\/span> test<\/code>/);
});

test('a diff fence renders structured rows with line numbers, stats, and intraline highlights', () => {
  const html = fmtBody('```diff\n--- a/x\n+++ b/x\n@@ -10,2 +10,2 @@\n const keep = 1;\n-const value = old;\n+const value = new;\n```');
  assert.match(html, /class="code diff"/);
  assert.match(html, /class="diff-stat-add">\+1<\/span>/);
  assert.match(html, /class="diff-stat-del">−1<\/span>/);
  assert.match(html, /class="diff-row diff-file".*--- a\/x/);
  assert.match(html, /class="diff-row diff-hunk".*@@ -10,2 \+10,2 @@/);
  assert.match(html, /class="diff-row diff-ctx"><span class="diff-ln">10<\/span><span class="diff-ln">10<\/span>/);
  assert.match(html, /class="diff-row diff-del"><span class="diff-ln">11<\/span><span class="diff-ln"><\/span>.*<mark class="diff-word del">old<\/mark>/);
  assert.match(html, /class="diff-row diff-add"><span class="diff-ln"><\/span><span class="diff-ln">11<\/span>.*<mark class="diff-word add">new<\/mark>/);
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

test('markdown links, italic, strikethrough, checklists, callouts, and multi-line quotes', () => {
  const html = mdBlock(
    'See [Relay docs](https://example.com/docs) with *italic* and ~~old~~.\n\n' +
    '- [x] done item\n- [ ] pending item\n\n' +
    '> [!WARNING]\n> Watch out for drift\n\n' +
    '> line one\n> line two'
  );
  assert.match(html, /<a class="md-link" href="https:\/\/example\.com\/docs"[^>]*>Relay docs<\/a>/);
  assert.match(html, /<em>italic<\/em>/);
  assert.match(html, /<del>old<\/del>/);
  assert.match(html, /<li class="task-item done">.*done item<\/span><\/li>/);
  assert.match(html, /<li class="task-item todo">.*pending item<\/span><\/li>/);
  assert.match(html, /class="md-callout callout-warning"/);
  assert.match(html, /<blockquote>line one<br>line two<\/blockquote>/);
});

test('structured report generates TOC for >=3 headings, diagram badge, and dispatch card', () => {
  const md = [
    '## Summary', 'ok',
    '## Architecture', '```text\n+---+\n| A |\n+---+\n```',
    '## Next', '```relay-dispatch\nto: @velox\nkind: task\nbody: run bench\n```'
  ].join('\n\n');
  const html = fmtBody(md);
  assert.match(html, /<nav class="md-toc"/);
  assert.match(html, /data-jump-sec="sec-/);
  assert.match(html, /class="code diagram"/);
  assert.match(html, /class="dispatch-card"/);
  assert.match(html, /data-m="@velox"/);
});

test('fenced code blocks get zero-dependency syntax highlight tokens', () => {
  const rs = fmtBody('```rust\n// hi\nfn main() { let x = 42; let s = "ok"; }\n```');
  assert.match(rs, /<span class="tok-com">\/\/ hi<\/span>/);
  assert.match(rs, /<span class="tok-kw">fn<\/span>/);
  assert.match(rs, /<span class="tok-num">42<\/span>/);
  assert.match(rs, /<span class="tok-str">&quot;ok&quot;<\/span>/);
  const js = fmtBody('```json\n{"ok": true, "n": 3}\n```');
  assert.match(js, /<span class="tok-key">&quot;ok&quot;<\/span>/);
  assert.match(js, /<span class="tok-kw">true<\/span>/);
  assert.match(js, /<span class="tok-num">3<\/span>/);
});

test('markdown renders safe details/summary, kbd, images with lightbox, and blocks javascript URLs', () => {
  const html = fmtBody([
    '## Section One',
    'Press <kbd>Ctrl+K</kbd> to search.',
    '![bench](https://example.com/chart.png)',
    '![bad](javascript:alert(1))',
    '<details open>',
    '<summary>Logs</summary>',
    '<script>alert(1)</script>',
    'line 1',
    '</details>',
    '```js',
    'const x = 1;',
    'const y = 2;',
    '```',
  ].join('\n'));
  assert.ok(html.includes('<details class="md-details" open><summary>Logs</summary>'));
  assert.ok(!html.includes('<script>'), 'script inside details must stay escaped');
  assert.ok(html.includes('&lt;script&gt;'));
  assert.ok(html.includes('<kbd class="md-kbd">Ctrl+K</kbd>'));
  assert.ok(html.includes('data-lightbox="https://example.com/chart.png"'));
  assert.ok(!html.includes('data-lightbox="javascript:'), 'javascript image URL must not render as img');
  assert.ok(html.includes('md-h-anchor'), 'headings should carry jump anchors');
  assert.ok(html.includes('<span class="code-lines">2L</span>'), 'code blocks should show line count badge');
});

test('inline data-URL images render with the feed figure and truncate cleanly', () => {
  const url = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
  const html = fmtBody(`see this\n\n![shot.png](${url})`);
  assert.ok(html.includes('<figure class="md-img-wrap"><img class="md-img" src="' + url + '" alt="shot.png" loading="lazy"/>'), 'data image renders as the same feed figure');
  assert.ok(html.includes('<figcaption class="md-img-cap">shot.png</figcaption>'));
  assert.ok(!html.includes('data-lightbox="data:'), 'inline data URL is not duplicated into the lightbox attribute');

  // `/v1/state` body_cut previews mid data URL must show a placeholder, never raw base64 text.
  const cut = fmtBody('see this\n\n![shot.png](data:image/png;base64,iVBORw0KGgoAAAANSUhEUg');
  assert.ok(cut.includes('md-img-pending'));
  assert.ok(!cut.includes('iVBORw0KGgo'), 'truncated base64 must not leak into rendered text');

  // Only raster data URLs are images; SVG data URLs, HTML and attribute breakouts stay text.
  for (const unsafe of [
    '![x](data:image/svg+xml;base64,PHN2Zz4=)',
    '![x](data:text/html;base64,PHNjcmlwdD4=)',
    '![x](data:image/png;base64,AAAA")><img src=x onerror=alert(1)>)',
  ]) {
    const out = fmtBody(unsafe);
    assert.ok(!out.includes('<img'), `unsafe image must not render: ${unsafe}`);
  }
});

test('relay-ask blocks render interactive decision cards', () => {
  const html = fmtBody('```relay-ask\nquestion: Merge MR !42?\n- Approve and merge\n- Hold for review\n```');
  assert.match(html, /class="ask-card"/);
  assert.match(html, /Merge MR !42\?/);
  assert.match(html, /data-ask-reply="Approve and merge"/);
  assert.match(html, /data-ask-reply="Hold for review"/);
});

test('structured text receipt block renders as compact metadata card with copyable md paths', () => {
  const md = [
    '```text',
    'docs_read: AGENTS.md, docs/reports/2026-12-23-tide-cube-gateway-capability-roadmap.md',
    'anchor_results: MR !1644 merged at 23343f0da',
    'changed_artifacts: docs/reports/a.md; docs/reports/b.md',
    'successor_id: none',
    '```',
  ].join('\n');
  const html = fmtBody(md);
  assert.match(html, /class="md-receipt"/);
  assert.match(html, /<dt>docs read<\/dt>/);
  assert.match(html, /data-open-md-path="docs\/reports\/2026-12-23-tide-cube-gateway-capability-roadmap\.md"/);
  assert.match(html, /class="receipt-badge ok">none<\/span>/);
  assert.deepEqual(extractMdPaths(md), [
    'docs/reports/2026-12-23-tide-cube-gateway-capability-roadmap.md',
    'docs/reports/a.md',
    'docs/reports/b.md',
  ]);
});

test('YAML frontmatter renders as clean document metadata pills', () => {
  const md = '---\ndoc_id: cube-roadmap\nstatus: active\n---\n\n# Roadmap\n\nBody.';
  const html = fmtBody(md);
  assert.match(html, /class="md-frontmatter"/);
  assert.match(html, /<span class="fm-k">doc_id<\/span><span class="fm-v">cube-roadmap<\/span>/);
  assert.match(html, /<h1[^>]*>Roadmap/);
});

test('inline lint badges, table verdict tinting, TLA+ syntax, and lint/log diagnostic blocks', () => {
  const md = [
    'Gate result: [PASS] unit, WARN flaky retry, [P0] blocker. Inline `ERROR` stays code.',
    '',
    '| Check | Verdict |',
    '| --- | --- |',
    '| TLA+ | PASS |',
    '| CI | FAIL |',
    '| Bench | WARN |',
    '',
    '```tla',
    '\\* spec comment',
    'MODULE Gate',
    'Init == x \\in {0, 1}',
    '```',
    '',
    '```lint',
    'error[E0308]: src/main.rs:42:5 mismatched types',
    'warning: unused variable',
    'PASS 12/12 tests (exit=0)',
    '```',
  ].join('\n');
  const html = fmtBody(md);
  // Inline lint badges outside inline code.
  assert.match(html, /<span class="md-lint lint-ok">PASS<\/span>/);
  assert.match(html, /<span class="md-lint lint-warn">WARN<\/span>/);
  assert.match(html, /<span class="md-lint lint-err">P0<\/span>/);
  assert.match(html, /<code>ERROR<\/code>/);
  // Table semantic verdict cells.
  assert.match(html, /<td class="td-ok"><span class="md-lint lint-ok">PASS<\/span><\/td>/);
  assert.match(html, /<td class="td-err"><span class="md-lint lint-err">FAIL<\/span><\/td>/);
  assert.match(html, /<td class="td-warn"><span class="md-lint lint-warn">WARN<\/span><\/td>/);
  // TLA+ language signature + highlighting.
  assert.match(html, /data-lang="tla"/);
  assert.match(html, /<span class="tok-kw">MODULE<\/span>/);
  assert.match(html, /<span class="tok-op">==<\/span>/);
  // Lint/log diagnostic block with line severity + summary counts.
  assert.match(html, /class="code log[^"]*" data-lang="log"/);
  assert.match(html, /<span class="md-lint lint-err">1 err<\/span>/);
  assert.match(html, /<span class="md-lint lint-warn">1 warn<\/span>/);
  assert.match(html, /<span class="md-lint lint-ok">1 ok<\/span>/);
  assert.match(html, /class="log-line log-err"/);
  assert.match(html, /<span class="tok-key">src\/main\.rs:42:5<\/span>/);
  assert.deepEqual(lintRenderedMarkdown(html), []);
});

test('collapses repetitive intermediate --- turn blurbs and passes markdown+chart rendering lint', () => {
  const turns = Array.from({ length: 8 }, (_, i) => `Turn ${i + 1}: checking build status and logs.`).join('\n\n---\n\n');
  const finalReport = [
    '**已完成**',
    '- 修复了全部测试并合入 MR !136。',
    '',
    '```relay-chart',
    '{"type":"bar","title":"Suites","unit":"tests","labels":["CF lib","locks","graph","ci","execution","development","lifecycle","in_place","FringeDB CTest","StreamEngine CTest"],"series":[{"name":"passed","values":[179,11,4,12,26,29,6,9,31,171]}]}',
    '```',
  ].join('\n');
  const html = fmtBody(`${turns}\n\n---\n\n${finalReport}`);
  assert.match(html, /<summary>8 earlier turn notes<\/summary>/);
  assert.match(html, /<h4>已完成<\/h4>/);
  assert.deepEqual(lintRenderedMarkdown(html), [], 'rendered markdown and embedded chart must pass all lint checks');
});

test('lead/system mentions stay plain text and are not actionable mention chips', () => {
  const html = fmtBody('@lead @system @velox please check');
  assert.doesNotMatch(html, /data-m="@lead"/);
  assert.doesNotMatch(html, /data-m="@system"/);
  assert.match(html, /data-m="@velox"/);
});

test('interactive markdown chrome: clickable task refs, table copy button, code wrap button', () => {
  const html = fmtBody('#61666 check\n\n| name | value |\n| --- | --- |\n| a | 1 |\n\n```js\nconst x = 1;\n```');
  assert.match(html, /class="mention task-ref" data-m="#61666"/);
  assert.match(html, /data-copy-table/);
  assert.match(html, /class="tbl-copy"/);
  assert.match(html, /data-code-wrap/);
  // channel mention keeps the existing non-task class contract
  assert.match(mdBlock('ping #byte-devops'), /<span class="mention" data-m="#byte-devops">#byte-devops<\/span>/);
});

test('technical agent prompt with source-line citations stays prose instead of a log figure', () => {
  const prompt = 'Fix concurrent payload Recharge overage in fringedb 76c0b764; it caused the 16GiB seed validation REVIEW (15460 rows discarded, 5 abort failures). Evidence: validation-20261226T001659Z-summary.json + compare-16g-8488.json in flowkit/.tmp/retained-ledger-progress/seed16g/. In accounting.cc:350-400 Recharge, over-budget kPayload rejects via WorkItemCanTakeTokenLocked when another work item owns the token.';
  const html = fmtBody(prompt);
  assert.ok(!html.includes('class="code log"'), 'a long prompt citing code paths must not render as a log card');
  assert.match(html, /Recharge/);
});

test('test result counts chart only comparisons, never a single value', () => {
  assert.equal(testSummaryChart('cargo test: 148 tests, 148 passed, 0 failed.'), '', 'single passed value has nothing to compare');
  const chart = testSummaryChart('cargo test: 148 tests, 140 passed, 8 failed.');
  assert.match(chart, /class="rc-card"/);
  assert.match(chart, /Tests: 140 passed · 8 failed/);
  assert.equal(testSummaryChart('all good here'), '');
});

test('long prose is layered losslessly and short prose stays flat', () => {
  const sentence = '这是第一层结论，用来快速给出判断。';
  const long = Array.from({ length: 12 }, (_, i) => `第 ${i + 1} 段说明内容：${sentence}${'补充证据与边界说明'.repeat(8)}`).join('\n\n');
  const html = fmtBody(long);
  assert.match(html, /class="aui-prose-layered"/);
  assert.match(html, /class="aui-layer aui-layer-lead"/);
  assert.match(html, /class="aui-layer aui-layer-section"/);
  assert.ok(html.includes('第 12 段说明内容'), 'layered output must preserve the full text');
  assert.ok(!fmtBody('短句。').includes('aui-prose-layered'));
  // One very long single line splits into sentence-group layers.
  const single = Array.from({ length: 12 }, (_, i) => `第${i + 1}句说明一个事实，并给出可核对的证据与边界。`).join('');
  const singleHtml = fmtBody(single);
  assert.match(singleHtml, /class="aui-prose-layered"/);
  assert.match(singleHtml, /class="aui-layer aui-layer-point"/);
  assert.ok(singleHtml.includes('第12句说明一个事实'));
});

test('auto-ui senses terminal outcomes and colours green/red at the end', () => {
  assert.equal(detectTerminalOutcome('All checks passed.\n\n**VERDICT: PASS**')?.kind, 'ok');
  assert.equal(detectTerminalOutcome('Unit tests: 40 passed, 0 failed.')?.kind, 'ok', 'zero failures is not red');
  assert.equal(detectTerminalOutcome('结论：未通过，需回滚。')?.kind, 'err');
  assert.equal(detectTerminalOutcome('Result: REVIEW（失败）')?.kind, 'err');
  assert.equal(detectTerminalOutcome('This failed once in the middle of a long report.\n\nThen we continued analysis for several paragraphs and the report ends with open questions only.'), null);
  const okHtml = fmtBody('## Result\n\nAll checks passed.\n\n**VERDICT: PASS**');
  assert.match(okHtml, /class="aui-terminal-block" data-terminal="ok"/);
  const errHtml = fmtBody('## Result\n\nSomething broke.\n\n**VERDICT: FAIL**');
  assert.match(errHtml, /class="aui-terminal-block" data-terminal="err"/);
  const logHtml = fmtBody('```log\n+1s INFO start\n+2s FAIL final check\n```');
  assert.match(logHtml, /data-terminal="err"/);
});

test('relay-approve item key uses the same item/id/action/default precedence as the Approvals list', () => {
  const byItem = fmtBody('```relay-approve\nitem: restart-prod\ntarget: node-1\n```');
  assert.match(byItem, /data-approve-item="restart-prod"/);
  const byId = fmtBody('```relay-approve\nid: cleanup\ntarget: node-2\n```');
  assert.match(byId, /data-approve-item="cleanup"/);
  const byAction = fmtBody('```relay-approve\naction: drain\ntarget: node-3\n```');
  assert.match(byAction, /data-approve-item="drain"/);
  const byDefault = fmtBody('```relay-approve\ntarget: node-4\n```');
  assert.match(byDefault, /data-approve-item="approval"/);
});

test('flattened relay-approve blocks with id/action heal and keep the shared item key', () => {
  const byId = fmtBody('see ```relay-approve id: cleanup target: node-2```');
  assert.match(byId, /class="approve-card"/);
  assert.match(byId, /data-approve-item="cleanup"/);
  const byAction = fmtBody('see ```relay-approve action: drain target: node-3```');
  assert.match(byAction, /class="approve-card"/);
  assert.match(byAction, /data-approve-item="drain"/);
  const upper = fmtBody('see ```relay-approve Item: restart target: node-5```');
  assert.match(upper, /class="approve-card"/);
  assert.match(upper, /data-approve-item="restart"/);
  const targetOnly = fmtBody('see ```relay-approve target: node-6```');
  assert.match(targetOnly, /class="approve-card"/);
  assert.match(targetOnly, /data-approve-item="approval"/);
  const withRisk = fmtBody('see ```relay-approve id: cleanup risk: high target: node-7```');
  assert.match(withRisk, /class="approve-card"/);
  assert.match(withRisk, /data-approve-item="cleanup"/);
  const tilde = fmtBody('see ~~~relay-approve id: cleanup target: node-8~~~');
  assert.match(tilde, /class="approve-card"/);
  assert.match(tilde, /data-approve-item="cleanup"/);
  const dispatch = fmtBody('see ```relay-dispatch to: @velox kind: task body: run bench```');
  assert.match(dispatch, /class="dispatch-card"/);
  assert.match(dispatch, /run bench/);
  const spaced = fmtBody('see ``` relay-approve id: cleanup target: node-9```');
  assert.match(spaced, /class="approve-card"/);
  assert.match(spaced, /data-approve-item="cleanup"/);
});

test('multiline relay-approve fences with flattened fields use the shared field parser', () => {
  const inlineFirst = fmtBody('```relay-approve\nitem: cleanup target: node-2\n```');
  assert.match(inlineFirst, /class="approve-card"/);
  assert.match(inlineFirst, /data-approve-item="cleanup"/);
  assert.match(inlineFirst, /node-2/);
  const inlineSecond = fmtBody('```relay-approve\nitem: cleanup\ntarget: node-2 scope: restart\n```');
  assert.match(inlineSecond, /data-approve-item="cleanup"/);
  assert.match(inlineSecond, /restart/);
  const fieldless = fmtBody('```relay-approve\nexample only\n```');
  assert.doesNotMatch(fieldless, /class="approve-card"/);
  assert.match(fieldless, /example only/);
});

test('flattened relay-approve keeps to: @agent as an agent field and prose to: inside scope', () => {
  const toAgent = fmtBody('see ```relay-approve id: cleanup to: @se target: node-2```');
  assert.match(toAgent, /class="approve-card"/);
  assert.match(toAgent, /data-approve-item="cleanup"/);
  assert.match(toAgent, /@se/);
  const proseTo = fmtBody('see ```relay-approve id: cleanup scope: drain traffic to: node-3 target: node-4```');
  assert.match(proseTo, /data-approve-item="cleanup"/);
  assert.match(proseTo, /drain traffic to: node-3/);
});

test('to-only approval block still renders as an approval card', () => {
  const html = fmtBody('see ```relay-approve to: @se target: node-2```');
  assert.match(html, /class="approve-card"/);
  assert.match(html, /data-approve-item="approval"/);
  assert.match(html, /@se/);
});

test('leading to: @agent flattened approval keeps target and item fields', () => {
  const html = fmtBody('see ```relay-approve to: @se target: node-2 item: cleanup```');
  assert.match(html, /class="approve-card"/);
  assert.match(html, /data-approve-item="cleanup"/);
  assert.match(html, /@se/);
  assert.match(html, /node-2/);
});
