import test from 'node:test';
import assert from 'node:assert/strict';
import { fmtBody, lintRenderedMarkdown, setRenderLintObserver } from '../dist/lib/markdown.js';
import { healChartSvg, lintChartSvg } from '../dist/lib/charts.js';

// Real production regression corpus covering historically broken Relay messages:
// #13814 (flattened callback summary), #13812 (rotated time-series chart),
// #13326 (long Chinese bar chart), #12482 (long bold summary), nested GFM lists/tables/callouts, XSS.
const CORPUS = [
  {
    name: '#13814 flattened callback summary',
    md: `@gpt Delegated subtask #13147 finished (report #13812, status=ok) by se.\n\nSummary:\n# Frontier 线上消费观测结果（#13147） **现态：仍为 t3 全量，不是种子。** 只读核验。 ## 身份与注册（TiView 回读 03:40 UTC） | 对象 | execution UUID | 状态 | | --- | --- | --- | | 30684 \`frontier_msg_rate_cuboid_v1\` | \`576e020a\` | RUNNING |\n\nContinue from this result.`,
  },
  {
    name: '#12482 long bold summary paragraph',
    md: `**结果：StreamEngine pin MR !3098 已合入，origin/velox_stream 头为 merge commit f6f813ff2bef0df1fedc9，但下游构建因权限阻塞待审批，已触发自动跟进。**`,
  },
  {
    name: '#13812 rotated time-series line chart',
    md: '## 消费吞吐曲线\n\n```relay-chart\n{"type":"line","title":"60m 闭窗消费速率","unit":"msg/s","labels":["10:56","11:04","11:12","11:20","11:28","11:36","11:44","11:52","11:55"],"series":[{"name":"Cube 30684","values":[120,132,128,140,135,142,138,144,141]},{"name":"Producer 29859","values":[140,145,142,148,146,150,149,151,150]}]}\n```',
  },
  {
    name: '#13326 long Chinese bar chart labels',
    md: '```relay-chart\n{"type":"bar","title":"Cube 资源对比","unit":"cores","labels":["Msg 速率 Cube 30684","Span 指标 Cube 30685","Producer 29859 全量","Gateway Proxy 集群"],"series":[{"name":"Current","values":[136,136,138,64]},{"name":"Target","values":[136,136,136,64]}]}\n```',
  },
  {
    name: 'GFM nested lists, task lists, callouts, details, and hostile HTML',
    md: `## Summary\n\n> [!IMPORTANT]\n> Check **all** items before merge.\n\n- [x] Verify AST lexer\n  - nested bullet with \`path/to/file.ts\`\n- [ ] Run E2E\n\n<details>\n<summary>Diagnostics</summary>\n\n| Gate | Result |\n| --- | --- |\n| tla-ts | PASS |\n\n</details>\n\n<script>alert(1)</script>`,
  },
  {
    name: '#17867 nested report JSON envelope with trailing turn note',
    md: `{"v":1,"status":"ok","narrative":"**接 #16435 续查：状态未变，!1646 最终合并 SHA \`46834e6d6\` 的私有 P1/Q8 E2E 仍未验收。**\\n\\n| 项 | 15:05 CST 实测 |\\n| --- | --- |\\n| 现场未变 | \`cq-8df8ff3ddd2b4f1c\` 最新文件仍为 \`cf-receipt.json\` |\\n| 只读测试 | harness \`tests\` 6/6 OK；flowkit 26/26 OK |\\n\\n\`\`\`relay-contract\\n- [x] corpus-admission-audit (env: d2/read-only) — #17328\\n- [ ] replay-authority (env: Relay) — 操作员明确解除停止并授权隔离补跑\\n\`\`\`\\n\\nsuccessor_id: none（等待操作员授权，当前无可执行工作）"}\n\n---\n后台探针 \`82797\` 已在本轮早些时候通过 TaskOutput 读取并排空（exit 0）。`,
  },
  {
    name: '#18573 interactive approval gate in relay-contract and standalone relay-approve card',
    md: `\`\`\`relay-approve\nitem: approval\nagent: opencode\ntarget: fdbd:dc02:24:b2a::23 (/data24)\nscope: 旁路只读回放 106 块冻结 HDD 数据\nrisks: 共享生产主机 load ~104，需隔离端口与独立临时目录\nconstraints: 隔离端口、独立目录、低峰窗口\n\`\`\`\n\n\`\`\`relay-contract\n- [x] host-owner-identity (env: ByteBox) — 已核对\n- [ ] approval (env: operator/资源所有者) — 待人工审批\n\`\`\``,
  },
  {
    name: '#18661 flattened review escalation with inline relay-contract and pipe table',
    md: `SOTA review & dynamic dispatch requested by @opencode (tier=standard, task #17623, reason: 1 open relay-contract acceptance item(s) with no relay-dispatch).\n\nLast output:\n**#17103 结果：候选源无多块合并触发入口。** \`\`\`relay-contract - [ ] multi-block-merge (env: 候选 FringeDB) — 未触发 - [x] source-evidence (env: d2) — 已落盘 \`\`\` | 项 | 证据 | | --- | --- | | 回执 | \`/data00/.tmp/tide/receipt.json\` | | 审计脚本 | \`/data00/.tmp/tide/exp-…`,
  },
  {
    name: '#35562 escalation note must render as a pill, not prose',
    md: `@opendesign escalating review -> @opencode (depth 1) fe 的markdown 渲染escalating 没有与dispatch 对齐，强化相关lint，部署fe`,
  },
];

test('production corpus passes GFM AST rendering + lintRenderedMarkdown with 0 errors', () => {
  const observed = [];
  setRenderLintObserver((issues) => observed.push(...issues));
  try {
    for (const item of CORPUS) {
      const html = fmtBody(item.md);
      const errs = lintRenderedMarkdown(html);
      assert.deepEqual(errs, [], `${item.name} failed lint: ${errs.join('; ')}`);
      assert.ok(!/<script\b/i.test(html), `${item.name} must escape script tags`);
    }
    const r17867 = fmtBody(CORPUS.find(c => c.name.startsWith('#17867')).md);
    assert.ok(r17867.includes('<table>'), '#17867 must render markdown table cleanly');
    assert.ok(r17867.includes('contract-card'), '#17867 must render relay-contract card cleanly');
    assert.ok(!r17867.includes('data-approve-gate'), 'relay-contract must stay read-only (minimal approval principle)');
    assert.ok(r17867.includes('82797'), '#17867 must preserve trailing turn note');
    assert.ok(!r17867.includes('&quot;narrative&quot;'), '#17867 must not leak raw report JSON');
    const r18573 = fmtBody(CORPUS.find(c => c.name.startsWith('#18573')).md);
    assert.ok(r18573.includes('approve-card'), '#18573 must render standalone relay-approve card');
    assert.ok((r18573.match(/data-approve-gate/g) || []).length === 1, 'only explicit relay-approve blocks render interactive approval gates');
    const r18661 = fmtBody(CORPUS.find(c => c.name.startsWith('#18661')).md);
    assert.ok(r18661.includes('contract-card'), '#18661 must heal flattened relay-contract into contract-card');
    assert.ok(r18661.includes('<table>'), '#18661 must heal flattened pipe table into <table>');
    const r35562 = fmtBody(CORPUS.find(c => c.name.startsWith('#35562')).md);
    assert.ok(r35562.includes('data-note-kind="escalation"'), '#35562 escalation note must render as a meta-pill');
    assert.ok(!/escalating review -&gt;/.test(r35562), '#35562 raw escalation directive must not survive as prose');
    assert.deepEqual(observed, [], 'runtime renderLintObserver should see 0 issues on clean corpus');
  } finally {
    setRenderLintObserver(null);
  }
});

test('lintRenderedMarkdown flags leaked raw report JSON outside code blocks', () => {
  const leaked = '<p>{&quot;v&quot;:1,&quot;status&quot;:&quot;ok&quot;,&quot;narrative&quot;:&quot;hello&quot;}</p>';
  const errs = lintRenderedMarkdown(leaked);
  assert.ok(errs.some(e => e.includes('leaked raw report JSON')), `expected lint error, got: ${errs}`);
  const fenced = '<pre><code>{&quot;v&quot;:1,&quot;status&quot;:&quot;ok&quot;,&quot;narrative&quot;:&quot;hello&quot;}</code></pre>';
  assert.deepEqual(lintRenderedMarkdown(fenced), [], 'fenced code examples must not false-positive');
  const flatTableErrs = lintRenderedMarkdown('<p>| 项 | 证据 | | --- | --- | | 回执 | ok |</p>');
  assert.ok(flatTableErrs.some(e => e.includes('flattened markdown table')), `expected flattened table lint error, got: ${flatTableErrs}`);
  const flatDirectiveErrs = lintRenderedMarkdown('<pre><code>relay-contract - [ ] foo</code></pre>');
  assert.ok(flatDirectiveErrs.some(e => e.includes('flattened relay directive')), `expected flattened directive lint error, got: ${flatDirectiveErrs}`);
});

test('healChartSvg automatically expands viewBox when a label clips bottom edge', () => {
  const brokenSvg = '<svg class="rc-svg" viewBox="0 0 300 180" style="max-width:300px"><text x="120" y="182" class="rc-axis" text-anchor="middle">10:56</text></svg>';
  assert.ok(lintChartSvg(brokenSvg).length > 0, 'broken SVG should fail lint before healing');
  const healed = healChartSvg(brokenSvg);
  assert.equal(healed.healed, true);
  assert.deepEqual(healed.errors, [], 'healed SVG must pass lintChartSvg with 0 errors');
});
