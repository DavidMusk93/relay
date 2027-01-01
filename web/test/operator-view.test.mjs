import test from 'node:test';
import assert from 'node:assert/strict';
import {
  collectPendingApprovals,
  collectAsyncWakeups,
  findApprovalDecision,
  parseTaskBrief,
  parseSessionContextHealth,
} from '../dist/lib/operator-view.js';

test('collectPendingApprovals centralizes open relay-approve and review_escalation and drops decided ones', () => {
  const msgs = [
    { id: 100, kind: 'task', from: 'lead', to: ['@flowkit'], reply_to: 0, ts: 1000, body: '@flowkit deploy' },
    {
      id: 101, kind: 'report', from: 'flowkit', reply_to: 100, ts: 2000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: 'Need prod restart.\n```relay-approve\nitem: restart-prod-relayd\ntarget: node-1..3\nscope: rolling restart\nrisks: 3s leader election\n```',
      }),
    },
    // Already decided thread
    { id: 200, kind: 'task', from: 'lead', to: ['@e2e'], reply_to: 0, ts: 1000, body: '@e2e check' },
    {
      id: 201, kind: 'report', from: 'e2e', reply_to: 200, ts: 1500,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: old-approval\ntarget: host1\n```' }),
    },
    { id: 202, kind: 'task', from: 'lead', to: ['@e2e'], reply_to: 201, ts: 1800, body: 'approved, go ahead' },
    // Open escalation
    { id: 300, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: 1000, body: '@se fix' },
    { id: 301, kind: 'review_escalation', from: 'system', reply_to: 300, ts: 2500, body: 'review #300 exceeded 10m SLA' },
  ];

  const pending = collectPendingApprovals(msgs);
  assert.equal(pending.length, 2, 'only undecided approval and escalation should remain');
  assert.equal(pending[0].kind, 'escalation');
  assert.equal(pending[0].msgId, 301);
  assert.equal(pending[1].kind, 'approve');
  assert.equal(pending[1].item, 'restart-prod-relayd');
  assert.equal(pending[1].target, 'node-1..3');
});

test('parseTaskBrief strips machine contract_id preamble into clean goal and metadata pills', () => {
  const raw = '|-   contract_id=contract-fd-8576-fix environment=production scope=deploy-and-3h-retest covers=deploy-and-3h-retest reference_valid=true Deploy 8576 seed and run 3h observation.';
  const brief = parseTaskBrief(raw);
  assert.equal(brief.hasMeta, true);
  assert.equal(brief.contractId, 'contract-fd-8576-fix');
  assert.equal(brief.environment, 'production');
  assert.equal(brief.scope, 'deploy-and-3h-retest');
  assert.equal(brief.goal, 'Deploy 8576 seed and run 3h observation.');
});

test('parseSessionContextHealth classifies healthy, warm, heavy, and cold sessions', () => {
  const cold = parseSessionContextHealth(['session: t109539 (traex)', 'context_fit: fresh (p=0.00, ttl_expired)', 'tokens: thread_in=1.2k cache=0% out=3.1k turns=1']);
  assert.equal(cold?.tier, 'cold');
  assert.match(cold?.summary || '', /ctx cold/);

  const healthy = parseSessionContextHealth(['session: t100 (traex)', 'context_fit: reuse (p=0.91)', 'tokens: thread_in=48k cache=74% out=2k turns=4']);
  assert.equal(healthy?.tier, 'healthy');
  assert.equal(healthy?.cachePct, 74);

  const heavy = parseSessionContextHealth(['session: t200 (traex)', 'context_fit: reuse (p=0.82)', 'tokens: thread_in=320k cache=55% out=8k turns=22']);
  assert.equal(heavy?.tier, 'heavy');
  assert.equal(heavy?.budgetPct, 80);
});

test('collectPendingApprovals syncs with in-task [APPROVED #msgId] tags and optimistic apLocks even across truncated parents', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    // Parent #50 is missing from the state window (truncated); report #501 has relay-approve
    {
      id: 501, kind: 'report', from: 'e2e', reply_to: 50, ts: now - 5000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: tlb-window-v12\ntarget: host-a\n```' }),
    },
    // In-task gate posted canonical [APPROVED #501 · tlb-window-v12]
    {
      id: 502, kind: 'task', from: 'lead', to: ['@e2e'], reply_to: 501, ts: now - 3000,
      body: '@e2e [APPROVED #501 · tlb-window-v12] 操作员已批准「tlb-window-v12」。',
    },
    // Second approval only locked optimistically in apLocks (before server round-trip)
    {
      id: 601, kind: 'report', from: 'se', reply_to: 60, ts: now - 2000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
    // Third approval genuinely open
    {
      id: 701, kind: 'report', from: 'fd', reply_to: 70, ts: now - 1000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: mirror-reset\ntarget: host-c\n```' }),
    },
  ];
  const pending = collectPendingApprovals(msgs, { '601:seed-swap': { mode: 'approve', ts: now - 100 } }, now);
  assert.equal(pending.length, 1, 'both server-approved and locally-locked approvals must clear immediately');
  assert.equal(pending[0].msgId, 701);
  assert.equal(pending[0].taskId, 70, 'taskId must bind to the owning task (reply_to) even when parent #70 is outside state window');
  assert.equal(pending[0].item, 'mirror-reset');
});

test('collectPendingApprovals keeps pending gates open after normal operator comments in the same root', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 10, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 11, kind: 'report', from: 'se', reply_to: 10, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
    // Normal operator comment in the root, not an explicit decision
    { id: 12, kind: 'msg', from: 'lead', reply_to: 11, ts: now - 3000, body: 'let me look at this later' },
    { id: 13, kind: 'task', from: 'lead', to: ['@se'], reply_to: 10, ts: now - 2000, body: '@se continue with the read-only checks' },
    // Negated prose must not resolve either
    { id: 14, kind: 'msg', from: 'lead', reply_to: 11, ts: now - 1000, body: 'not approved yet, still reviewing' },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1, 'normal/negated operator comments must not silently clear pending gates');
  assert.equal(pending[0].msgId, 11);
  assert.equal(findApprovalDecision(msgs, 11, 'seed-swap'), null);
});

test('collectPendingApprovals resolves only exact item matches, never substrings of sibling items', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 20, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 21, kind: 'report', from: 'se', reply_to: 20, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: seed\ntarget: host-a\n```\n```relay-approve\nitem: seed-swap\ntarget: host-b\n```',
      }),
    },
    // Per-item tag for "seed" must not clear the "seed-swap" sibling
    { id: 22, kind: 'task', from: 'lead', to: ['@se'], reply_to: 21, ts: now - 3000, body: '@se [APPROVED #21 · seed] go' },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1, 'tag for "seed" must not resolve substring sibling "seed-swap"');
  assert.equal(pending[0].item, 'seed-swap');

  // Legacy root-level `Approved (seed)` must not substring-match "seed-swap" either
  const legacyMsgs = [
    { id: 30, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 31, kind: 'report', from: 'se', reply_to: 30, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
    { id: 32, kind: 'task', from: 'lead', to: ['@se'], reply_to: 30, ts: now - 3000, body: '@se Approved (seed). go' },
  ];
  const legacyPending = collectPendingApprovals(legacyMsgs, null, now);
  assert.equal(legacyPending.length, 1, 'legacy substring match must not clear a longer item name');
  assert.equal(legacyPending[0].msgId, 31);
  assert.equal(findApprovalDecision(legacyMsgs, 31, 'seed-swap'), null);
});

test('collectPendingApprovals requires an unambiguous message for identical item names in one root', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 40, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 41, kind: 'report', from: 'se', reply_to: 40, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: deploy\ntarget: host-a\n```' }),
    },
    {
      id: 42, kind: 'report', from: 'fd', reply_to: 40, ts: now - 3500,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: deploy\ntarget: host-b\n```' }),
    },
    // Ambiguous root-level legacy decision for the identical item name clears neither
    { id: 43, kind: 'task', from: 'lead', to: ['@se'], reply_to: 40, ts: now - 3000, body: '@se Approved (deploy). go' },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 2, 'ambiguous root-level decision must not clear two identical item names');

  // Explicit per-message tag clears only the referenced message
  const tagged = [
    ...msgs.slice(0, 3),
    { id: 44, kind: 'task', from: 'lead', to: ['@se'], reply_to: 41, ts: now - 2500, body: '@se [APPROVED #41 · deploy] go' },
  ];
  const taggedPending = collectPendingApprovals(tagged, null, now);
  assert.equal(taggedPending.length, 1);
  assert.equal(taggedPending[0].msgId, 42);
});

test('findApprovalDecision rejects wrong-item direct replies and negation contractions', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 50, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 51, kind: 'report', from: 'se', reply_to: 50, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
    // Direct reply names a different item -> must not resolve seed-swap
    { id: 52, kind: 'msg', from: 'lead', reply_to: 51, ts: now - 3000, body: 'Approved (seed). go' },
    // Contraction negations -> must not resolve
    { id: 53, kind: 'msg', from: 'lead', reply_to: 51, ts: now - 2500, body: "isn't approved yet" },
    { id: 54, kind: 'msg', from: 'lead', reply_to: 51, ts: now - 2000, body: "won't approve until CI is green" },
  ];
  assert.equal(collectPendingApprovals(msgs, null, now).length, 1);
  assert.equal(findApprovalDecision(msgs, 51, 'seed-swap'), null);

  // Bare direct reply on a single-item request still resolves
  const bare = [...msgs, { id: 55, kind: 'msg', from: 'lead', reply_to: 51, ts: now - 1000, body: 'approved, go ahead' }];
  assert.equal(collectPendingApprovals(bare, null, now).length, 0);
  assert.equal(findApprovalDecision(bare, 51, 'seed-swap')?.act, 'approve');
});

test('findApprovalDecision scopes act to the matched item clause and latest decision wins', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 60, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 61, kind: 'report', from: 'se', reply_to: 60, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: seed\ntarget: host-a\n```\n```relay-approve\nitem: seed-swap\ntarget: host-b\n```',
      }),
    },
    { id: 62, kind: 'msg', from: 'lead', reply_to: 61, ts: now - 3000, body: 'Approved (seed); Rejected (seed-swap).' },
  ];
  assert.equal(findApprovalDecision(msgs, 61, 'seed')?.act, 'approve');
  assert.equal(findApprovalDecision(msgs, 61, 'seed-swap')?.act, 'reject');

  const negatedReject = [
    ...msgs.slice(0, 2),
    { id: 63, kind: 'msg', from: 'lead', reply_to: 61, ts: now - 2500, body: 'Not rejected — approved (seed) and approved (seed-swap).' },
  ];
  assert.equal(findApprovalDecision(negatedReject, 61, 'seed')?.act, 'approve');
  assert.equal(findApprovalDecision(negatedReject, 61, 'seed-swap')?.act, 'approve');

  // Latest human decision by message id wins
  const flipped = [
    ...msgs,
    { id: 64, kind: 'msg', from: 'lead', reply_to: 61, ts: now - 2000, body: 'Actually rejected (seed).' },
  ];
  assert.equal(findApprovalDecision(flipped, 61, 'seed')?.act, 'reject');
});

test('approval item keys stay consistent for id/action fields and root-level prose cannot clear gates', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 70, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se cleanup' },
    {
      id: 71, kind: 'report', from: 'se', reply_to: 70, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nid: cleanup\ntarget: host-a\n```\n```relay-approve\naction: restart\ntarget: host-b\n```',
      }),
    },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.deepEqual(pending.map(p => p.item).sort(), ['cleanup', 'restart']);

  // Root-level prose quoting a decision must not resolve an unrelated approval
  const prose = [
    ...msgs,
    { id: 72, kind: 'task', from: 'lead', to: ['@fd'], reply_to: 70, ts: now - 3000, body: '@fd investigate why Approved (cleanup) was not applied' },
  ];
  assert.equal(collectPendingApprovals(prose, null, now).length, 2, 'investigation dispatch must not clear a pending gate');

  // Legacy decision-shaped root reply with exact item resolves only that item
  const decided = [
    ...msgs,
    { id: 73, kind: 'task', from: 'lead', to: ['@se'], reply_to: 70, ts: now - 2000, body: '@se Approved (cleanup). go' },
  ];
  const after = collectPendingApprovals(decided, null, now);
  assert.equal(after.length, 1);
  assert.equal(after[0].item, 'restart');
});

test('findApprovalDecision ignores ordinary direct-reply comments containing approve/reject words', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 80, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 81, kind: 'report', from: 'se', reply_to: 80, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  const msgs = [
    ...base,
    { id: 82, kind: 'msg', from: 'lead', reply_to: 81, ts: now - 3000, body: 'still waiting on relay-approve' },
    { id: 83, kind: 'msg', from: 'lead', reply_to: 81, ts: now - 2500, body: 'Can I approve this tomorrow?' },
    { id: 84, kind: 'msg', from: 'lead', reply_to: 81, ts: now - 2000, body: 'I will approve after CI is green' },
    { id: 85, kind: 'msg', from: 'lead', reply_to: 81, ts: now - 1500, body: 'Approved (seed-swap) was not applied — please investigate' },
  ];
  assert.equal(collectPendingApprovals(msgs, null, now).length, 1);
  assert.equal(findApprovalDecision(msgs, 81, 'seed-swap'), null);
});

test('findApprovalDecision scopes clauses and respects negated sibling items', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 90, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 91, kind: 'report', from: 'se', reply_to: 90, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: seed\ntarget: host-a\n```\n```relay-approve\nitem: seed-swap\ntarget: host-b\n```',
      }),
    },
  ];
  const negatedSibling = [
    ...base,
    { id: 92, kind: 'msg', from: 'lead', reply_to: 91, ts: now - 3000, body: 'Not approved (seed); Approved (seed-swap).' },
  ];
  assert.equal(findApprovalDecision(negatedSibling, 91, 'seed'), null);
  assert.equal(findApprovalDecision(negatedSibling, 91, 'seed-swap')?.act, 'approve');
  const pending = collectPendingApprovals(negatedSibling, null, now);
  assert.equal(pending.length, 1);
  assert.equal(pending[0].item, 'seed');

  const clauseSplit = [
    ...base,
    { id: 93, kind: 'msg', from: 'lead', reply_to: 91, ts: now - 2000, body: 'Rejected (seed-swap), but (seed) is approved.' },
  ];
  assert.equal(findApprovalDecision(clauseSplit, 91, 'seed-swap')?.act, 'reject');
  assert.equal(findApprovalDecision(clauseSplit, 91, 'seed')?.act, 'approve');
  assert.equal(collectPendingApprovals(clauseSplit, null, now).length, 0);
});

test('findApprovalDecision groups siblings under a truncated parent root', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    // Parent #100 is outside the state window; both reports share it as root.
    {
      id: 101, kind: 'report', from: 'se', reply_to: 100, ts: now - 5000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: deploy\ntarget: host-a\n```' }),
    },
    {
      id: 102, kind: 'report', from: 'fd', reply_to: 100, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: deploy\ntarget: host-b\n```' }),
    },
    { id: 103, kind: 'task', from: 'lead', to: ['@se'], reply_to: 100, ts: now - 3000, body: '@se Approved (deploy). go' },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 2, 'siblings under a truncated parent must share one root and stay ambiguous');
  assert.ok(pending.every(p => p.rootId === 100));

  const distinct = [
    {
      id: 111, kind: 'report', from: 'se', reply_to: 110, ts: now - 5000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: alpha\ntarget: host-a\n```' }),
    },
    {
      id: 112, kind: 'report', from: 'fd', reply_to: 110, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: beta\ntarget: host-b\n```' }),
    },
    { id: 113, kind: 'task', from: 'lead', to: ['@se'], reply_to: 110, ts: now - 3000, body: '@se Approved (alpha). go' },
  ];
  const after = collectPendingApprovals(distinct, null, now);
  assert.equal(after.length, 1);
  assert.equal(after[0].item, 'beta');
  assert.equal(after[0].rootId, 110);
});

test('findApprovalDecision ignores decision tags quoted inside code or blockquotes', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 130, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 131, kind: 'report', from: 'se', reply_to: 130, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  const msgs = [
    ...base,
    { id: 132, kind: 'msg', from: 'lead', reply_to: 131, ts: now - 3000, body: 'example: `[APPROVED #131 · seed-swap]`' },
    { id: 133, kind: 'msg', from: 'lead', reply_to: 131, ts: now - 2000, body: '> [APPROVED #131 · seed-swap]' },
    { id: 134, kind: 'msg', from: 'lead', reply_to: 131, ts: now - 1000, body: '```\n[APPROVED #131 · seed-swap]\n```' },
  ];
  assert.equal(collectPendingApprovals(msgs, null, now).length, 1);
  assert.equal(findApprovalDecision(msgs, 131, 'seed-swap'), null);
});

test('collectPendingApprovals parses flattened and tilde relay-approve blocks', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 120, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 121, kind: 'report', from: 'se', reply_to: 120, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: 'see ```relay-approve id: cleanup target: node-2```' }),
    },
    {
      id: 122, kind: 'report', from: 'fd', reply_to: 120, ts: now - 3000,
      body: '~~~relay-approve\naction: drain\ntarget: node-3\n~~~',
    },
    {
      id: 123, kind: 'report', from: 'e2e', reply_to: 120, ts: now - 2000,
      body: '~~~relay-approve target: node-4~~~',
    },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.deepEqual(pending.map(p => p.item).sort(), ['approval', 'cleanup', 'drain']);
  assert.equal(pending.find(p => p.item === 'cleanup')?.target, 'node-2');
  assert.equal(pending.find(p => p.item === 'drain')?.target, 'node-3');
});

test('findApprovalDecision pairs verbs and items without borrowing across orderings', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 140, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 141, kind: 'report', from: 'se', reply_to: 140, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: a\ntarget: host-a\n```\n```relay-approve\nitem: b\ntarget: host-b\n```',
      }),
    },
  ];
  const one = [
    ...base,
    { id: 142, kind: 'msg', from: 'lead', reply_to: 141, ts: now - 3000, body: 'Rejected (a) and (b) approved.' },
  ];
  assert.equal(findApprovalDecision(one, 141, 'a')?.act, 'reject');
  assert.equal(findApprovalDecision(one, 141, 'b')?.act, 'approve');

  const two = [
    ...base,
    { id: 143, kind: 'msg', from: 'lead', reply_to: 141, ts: now - 2000, body: 'Approved (a) and (b) rejected.' },
  ];
  assert.equal(findApprovalDecision(two, 141, 'a')?.act, 'approve');
  assert.equal(findApprovalDecision(two, 141, 'b')?.act, 'reject');
});

test('findApprovalDecision handles dotted, parenthesized, and keyword-like item names', () => {
  const now = 1_798_720_000_000;
  const make = (id, item, replyBody) => [
    { id, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se work' },
    {
      id: id + 1, kind: 'report', from: 'se', reply_to: id, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: `\`\`\`relay-approve\nitem: ${item}\ntarget: host-a\n\`\`\`` }),
    },
    { id: id + 2, kind: 'msg', from: 'lead', reply_to: id + 1, ts: now - 3000, body: replyBody },
  ];
  const dotted = make(150, 'node-1.example', 'Approved (node-1.example).');
  assert.equal(findApprovalDecision(dotted, 151, 'node-1.example')?.act, 'approve');
  const nested = make(160, 'Review SLA escalation (#300)', 'Approved (Review SLA escalation (#300)).');
  assert.equal(findApprovalDecision(nested, 161, 'Review SLA escalation (#300)')?.act, 'approve');
  const keyword = make(170, 'pending-migration', 'Approved (pending-migration).');
  assert.equal(findApprovalDecision(keyword, 171, 'pending-migration')?.act, 'approve');
  const afterHours = make(180, 'after-hours', 'Approved (after-hours).');
  assert.equal(findApprovalDecision(afterHours, 181, 'after-hours')?.act, 'approve');
  const notReady = make(190, 'not-ready', 'Approved (not-ready).');
  assert.equal(findApprovalDecision(notReady, 191, 'not-ready')?.act, 'approve');
});

test('findApprovalDecision rejects past-tense status narration', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 200, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 201, kind: 'report', from: 'se', reply_to: 200, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  const status = [
    ...base,
    { id: 202, kind: 'msg', from: 'lead', reply_to: 201, ts: now - 3000, body: 'Approved (seed-swap) was applied, then reverted' },
    { id: 203, kind: 'msg', from: 'lead', reply_to: 201, ts: now - 2000, body: 'The approved (seed-swap) build failed' },
  ];
  assert.equal(collectPendingApprovals(status, null, now).length, 1);
  assert.equal(findApprovalDecision(status, 201, 'seed-swap'), null);
});

test('findApprovalDecision validates bare and passive-narration direct replies', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 210, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 211, kind: 'report', from: 'se', reply_to: 210, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  const msgs = [
    ...base,
    { id: 212, kind: 'msg', from: 'lead', reply_to: 211, ts: now - 3000, body: 'Approved was applied' },
    { id: 213, kind: 'msg', from: 'lead', reply_to: 211, ts: now - 2500, body: 'The request was approved by CI' },
    { id: 214, kind: 'msg', from: 'lead', reply_to: 211, ts: now - 2000, body: 'Approved and reverted' },
    { id: 215, kind: 'msg', from: 'lead', reply_to: 211, ts: now - 1500, body: 'The request (seed-swap) was approved' },
    { id: 216, kind: 'msg', from: 'lead', reply_to: 211, ts: now - 1000, body: 'CI (seed-swap) was rejected' },
  ];
  assert.equal(collectPendingApprovals(msgs, null, now).length, 1);
  assert.equal(findApprovalDecision(msgs, 211, 'seed-swap'), null);

  const decided = [...base, { id: 217, kind: 'msg', from: 'lead', reply_to: 211, ts: now - 500, body: '(seed-swap) is approved.' }];
  assert.equal(findApprovalDecision(decided, 211, 'seed-swap')?.act, 'approve');
});

test('findApprovalDecision ignores questioned and conflicting decision tags', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 220, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 221, kind: 'report', from: 'se', reply_to: 220, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  const questioned = [
    ...base,
    { id: 222, kind: 'msg', from: 'lead', reply_to: 221, ts: now - 3000, body: 'Did we post [APPROVED #221 · seed-swap]?' },
  ];
  assert.equal(findApprovalDecision(questioned, 221, 'seed-swap'), null);
  assert.equal(collectPendingApprovals(questioned, null, now).length, 1);

  const conflicting = [
    ...base,
    { id: 223, kind: 'msg', from: 'lead', reply_to: 221, ts: now - 2000, body: '[APPROVED #221 · seed-swap] [REJECTED #221 · seed-swap]' },
  ];
  assert.equal(findApprovalDecision(conflicting, 221, 'seed-swap'), null);

  const specificWins = [
    ...base,
    { id: 224, kind: 'msg', from: 'lead', reply_to: 221, ts: now - 1000, body: '[APPROVED #221] [REJECTED #221 · seed-swap]' },
  ];
  assert.equal(findApprovalDecision(specificWins, 221, 'seed-swap')?.act, 'reject');
});

test('collectPendingApprovals handles unclosed, indented, and extra-field flattened blocks', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 230, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 231, kind: 'report', from: 'se', reply_to: 230, ts: now - 4000,
      body: 'see ```relay-approve id: unclosed target: node-1',
    },
    {
      id: 232, kind: 'report', from: 'fd', reply_to: 230, ts: now - 3000,
      body: '  ```relay-approve id: indented target: node-2```',
    },
    {
      id: 233, kind: 'report', from: 'e2e', reply_to: 230, ts: now - 2000,
      body: 'see ```relay-approve id: cleanup risk: high target: node-3```',
    },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.deepEqual(pending.map(p => p.item).sort(), ['cleanup', 'indented', 'unclosed']);
  assert.equal(pending.find(p => p.item === 'unclosed')?.target, 'node-1');
  assert.equal(pending.find(p => p.item === 'indented')?.target, 'node-2');
  assert.equal(pending.find(p => p.item === 'cleanup')?.target, 'node-3');
});

test('findApprovalDecision rejects future, narrated, and plain-quoted tags', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 240, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 241, kind: 'report', from: 'se', reply_to: 240, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: node-1.example\ntarget: host-b\n```' }),
    },
  ];
  const future = [
    ...base,
    { id: 242, kind: 'msg', from: 'lead', reply_to: 241, ts: now - 3000, body: 'I will post [APPROVED #241 · node-1.example] after CI' },
  ];
  assert.equal(findApprovalDecision(future, 241, 'node-1.example'), null);
  const narrated = [
    ...base,
    { id: 243, kind: 'msg', from: 'lead', reply_to: 241, ts: now - 2500, body: '[APPROVED #241 · node-1.example] was applied, then reverted' },
  ];
  assert.equal(findApprovalDecision(narrated, 241, 'node-1.example'), null);
  const doubleQuoted = [
    ...base,
    { id: 244, kind: 'msg', from: 'lead', reply_to: 241, ts: now - 2000, body: 'example: "[APPROVED #241 · node-1.example]"' },
  ];
  assert.equal(findApprovalDecision(doubleQuoted, 241, 'node-1.example'), null);
  const singleQuoted = [
    ...base,
    { id: 245, kind: 'msg', from: 'lead', reply_to: 241, ts: now - 1500, body: "example: '[APPROVED #241 · node-1.example]'" },
  ];
  assert.equal(findApprovalDecision(singleQuoted, 241, 'node-1.example'), null);
  const dottedTag = [
    ...base,
    { id: 246, kind: 'msg', from: 'lead', reply_to: 241, ts: now - 1000, body: '[APPROVED #241 · node-1.example] go' },
  ];
  assert.equal(findApprovalDecision(dottedTag, 241, 'node-1.example')?.act, 'approve');
});

test('collectPendingApprovals keeps multiline scope values and handles empty/unclosed fences', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 250, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 251, kind: 'report', from: 'se', reply_to: 250, ts: now - 4000,
      body: '```relay-approve\nitem: cleanup\nscope: restart after: 30s\ntarget: node-1\n```',
    },
    {
      id: 252, kind: 'report', from: 'fd', reply_to: 250, ts: now - 3000,
      body: '```relay-approve```\n\n```relay-approve\nitem: real\n```',
    },
    {
      id: 253, kind: 'report', from: 'e2e', reply_to: 250, ts: now - 2000,
      body: '```relay-approve\nitem: first\n\n```relay-approve id: second```',
    },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.deepEqual(pending.map(p => p.item).sort(), ['cleanup', 'first', 'real']);
  assert.equal(pending.find(p => p.item === 'cleanup')?.scope, 'restart after: 30s');
});

test('findApprovalDecision pairs unpunctuated verb/item sequences in order', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 260, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 261, kind: 'report', from: 'se', reply_to: 260, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: a\ntarget: host-a\n```\n```relay-approve\nitem: b\ntarget: host-b\n```',
      }),
    },
  ];
  const msgs = [...base, { id: 262, kind: 'msg', from: 'lead', reply_to: 261, ts: now - 3000, body: 'Rejected (a) approved (b)' }];
  assert.equal(findApprovalDecision(msgs, 261, 'a')?.act, 'reject');
  assert.equal(findApprovalDecision(msgs, 261, 'b')?.act, 'approve');
});

test('collectPendingApprovals rejects trailing prose, fieldless mentions, and unknown relay languages', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 270, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 271, kind: 'report', from: 'se', reply_to: 270, ts: now - 4000,
      body: '```relay-approve id: cleanup``` item: wrong',
    },
    { id: 272, kind: 'report', from: 'fd', reply_to: 270, ts: now - 3000, body: 'see ```relay-approve example```' },
    { id: 273, kind: 'report', from: 'e2e', reply_to: 270, ts: now - 2000, body: '```relay-approve-v2 id: bogus```' },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1);
  assert.equal(pending[0].item, 'cleanup');
});

test('findApprovalDecision keeps item decisions isolated from negated sibling clauses', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 280, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 281, kind: 'report', from: 'se', reply_to: 280, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: seed\ntarget: host-a\n```\n```relay-approve\nitem: seed-swap\ntarget: host-b\n```',
      }),
    },
  ];
  for (const [id, body] of [[282, 'Approved (seed), not (seed-swap)'], [283, 'Approved (seed) but not (seed-swap)']]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 281, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 281, 'seed')?.act, 'approve');
    assert.equal(findApprovalDecision(msgs, 281, 'seed-swap'), null);
    const pending = collectPendingApprovals(msgs, null, now);
    assert.equal(pending.length, 1);
    assert.equal(pending[0].item, 'seed-swap');
  }
});

test('findApprovalDecision handles mixed tags and clauses, and rejects same-item conflicts', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 290, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 291, kind: 'report', from: 'se', reply_to: 290, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: seed\ntarget: host-a\n```\n```relay-approve\nitem: seed-swap\ntarget: host-b\n```',
      }),
    },
  ];
  const mixed = [
    ...base,
    { id: 292, kind: 'msg', from: 'lead', reply_to: 291, ts: now - 3000, body: '[APPROVED #291 · seed] Approved (seed-swap)' },
  ];
  assert.equal(findApprovalDecision(mixed, 291, 'seed')?.act, 'approve');
  assert.equal(findApprovalDecision(mixed, 291, 'seed-swap')?.act, 'approve');

  const conflict = [
    ...base,
    { id: 293, kind: 'msg', from: 'lead', reply_to: 291, ts: now - 2000, body: 'Not approved (seed); Approved (seed)' },
  ];
  assert.equal(findApprovalDecision(conflict, 291, 'seed'), null);
});

test('findApprovalDecision strips tags inside indented and unclosed code blocks', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 300, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 301, kind: 'report', from: 'se', reply_to: 300, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  const indented = [
    ...base,
    { id: 302, kind: 'msg', from: 'lead', reply_to: 301, ts: now - 3000, body: '    [APPROVED #301 · seed-swap]' },
  ];
  assert.equal(findApprovalDecision(indented, 301, 'seed-swap'), null);
  const unclosed = [
    ...base,
    { id: 303, kind: 'msg', from: 'lead', reply_to: 301, ts: now - 2000, body: '```\n[APPROVED #301 · seed-swap]' },
  ];
  assert.equal(findApprovalDecision(unclosed, 301, 'seed-swap'), null);
});

test('findApprovalDecision treats duplicate escalations in one root as ambiguous', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 310, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se review' },
    { id: 311, kind: 'review_escalation', from: 'system', reply_to: 310, ts: now - 4000, body: 'review #310 exceeded 10m SLA' },
    { id: 312, kind: 'review_escalation', from: 'system', reply_to: 310, ts: now - 3500, body: 'review #310 exceeded 10m SLA again' },
    { id: 313, kind: 'task', from: 'lead', to: ['@se'], reply_to: 310, ts: now - 3000, body: '@se Approved (Review SLA escalation (#310)). go' },
  ];
  assert.equal(collectPendingApprovals(msgs, null, now).length, 2);
  const tagged = [
    ...msgs,
    { id: 314, kind: 'msg', from: 'lead', reply_to: 311, ts: now - 2000, body: '[APPROVED #311 · Review SLA escalation (#310)]' },
  ];
  assert.equal(collectPendingApprovals(tagged, null, now).length, 1);
});

test('findApprovalDecision blocks conditional tails but not separate narration clauses', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 320, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 321, kind: 'report', from: 'se', reply_to: 320, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed\ntarget: host-a\n```' }),
    },
  ];
  for (const [id, body] of [
    [322, 'Approved (seed), if CI passes'],
    [323, 'Approved (seed), but not until CI'],
    [324, 'Approved (seed), not really'],
  ]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 321, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 321, 'seed'), null, body);
    assert.equal(collectPendingApprovals(msgs, null, now).length, 1);
  }
  const narrated = [...base, { id: 325, kind: 'msg', from: 'lead', reply_to: 321, ts: now - 2000, body: 'Approved (seed), build failed.' }];
  assert.equal(findApprovalDecision(narrated, 321, 'seed')?.act, 'approve');
});

test('findApprovalDecision resolves multi-item decisions ending with a period', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 330, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 331, kind: 'report', from: 'se', reply_to: 330, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: a\ntarget: host-a\n```\n```relay-approve\nitem: b\ntarget: host-b\n```',
      }),
    },
  ];
  const msgs = [...base, { id: 332, kind: 'msg', from: 'lead', reply_to: 331, ts: now - 3000, body: 'Approved (a) and (b).' }];
  assert.equal(findApprovalDecision(msgs, 331, 'a')?.act, 'approve');
  assert.equal(findApprovalDecision(msgs, 331, 'b')?.act, 'approve');
});

test('parseDecisionTags scopes blockers to the tag clause and masks item names', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 340, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 341, kind: 'report', from: 'se', reply_to: 340, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: seed\ntarget: host-a\n```\n```relay-approve\nitem: seed-swap\ntarget: host-b\n```',
      }),
    },
  ];
  const siblingNeg = [
    ...base,
    { id: 342, kind: 'msg', from: 'lead', reply_to: 341, ts: now - 3000, body: 'Not approved (seed), [APPROVED #341 · seed-swap]' },
  ];
  assert.equal(findApprovalDecision(siblingNeg, 341, 'seed-swap')?.act, 'approve');
  assert.equal(findApprovalDecision(siblingNeg, 341, 'seed'), null);

  const keywordItem = [
    ...base,
    { id: 343, kind: 'msg', from: 'lead', reply_to: 341, ts: now - 2000, body: 'Approved (after-hours), [APPROVED #341 · seed-swap]' },
  ];
  assert.equal(findApprovalDecision(keywordItem, 341, 'seed-swap')?.act, 'approve');
});

test('collectPendingApprovals ignores fieldless multiline blocks and preserves flattened scope', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 350, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    { id: 351, kind: 'report', from: 'se', reply_to: 350, ts: now - 4000, body: '```relay-approve\nexample only\n```' },
    {
      id: 352, kind: 'report', from: 'fd', reply_to: 350, ts: now - 3000,
      body: 'see ```relay-approve id: cleanup scope: restart after: 30s target: node-1```',
    },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1);
  assert.equal(pending[0].item, 'cleanup');
  assert.equal(pending[0].scope, 'restart after: 30s');
});

test('collectAsyncWakeups surfaces active relay-wait and fan-in watchers and clears settled or running ones', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    // Active relay-wait watcher
    {
      id: 901, kind: 'report', from: 'se', reply_to: 900, ts: now - 60_000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: 'Blocked on @fd; armed watcher.\n```relay-wait\ncheck: git ls-remote origin release-0.0.3\nafter: 120s\ninterval: 60s\ntimeout: 3600s\n```' }),
    },
    // Settled relay-wait watcher (must be excluded)
    {
      id: 911, kind: 'report', from: 'e2e', reply_to: 910, ts: now - 120_000,
      body: '[relay-wait armed for #910] waiting for mirror soak',
    },
    {
      id: 912, kind: 'msg', from: 'system', reply_to: 910, ts: now - 30_000,
      body: '[relay-wait settled for #910] condition met',
    },
    // Active runner supersedes parked wait (must be excluded)
    {
      id: 921, kind: 'report', from: 'fd', reply_to: 920, ts: now - 50_000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '已注册 `relay-wait` 等待 CI' }),
    },
  ];
  const live = [{ task_id: 920, from: 'fd', body: 'running' }];
  const wakeups = collectAsyncWakeups(msgs, live, now);
  assert.equal(wakeups.length, 1);
  assert.equal(wakeups[0].taskId, 900);
  assert.equal(wakeups[0].agent, 'se');
  assert.equal(wakeups[0].kind, 'relay-wait');
  assert.match(wakeups[0].schedule, /after 120s/);
});

test('approval decisions ignore instruction-shaped tags and dispatch replies but honor canonical confirmation notes', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 360, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 361, kind: 'report', from: 'se', reply_to: 360, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  const noisy = [
    ...base,
    // Task dispatch addressed to an agent must not resolve a single-item gate
    { id: 362, kind: 'task', from: 'lead', to: ['@se'], reply_to: 361, ts: now - 3500, body: '@se approve the design' },
    { id: 363, kind: 'msg', from: 'lead', reply_to: 361, ts: now - 3000, body: 'Please approve the design' },
    { id: 367, kind: 'task', from: 'lead', to: ['@se'], reply_to: 361, ts: now - 2800, body: '@se approve (seed-swap)' },
    // Tag quoted inside instruction prose, a markdown link, a standalone line
    // after an instruction, or with a Chinese prohibition must not resolve
    { id: 364, kind: 'msg', from: 'lead', reply_to: 361, ts: now - 2500, body: '@se reply [APPROVED #361 · seed-swap] to approve' },
    { id: 365, kind: 'msg', from: 'lead', reply_to: 361, ts: now - 2000, body: 'Use [APPROVED #361 · seed-swap] when replying' },
    { id: 366, kind: 'msg', from: 'lead', reply_to: 361, ts: now - 1500, body: '[APPROVED #361 · seed-swap](https://example.com)' },
    { id: 368, kind: 'msg', from: 'lead', reply_to: 361, ts: now - 1300, body: 'Use this format:\n[APPROVED #361 · seed-swap]' },
    { id: 369, kind: 'msg', from: 'lead', reply_to: 361, ts: now - 1200, body: '[APPROVED #361 · seed-swap] 请勿执行' },
  ];
  assert.equal(collectPendingApprovals(noisy, null, now).length, 1);
  assert.equal(findApprovalDecision(noisy, 361, 'seed-swap'), null);

  // Canonical in-task gate confirmation resolves even when the constraint note
  // contains blocker words (`not`, `after`, `pending`) or a `?`.
  const canonical = [
    ...base,
    {
      id: 370, kind: 'task', from: 'lead', to: ['@se'], reply_to: 361, ts: now - 1000,
      body: '@se [APPROVED #361 · seed-swap] 操作员已批准「seed-swap」，约束条件：can we restart after 22:00? do not touch storage while pending review。请严格注意端口隔离、临时目录与生产保护，按批准范围继续执行后续步骤。',
    },
  ];
  assert.equal(collectPendingApprovals(canonical, null, now).length, 0);
  assert.equal(findApprovalDecision(canonical, 361, 'seed-swap')?.act, 'approve');
});

test('collectPendingApprovals parses flattened fields inside multiline fences', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 370, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se cleanup' },
    {
      id: 371, kind: 'report', from: 'se', reply_to: 370, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: cleanup target: node-2\n```' }),
    },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1);
  assert.equal(pending[0].item, 'cleanup');
  assert.equal(pending[0].target, 'node-2');
});

test('findApprovalDecision rejects prose tails, separate-sentence holds, and raw Chinese notes', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 401, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 402, kind: 'report', from: 'se', reply_to: 401, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  const prose = [
    ...base,
    { id: 403, kind: 'msg', from: 'lead', reply_to: 402, ts: now - 3500, body: 'Approved (seed-swap) looks fine.' },
    { id: 404, kind: 'msg', from: 'lead', reply_to: 402, ts: now - 3400, body: 'Approved (seed-swap) is ready for review.' },
    { id: 405, kind: 'msg', from: 'lead', reply_to: 402, ts: now - 3300, body: 'Approved (seed-swap) — actually hold off.' },
    { id: 406, kind: 'msg', from: 'lead', reply_to: 402, ts: now - 3200, body: 'Approved (seed-swap). Do not proceed.' },
    { id: 407, kind: 'msg', from: 'lead', reply_to: 402, ts: now - 3100, body: 'Approved (seed-swap). Hold off until review.' },
    { id: 408, kind: 'msg', from: 'lead', reply_to: 402, ts: now - 3000, body: 'Approved (seed-swap), 原因: hold off until CI' },
  ];
  assert.equal(findApprovalDecision(prose, 402, 'seed-swap'), null);
  assert.equal(collectPendingApprovals(prose, null, now).length, 1);

  const decided = [...prose, { id: 409, kind: 'msg', from: 'lead', reply_to: 402, ts: now - 2000, body: 'Approved (seed-swap), go ahead' }];
  assert.equal(findApprovalDecision(decided, 402, 'seed-swap')?.act, 'approve');
  assert.equal(collectPendingApprovals(decided, null, now).length, 0);
});

test('duplicate item labels in one message stay ambiguous and locks key by block id', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 410, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 411, kind: 'report', from: 'se', reply_to: 410, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: deploy\ntarget: host-a\n```\n```relay-approve\nitem: deploy\ntarget: host-b\n```',
      }),
    },
  ];
  const ambiguous = [
    ...base,
    { id: 412, kind: 'task', from: 'lead', to: ['@se'], reply_to: 411, ts: now - 3000, body: '@se [APPROVED #411 · deploy] go' },
    { id: 413, kind: 'msg', from: 'lead', reply_to: 411, ts: now - 2500, body: 'Approved (deploy).' },
  ];
  const pending = collectPendingApprovals(ambiguous, null, now);
  assert.equal(pending.length, 2, 'item-only decision must not clear two same-label blocks in one message');
  assert.equal(findApprovalDecision(ambiguous, 411, 'deploy'), null);

  // Explicit all-items tag for the message resolves both blocks.
  const allItems = [...base, { id: 414, kind: 'task', from: 'lead', to: ['@se'], reply_to: 411, ts: now - 2000, body: '@se [APPROVED #411] go' }];
  assert.equal(collectPendingApprovals(allItems, null, now).length, 0);

  // Optimistic lock for one block id leaves its same-label sibling pending.
  const locked = collectPendingApprovals(base, { 'approve:411:0': { mode: 'approve', ts: now - 1000 } }, now);
  assert.equal(locked.length, 1);
  assert.equal(locked[0].id, 'approve:411:1');
});

test('legacy root decision resolves when root exists but its own parent is truncated', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 500, kind: 'task', from: 'lead', to: ['@se'], reply_to: 499, ts: now - 5000, body: '@se deploy' },
    {
      id: 501, kind: 'report', from: 'se', reply_to: 500, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: deploy\ntarget: host-a\n```' }),
    },
    { id: 502, kind: 'task', from: 'lead', to: ['@se'], reply_to: 500, ts: now - 3000, body: '@se Approved (deploy). go' },
  ];
  assert.equal(findApprovalDecision(msgs, 501, 'deploy')?.act, 'approve');
  assert.equal(collectPendingApprovals(msgs, null, now).length, 0);
});

test('default approval alias matches legacy Approval request #msgId tags and locks symmetrically', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 510, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se cleanup' },
    {
      id: 511, kind: 'report', from: 'se', reply_to: 510, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\ntarget: host-a\n```' }),
    },
  ];
  const legacyTag = [
    ...base,
    { id: 512, kind: 'task', from: 'lead', to: ['@se'], reply_to: 511, ts: now - 3000, body: '@se [APPROVED #511 · Approval request #511] go' },
  ];
  assert.equal(collectPendingApprovals(legacyTag, null, now).length, 0);
  assert.equal(collectPendingApprovals(base, { '511:Approval request #511': { mode: 'approve', ts: now - 1000 } }, now).length, 0);
});

test('conflicting tag and clause decisions in one message do not resolve', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 520, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 521, kind: 'report', from: 'se', reply_to: 520, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
    { id: 522, kind: 'task', from: 'lead', to: ['@se'], reply_to: 521, ts: now - 3000, body: '@se [APPROVED #521 · seed-swap] Actually, rejected (seed-swap).' },
  ];
  assert.equal(findApprovalDecision(msgs, 521, 'seed-swap'), null);
  assert.equal(collectPendingApprovals(msgs, null, now).length, 1);
});

test('flattened approval fields keep to: @agent separate from prose to: values', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 530, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se cleanup' },
    {
      id: 531, kind: 'report', from: 'se', reply_to: 530, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve id: cleanup to: @se target: node-2```' }),
    },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1);
  assert.equal(pending[0].item, 'cleanup');
  assert.equal(pending[0].target, 'node-2');
});

test('coordinated narration sentences and separate conditional/negated sentences do not resolve', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 601, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 602, kind: 'report', from: 'se', reply_to: 601, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  for (const [id, body] of [
    [603, 'It was reviewed and approved.'],
    [604, 'The PR was reviewed and approved (seed-swap).'],
    [605, 'Approved (seed-swap). Only if CI passes.'],
    [606, 'Approved (seed-swap). After review.'],
    [607, 'Approved (seed-swap). Not final.'],
  ]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 602, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 602, 'seed-swap'), null, body);
    assert.equal(collectPendingApprovals(msgs, null, now).length, 1, body);
  }
});

test('tag decisions reject trailing hold/cancel words and conflicting later tags', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 611, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 612, kind: 'report', from: 'se', reply_to: 611, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  for (const [id, body] of [
    [613, '[APPROVED #612 · seed-swap] hold off'],
    [614, '[APPROVED #612 · seed-swap] cancel it'],
    [615, '[APPROVED #612 · seed-swap]，约束条件：x [REJECTED #612 · seed-swap]'],
  ]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 612, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 612, 'seed-swap'), null, body);
    assert.equal(collectPendingApprovals(msgs, null, now).length, 1, body);
  }
});

test('duplicate labels resolve via block-discriminated tag/direct reply and ignore legacy locks', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 620, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 621, kind: 'report', from: 'se', reply_to: 620, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: deploy\ntarget: host-a\n```\n```relay-approve\nitem: deploy\ntarget: host-b\n```',
      }),
    },
  ];
  const suffixed = [
    ...base,
    { id: 622, kind: 'task', from: 'lead', to: ['@se'], reply_to: 621, ts: now - 3000, body: '@se [APPROVED #621 · item=\'deploy\' block=2] go' },
  ];
  const afterTag = collectPendingApprovals(suffixed, null, now);
  assert.equal(afterTag.length, 1);
  assert.equal(afterTag[0].id, 'approve:621:0');
  assert.equal(findApprovalDecision(suffixed, 621, 'deploy', 1)?.act, 'approve');
  assert.equal(findApprovalDecision(suffixed, 621, 'deploy', 0), null);

  // Direct replies have no structured block discriminator; duplicate labels stay pending.
  const direct = [...base, { id: 623, kind: 'msg', from: 'lead', reply_to: 621, ts: now - 2500, body: 'Approved (deploy #1).' }];
  assert.equal(collectPendingApprovals(direct, null, now).length, 2);

  // Legacy per-item lock key must not resolve duplicate-label blocks.
  assert.equal(collectPendingApprovals(base, { '621:deploy': { mode: 'approve', ts: now - 1000 } }, now).length, 2);
});

test('nested descendants under a truncated parent share one root for ambiguity checks', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    {
      id: 101, kind: 'report', from: 'se', reply_to: 100, ts: now - 5000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: deploy\ntarget: host-a\n```' }),
    },
    {
      id: 102, kind: 'report', from: 'fd', reply_to: 101, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: deploy\ntarget: host-b\n```' }),
    },
    { id: 103, kind: 'task', from: 'lead', to: ['@se'], reply_to: 100, ts: now - 3000, body: '@se Approved (deploy). go' },
  ];
  assert.equal(findApprovalDecision(msgs, 101, 'deploy'), null);
  assert.equal(collectPendingApprovals(msgs, null, now).length, 2);
});

test('tags reject blockers in earlier clauses/sentences and parenthetical conditions in direct replies', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 631, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 632, kind: 'report', from: 'se', reply_to: 631, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  for (const [id, body] of [
    [633, 'If CI passes, [APPROVED #632 · seed-swap]'],
    [634, 'Maybe later and [APPROVED #632 · seed-swap]'],
    [635, 'If CI passes.\n[APPROVED #632 · seed-swap]'],
    [636, 'Approved (seed-swap) (if CI passes)'],
    [637, 'Approved (seed-swap) (pending QA)'],
    [638, 'Approved (if CI passes) (seed-swap)'],
    [639, 'Approved (seed-swap) (hold off)'],
    [640, 'Approved (seed-swap) and reverted'],
    [641, 'Approved (seed-swap) and deployed'],
  ]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 632, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 632, 'seed-swap'), null, body);
    assert.equal(collectPendingApprovals(msgs, null, now).length, 1, body);
  }
});

test('alias-identical labels in one message are ambiguous and block-discriminated', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 650, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se cleanup' },
    {
      id: 651, kind: 'report', from: 'se', reply_to: 650, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\ntarget: host-a\n```\n```relay-approve\nitem: Approval request #651\ntarget: host-b\n```',
      }),
    },
  ];
  const pending = collectPendingApprovals(base, null, now);
  assert.equal(pending.length, 2);
  assert.ok(pending.every(p => p.ambiguousLabel === true));

  const rawTag = [...base, { id: 652, kind: 'task', from: 'lead', to: ['@se'], reply_to: 651, ts: now - 3000, body: '@se [APPROVED #651 · approval] go' }];
  assert.equal(collectPendingApprovals(rawTag, null, now).length, 2);
  const legacyLock = collectPendingApprovals(base, { '651:approval': { mode: 'approve', ts: now - 1000 } }, now);
  assert.equal(legacyLock.length, 2);

  const suffixed = [...base, { id: 653, kind: 'task', from: 'lead', to: ['@se'], reply_to: 651, ts: now - 2500, body: '@se [APPROVED #651 · item=\'approval\' block=1] go' }];
  const after = collectPendingApprovals(suffixed, null, now);
  assert.equal(after.length, 1);
  assert.equal(after[0].id, 'approve:651:1');
});

test('legacy root decision rejects suffixed label when duplicate blocks exist', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 660, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 661, kind: 'report', from: 'se', reply_to: 660, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: deploy\ntarget: host-a\n```\n```relay-approve\nitem: deploy\ntarget: host-b\n```',
      }),
    },
    { id: 662, kind: 'task', from: 'lead', to: ['@se'], reply_to: 660, ts: now - 3000, body: '@se Approved (deploy #1). go' },
  ];
  assert.equal(findApprovalDecision(msgs, 661, 'deploy', 0), null);
  assert.equal(collectPendingApprovals(msgs, null, now).length, 2);
});

test('imperative and request phrasing never resolves pending approvals', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 671, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 672, kind: 'report', from: 'se', reply_to: 671, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  for (const [id, body] of [
    [673, 'Please approve (seed-swap).'],
    [674, 'Please approve.'],
    [675, 'Approve now.'],
    [676, 'Approve please.'],
    [677, 'Please review and approve.'],
    [678, 'Please review and approve (seed-swap).'],
    [679, 'Let me review and approve (seed-swap).'],
    [680, 'We need to review and approve (seed-swap).'],
    [681, 'Do not review and approve (seed-swap).'],
  ]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 672, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 672, 'seed-swap'), null, body);
    assert.equal(collectPendingApprovals(msgs, null, now).length, 1, body);
  }
});

test('canonical tags resolve item labels that contain blocker words', () => {
  const now = 1_798_720_000_000;
  for (const [i, item] of ['pending-migration', 'after-hours', 'not-ready', 'wait-for-ci'].entries()) {
    const baseId = 700 + i * 10;
    const msgs = [
      { id: baseId, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: `@se ${item}` },
      {
        id: baseId + 1, kind: 'report', from: 'se', reply_to: baseId, ts: now - 4000,
        body: JSON.stringify({ v: 1, status: 'ok', narrative: `\`\`\`relay-approve\nitem: ${item}\ntarget: host-a\n\`\`\`` }),
      },
      {
        id: baseId + 2, kind: 'task', from: 'lead', to: ['@se'], reply_to: baseId + 1, ts: now - 3000,
        body: `@se [APPROVED #${baseId + 1} · ${item}] 操作员已批准「${item}」。请严格注意端口隔离、临时目录与生产保护，按批准范围继续执行后续步骤。`,
      },
    ];
    assert.equal(collectPendingApprovals(msgs, null, now).length, 0, item);
    assert.equal(findApprovalDecision(msgs, baseId + 1, item)?.act, 'approve', item);
  }
});

test('structured block discriminator does not collide with a literal deploy #1 label', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 741, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 742, kind: 'report', from: 'se', reply_to: 741, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: deploy\ntarget: host-a\n```\n```relay-approve\nitem: deploy\ntarget: host-b\n```\n```relay-approve\nitem: deploy #1\ntarget: host-c\n```',
      }),
    },
  ];
  const structured = [...base, { id: 743, kind: 'task', from: 'lead', to: ['@se'], reply_to: 742, ts: now - 3000, body: '@se [APPROVED #742 · item=\'deploy\' block=1] go' }];
  const after = collectPendingApprovals(structured, null, now);
  assert.equal(after.length, 2);
  assert.deepEqual(after.map(p => p.id).sort(), ['approve:742:1', 'approve:742:2']);

  const literal = [...base, { id: 744, kind: 'task', from: 'lead', to: ['@se'], reply_to: 742, ts: now - 2500, body: '@se [APPROVED #742 · deploy #1] go' }];
  const literalAfter = collectPendingApprovals(literal, null, now);
  assert.equal(literalAfter.length, 2);
  assert.deepEqual(literalAfter.map(p => p.id).sort(), ['approve:742:0', 'approve:742:1']);
});

test('relay-approve examples inside ordinary code fences are not pending approvals', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 751, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se doc' },
    {
      id: 752, kind: 'report', from: 'se', reply_to: 751, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: 'Example:\n````text\n```relay-approve\nitem: phantom\ntarget: host-a\n```\n````\n\n```relay-approve\nitem: real\ntarget: host-b\n```',
      }),
    },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1);
  assert.equal(pending[0].item, 'real');
  assert.equal(pending[0].target, 'host-b');
});

test('blockers inside quotes, inline code, fences, and blockquotes still veto decisions', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 761, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 762, kind: 'report', from: 'se', reply_to: 761, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  for (const [id, body] of [
    [763, 'Approved (seed-swap) "if CI passes"'],
    [764, 'Approved (seed-swap) `hold off until review`'],
    [765, 'Approved (seed-swap)\n> hold off'],
    [766, '[APPROVED #762 · seed-swap]\n```text\nhold off\n```'],
  ]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 762, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 762, 'seed-swap'), null, body);
    assert.equal(collectPendingApprovals(msgs, null, now).length, 1, body);
  }
});

test('multi-backtick code, nested fences, and lazy blockquotes hide quoted decisions', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 771, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 772, kind: 'report', from: 'se', reply_to: 771, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  for (const [id, body] of [
    [773, '``[APPROVED #772 · seed-swap]``'],
    [774, '``Approved (seed-swap)``'],
    [775, '> quoted example\n[APPROVED #772 · seed-swap]'],
    [776, '````\n```\n[APPROVED #772 · seed-swap]\n```\n````'],
  ]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 772, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 772, 'seed-swap'), null, body);
    assert.equal(collectPendingApprovals(msgs, null, now).length, 1, body);
  }
});

test('tags reject arbitrary trailing prose and hand-written reason notes', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 781, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 782, kind: 'report', from: 'se', reply_to: 781, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  for (const [id, body] of [
    [783, '@se [APPROVED #782 · seed-swap] check thread'],
    [784, 'Please [APPROVED #782 · seed-swap] see above'],
    [785, '[APPROVED #782 · seed-swap], 原因: hold off until review'],
  ]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 782, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 782, 'seed-swap'), null, body);
    assert.equal(collectPendingApprovals(msgs, null, now).length, 1, body);
  }
});

test('sibling item labels containing blocker words do not veto a target approval', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 791, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 792, kind: 'report', from: 'se', reply_to: 791, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: seed-swap\ntarget: host-a\n```\n```relay-approve\nitem: pending-migration\ntarget: host-b\n```',
      }),
    },
  ];
  const msgs = [...base, { id: 793, kind: 'msg', from: 'lead', reply_to: 792, ts: now - 3000, body: 'Approved (seed-swap) (pending-migration).' }];
  assert.equal(findApprovalDecision(msgs, 792, 'seed-swap')?.act, 'approve');
  assert.equal(findApprovalDecision(msgs, 792, 'pending-migration'), null);
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1);
  assert.equal(pending[0].item, 'pending-migration');
});

test('multiline approval prose with field-like words is not parsed as approval fields', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 801, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se doc' },
    {
      id: 802, kind: 'report', from: 'se', reply_to: 801, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nWe need approval for item: deploy and target: node-1\n```' }),
    },
  ];
  assert.equal(collectPendingApprovals(msgs, null, now).length, 0);
});

test('coordinated opposing decisions and trailing contradictions do not resolve', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 811, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 812, kind: 'report', from: 'se', reply_to: 811, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  for (const [id, body] of [
    [813, 'Approved (seed-swap) and rejected'],
    [814, 'Approved (seed-swap), but rejected'],
    [815, 'Approved (seed-swap) and not approved'],
    [816, '[APPROVED #812 · seed-swap] rejected by CI'],
    [817, '[APPROVED #812 · seed-swap] no'],
    [818, '[REJECTED #812 · seed-swap] approved by CI'],
    [819, 'We saw this in the previous run. [APPROVED #812 · seed-swap]'],
    [820, 'Examples:\n1. [APPROVED #812 · seed-swap]'],
    [821, 'Approved "seed"'],
  ]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 812, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 812, 'seed-swap'), null, body);
    assert.equal(collectPendingApprovals(msgs, null, now).length, 1, body);
  }
});

test('literal label ending with block=2 is not parsed as a structured discriminator', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 831, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 832, kind: 'report', from: 'se', reply_to: 831, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: deploy\ntarget: host-a\n```\n```relay-approve\nitem: deploy block=2\ntarget: host-b\n```',
      }),
    },
  ];
  const msgs = [...base, { id: 833, kind: 'task', from: 'lead', to: ['@se'], reply_to: 832, ts: now - 3000, body: '@se [APPROVED #832 · deploy block=2] go' }];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1);
  assert.equal(pending[0].id, 'approve:832:0');
  assert.equal(pending[0].item, 'deploy');
});

test('leading to: @agent flattened approval splits remaining fields', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 841, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se cleanup' },
    {
      id: 842, kind: 'report', from: 'se', reply_to: 841, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve to: @se target: node-2 item: cleanup```' }),
    },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1);
  assert.equal(pending[0].item, 'cleanup');
  assert.equal(pending[0].target, 'node-2');
});

test('parenthetical tokens and extra condition words do not bypass blockers', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 851, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 852, kind: 'report', from: 'se', reply_to: 851, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  for (const [id, body] of [
    [853, 'Approved (seed-swap), hold off (until CI)'],
    [854, 'Approved (seed-swap), do not proceed (yet)'],
    [855, 'Approved (seed-swap), if CI passes (really)'],
    [856, '[APPROVED #852 · seed-swap], if CI passes (really)'],
    [857, 'Approved (seed-swap). Provided CI is green.'],
    [858, 'Approved (seed-swap). Subject to review.'],
    [859, '[APPROVED #852 · seed-swap]. Assuming QA signs off.'],
    [860, 'Approved (seed-swap). Before staging.'],
  ]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 852, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 852, 'seed-swap'), null, body);
    assert.equal(collectPendingApprovals(msgs, null, now).length, 1, body);
  }
});

test('structured tag item labels with quote and bracket characters stay resolvable', () => {
  const now = 1_798_720_000_000;
  const label = "it's] block=2";
  const base = [
    { id: 871, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 872, kind: 'report', from: 'se', reply_to: 871, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: `\`\`\`relay-approve\nitem: ${label}\ntarget: host-a\n\`\`\`\n\`\`\`relay-approve\nitem: ${label}\ntarget: host-b\n\`\`\``,
      }),
    },
  ];
  const encoded = encodeURIComponent(label).replace(/'/g, '%27');
  const msgs = [
    ...base,
    { id: 873, kind: 'task', from: 'lead', to: ['@se'], reply_to: 872, ts: now - 3000, body: `@se [APPROVED #872 · item='${encoded}' block=1] go` },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1);
  assert.equal(pending[0].id, 'approve:872:1');
  assert.equal(pending[0].item, label);
});

test('trailing contradictory sentences veto a parsed decision or tag', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 881, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se swap' },
    {
      id: 882, kind: 'report', from: 'se', reply_to: 881, ts: now - 4000,
      body: JSON.stringify({ v: 1, status: 'ok', narrative: '```relay-approve\nitem: seed-swap\ntarget: host-b\n```' }),
    },
  ];
  for (const [id, body] of [
    [883, 'Approved (seed-swap). No.'],
    [884, 'Approved (seed-swap). I changed my mind.'],
    [885, '[APPROVED #882 · seed-swap]. No.'],
  ]) {
    const msgs = [...base, { id, kind: 'msg', from: 'lead', reply_to: 882, ts: now - 3000, body }];
    assert.equal(findApprovalDecision(msgs, 882, 'seed-swap'), null, body);
    assert.equal(collectPendingApprovals(msgs, null, now).length, 1, body);
  }
  const benign = [...base, { id: 886, kind: 'msg', from: 'lead', reply_to: 882, ts: now - 2000, body: 'Approved (seed-swap). go' }];
  assert.equal(findApprovalDecision(benign, 882, 'seed-swap')?.act, 'approve');
});

test('block-discriminated canonical confirmation resolves duplicate blocker-word labels', () => {
  const now = 1_798_720_000_000;
  const base = [
    { id: 891, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se migrate' },
    {
      id: 892, kind: 'report', from: 'se', reply_to: 891, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve\nitem: pending-migration\ntarget: host-a\n```\n```relay-approve\nitem: pending-migration\ntarget: host-b\n```',
      }),
    },
  ];
  const msgs = [
    ...base,
    {
      id: 893, kind: 'task', from: 'lead', to: ['@se'], reply_to: 892, ts: now - 3000,
      body: "@se [APPROVED #892 · item='pending-migration' block=1] 操作员已批准「pending-migration (block 1)」。请严格注意端口隔离、临时目录与生产保护，按批准范围继续执行后续步骤。",
    },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 1);
  assert.equal(pending[0].id, 'approve:892:1');
});

test('multiple inline flattened approvals on one line are all extracted', () => {
  const now = 1_798_720_000_000;
  const msgs = [
    { id: 901, kind: 'task', from: 'lead', to: ['@se'], reply_to: 0, ts: now - 5000, body: '@se deploy' },
    {
      id: 902, kind: 'report', from: 'se', reply_to: 901, ts: now - 4000,
      body: JSON.stringify({
        v: 1, status: 'ok',
        narrative: '```relay-approve id: deploy target: host-a``` and ```relay-approve id: deploy target: host-b```',
      }),
    },
  ];
  const pending = collectPendingApprovals(msgs, null, now);
  assert.equal(pending.length, 2);
  assert.deepEqual(pending.map(p => p.target).sort(), ['host-a', 'host-b']);
  assert.ok(pending.every(p => p.ambiguousLabel === true));
});

import { classifyEvidence, collectEvidenceViews, renderEvidenceCard } from '../dist/lib/operator-view.js';

const EV_COMMIT = 'c26aa711dc52b4d5f3d9f2c1b7a6e5d4c3b2a190';
const EV_CRIT = 'e'.repeat(64);
const EV_DIGEST = 'f'.repeat(64);

test('classifyEvidence models valid, unknown, expired, and revoked evidence states', () => {
  const base = {
    digest: EV_DIGEST, receipt_type: 'gate_release', schema_version: 1,
    source_commit: EV_COMMIT, criteria_sha256: EV_CRIT, artifact_digest: EV_DIGEST,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'smq_mirror',
    attestation: 'readback:cf#1', expires_ts: 2_000_000,
  };
  const valid = classifyEvidence(base, 1_000_000);
  assert.equal(valid.state, 'valid');
  assert.equal(valid.canPass, true);
  assert.match(valid.freshness, /expires in/);

  const expired = classifyEvidence(base, 3_000_000);
  assert.equal(expired.state, 'expired');
  assert.equal(expired.canPass, false);

  const revoked = classifyEvidence({ ...base, revoked: true, revoked_by: 'lead' }, 1_000_000);
  assert.equal(revoked.state, 'revoked');
  assert.match(revoked.reason, /revoked by lead/);
  assert.equal(revoked.canPass, false);

  const unknown = classifyEvidence({ ...base, schema_version: 2, artifact_digest: 'not-hex' }, 1_000_000);
  assert.equal(unknown.state, 'unknown');
  assert.equal(unknown.canPass, false);
  assert.match(unknown.reason, /schema_version/);
});

test('producer_reported evidence cannot pass and views expose principals and digests', () => {
  const views = collectEvidenceViews([{
    digest: EV_DIGEST, receipt_type: 'test', schema_version: 1,
    source_commit: EV_COMMIT, criteria_sha256: EV_CRIT, artifact_digest: EV_DIGEST,
    verification_level: 'producer_reported', producer_principal: 'e2e',
    verdict: 'pass', scope: 'unit',
  }], 1000);
  assert.equal(views.length, 1);
  assert.equal(views[0].state, 'unknown');
  assert.equal(views[0].canPass, false);
  assert.equal(views[0].producerPrincipal, 'e2e');
  assert.equal(views[0].digest, EV_DIGEST);
  assert.equal(views[0].criteriaSha256, EV_CRIT);
});

test('renderEvidenceCard exposes digest, commit, criteria, level, principals, and states', () => {
  const record = {
    digest: EV_DIGEST, receipt_type: 'gate_release', schema_version: 1,
    source_commit: EV_COMMIT, criteria_sha256: EV_CRIT, artifact_digest: EV_DIGEST,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'smq_mirror',
    attestation: 'readback:cf#1', expires_ts: 2_000_000,
  };
  const html = renderEvidenceCard(record, 1_000_000);
  assert.match(html, /ev-valid/);
  assert.match(html, new RegExp(EV_DIGEST));
  assert.match(html, new RegExp(EV_COMMIT));
  assert.match(html, new RegExp(EV_CRIT));
  assert.match(html, /independently_read/);
  assert.match(html, /producer<\/dt><dd>e2e/);
  assert.match(html, /verifier<\/dt><dd>verifier-svc/);
  assert.match(html, /can pass gate/);
  assert.match(html, /expires in/);

  const expired = renderEvidenceCard(record, 3_000_000);
  assert.match(expired, /ev-expired/);
  assert.match(expired, /cannot pass gate/);

  const revoked = renderEvidenceCard({ ...record, revoked: true, revoked_by: 'lead' }, 1_000_000);
  assert.match(revoked, /ev-revoked/);
  assert.match(revoked, /revoked by lead/);

  const unknown = renderEvidenceCard({ ...record, schema_version: 2 }, 1_000_000);
  assert.match(unknown, /ev-unknown/);
  assert.match(unknown, /cannot pass gate/);
});

test('classifyEvidence rejects malformed fields and renderEvidenceCard ignores null', () => {
  const base = {
    digest: EV_DIGEST, receipt_type: 'gate_release', schema_version: 1,
    source_commit: EV_COMMIT, criteria_sha256: EV_CRIT, artifact_digest: EV_DIGEST,
    verification_level: 'independently_read', producer_principal: 'e2e',
    verifier_principal: 'verifier-svc', verdict: 'pass', scope: 'smq_mirror',
    attestation: 'readback:cf#1',
  };
  const bads = [
    { ...base, receipt_type: 'bad' },
    { ...base, source_commit: 'xyz' },
    { ...base, target_sha: 'xyz' },
    { ...base, criteria_sha256: 'xyz' },
    { ...base, digest: 'xyz', artifact_digest: 'xyz' },
    { ...base, verification_level: 'bad' },
    { ...base, producer_principal: 'bad name!' },
    { ...base, verdict: 'bad' },
    { ...base, scope: '' },
    { ...base, window: 'bad window!' },
    { ...base, expires_ts: -1 },
    { ...base, verifier_principal: '' },
    { ...base, verifier_principal: 'bad name!' },
    { ...base, verifier_principal: 'e2e' },
    { ...base, attestation: '' },
    { ...base, attestation: 'bad\u0001' },
    { ...base, verification_level: 'producer_reported', verifier_principal: 'verifier-svc' },
  ];
  for (const bad of bads) {
    const v = classifyEvidence(bad, 1000);
    assert.equal(v.state, 'unknown', JSON.stringify(bad));
    assert.equal(v.canPass, false);
  }
  assert.equal(renderEvidenceCard(null), '');
});
