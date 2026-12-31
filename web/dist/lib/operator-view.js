// Operator clarity primitives: centralized Approvals queue, human-readable
// Task Brief parsing, Session Context Health evaluation, and Executive Brief
// synthesis (mirrors `web/spec/operator_clarity_approvals.ts`).
function unwrapNarrative(body) {
    const s = String(body || '').trim();
    if (s.startsWith('{')) {
        try {
            const j = JSON.parse(s);
            if (typeof j.narrative === 'string')
                return j.narrative;
        }
        catch {
            const m = /"narrative"\s*:\s*"((?:[^"\\]|\\.)*)/.exec(s);
            if (m)
                return m[1].replace(/\\n/g, '\n').replace(/\\"/g, '"').replace(/\\\\/g, '\\');
        }
    }
    return s;
}
/**
 * Collect all unresolved `relay-approve` requests and `review_escalation`
 * decisions across the canonical state window into one centralized list
 * (enforces TLA+ `invApprovalsCentralized`).
 */
export function collectPendingApprovals(messages, apLocks, nowMs = Date.now()) {
    const list = Array.isArray(messages) ? messages : [];
    const byId = new Map();
    for (const m of list)
        if (m && Number(m.id) > 0)
            byId.set(Number(m.id), m);
    const rootOf = (m) => {
        let cur = m;
        let guard = 0;
        while (cur && Number(cur.reply_to) > 0 && byId.has(Number(cur.reply_to)) && guard++ < 20) {
            cur = byId.get(Number(cur.reply_to));
        }
        return Number(cur?.id || m?.reply_to || m?.id || 0);
    };
    // Track explicit human decisions (`lead` replies) by root thread, direct
    // reply target, and explicit `[APPROVED #<id>]` / `[REJECTED #<id>]` tags
    // so Approvals list and in-task approval gates stay 100% synchronized even
    // when parent ancestors fall outside the state window.
    const latestHumanDecisionByRoot = new Map();
    const latestHumanDecisionByTarget = new Map();
    const latestReportByRoot = new Map();
    const leadMessages = [];
    for (const m of list) {
        if (!m || !Number(m.id))
            continue;
        const rid = rootOf(m);
        const mid = Number(m.id);
        const rt = Number(m.reply_to || 0);
        if (String(m.from || '') === 'lead') {
            leadMessages.push(m);
            if (rt > 0) {
                if (mid > (latestHumanDecisionByRoot.get(rid) || 0))
                    latestHumanDecisionByRoot.set(rid, mid);
                if (mid > (latestHumanDecisionByTarget.get(rt) || 0))
                    latestHumanDecisionByTarget.set(rt, mid);
            }
            const b = String(m.body || '');
            for (const tm of b.matchAll(/\[(?:APPROVED|REJECTED)\s+#(\d+)\b/gi)) {
                const refId = Number(tm[1] || 0);
                if (refId > 0 && mid > (latestHumanDecisionByTarget.get(refId) || 0)) {
                    latestHumanDecisionByTarget.set(refId, mid);
                }
            }
        }
        if (m.kind === 'report' && mid > (latestReportByRoot.get(rid) || 0)) {
            latestReportByRoot.set(rid, mid);
        }
    }
    const isItemResolved = (mid, rid, item) => {
        if ((latestHumanDecisionByTarget.get(mid) || 0) > mid)
            return true;
        if ((latestHumanDecisionByRoot.get(rid) || 0) > mid)
            return true;
        if (apLocks) {
            const lock = apLocks[`${mid}:${item}`] || apLocks[`${mid}:approval`];
            if (lock && (!lock.ts || nowMs - Number(lock.ts) < 24 * 3600 * 1000))
                return true;
        }
        for (const lm of leadMessages) {
            if (Number(lm.id) <= mid)
                continue;
            const lb = String(lm.body || '');
            if (new RegExp(`\\[(?:APPROVED|REJECTED)\\s+#${mid}\\b`, 'i').test(lb)) {
                if (!lb.includes('· ') || lb.includes(`· ${item}]`))
                    return true;
            }
            if ((Number(lm.reply_to || 0) === mid || Number(lm.reply_to || 0) === rid) && item && lb.includes(`(${item})`) && /\b(?:Approved|Rejected)\b/i.test(lb)) {
                return true;
            }
        }
        return false;
    };
    const out = [];
    for (const m of list) {
        if (!m || !Number(m.id))
            continue;
        const mid = Number(m.id);
        const rid = rootOf(m);
        const tid = (m.kind === 'report' || m.kind === 'review_escalation') && Number(m.reply_to || 0) > 0
            ? Number(m.reply_to)
            : mid;
        const ts = Number(m.ts || 0);
        const decidedAfter = (latestHumanDecisionByRoot.get(rid) || 0) > mid
            || (latestHumanDecisionByTarget.get(mid) || 0) > mid;
        if (m.kind === 'review_escalation') {
            const closedByReport = (latestReportByRoot.get(rid) || 0) > mid;
            if (decidedAfter || closedByReport)
                continue;
            const body = String(m.body || '').trim();
            out.push({
                id: `esc:${mid}`,
                kind: 'escalation',
                msgId: mid,
                taskId: tid,
                rootId: rid,
                from: String(m.from || 'system'),
                item: `Review SLA escalation (#${m.reply_to || mid})`,
                target: `#${tid}`,
                scope: body.slice(0, 140),
                risks: '10m review SLA exceeded — operator decision required',
                ts,
            });
            continue;
        }
        const nar = unwrapNarrative(m.body);
        if (!/```relay-approve\b/i.test(nar))
            continue;
        let idx = 0;
        for (const bm of nar.matchAll(/```relay-approve\s*\n([\s\S]*?)```/gi)) {
            const block = bm[1] || '';
            const field = (name) => {
                const re = new RegExp(`^\\s*${name}\\s*:\\s*(.+)$`, 'im');
                const mm = re.exec(block);
                return mm ? mm[1].trim() : '';
            };
            const item = field('item') || field('action') || `Approval request #${mid}`;
            if (isItemResolved(mid, rid, item)) {
                idx++;
                continue;
            }
            out.push({
                id: `approve:${mid}:${idx++}`,
                kind: 'approve',
                msgId: mid,
                taskId: tid,
                rootId: rid,
                from: String(m.from || 'agent'),
                item,
                target: field('target') || `#${tid}`,
                scope: field('scope') || '',
                risks: field('risks') || field('constraints') || '',
                ts,
            });
        }
    }
    return out.sort((a, b) => b.ts - a.ts || b.msgId - a.msgId);
}
/**
 * Parse a task prompt that starts with machine contract metadata
 * (`contract_id=... environment=... scope=... covers=... reference_valid=true`)
 * into structured pills plus a clean human-readable goal headline.
 */
export function parseTaskBrief(raw) {
    const s = String(raw || '').replace(/^\s*(?:\|-?\s*)?(?:@\S+\s+)*/, '').trim();
    const grab = (k) => {
        const m = new RegExp(`\\b${k}=([^\\s\\n]+)`, 'i').exec(s);
        return m ? m[1].trim() : '';
    };
    const contractId = grab('contract_id');
    const environment = grab('environment');
    const scope = grab('scope');
    const covers = grab('covers');
    const hasMeta = !!(contractId || environment || scope || covers);
    // Strip machine key=value preamble and `[relay-todo-scheduler ...]` tags for headline.
    let goal = s
        .replace(/\[relay-todo-scheduler[^\]]*\]/gi, '')
        .replace(/\[relay-discuss[^\]]*\]/gi, '')
        .replace(/\b(?:contract_id|environment|scope|covers|reference_valid|reference)=\S+/gi, ' ')
        .replace(/^\s*(?:\|-?\s*)+/, '')
        .replace(/\s+/g, ' ')
        .trim();
    if (!goal && (scope || covers || contractId)) {
        goal = `${scope || covers || contractId}${environment ? ` (${environment})` : ''}`;
    }
    return { goal, contractId, environment, scope, covers, hasMeta };
}
/**
 * Derive deterministic Session Context Health from report metadata notes
 * (`session:`, `context_fit:`, `tokens: thread_in=... cache=... out=... turns=...`).
 * Mirrors TLA+ `invContextHealthBounded`.
 */
export function parseSessionContextHealth(notes, maxTokensK = 400) {
    const list = Array.isArray(notes) ? notes.map(n => String(n || '').trim()) : [];
    let sessionId = '';
    let runner = '';
    let tokensInK = 0;
    let cachePct = 0;
    let turns = 0;
    let fitLabel = '';
    for (const s of list) {
        const sm = /^session:\s*([^\s(]+)(?:\s*\(([^)]+)\))?/i.exec(s);
        if (sm) {
            sessionId = sm[1];
            runner = sm[2] || '';
        }
        const fm = /^context_fit:\s*([^\s(]+)(?:\s*\(([^)]+)\))?/i.exec(s);
        if (fm) {
            fitLabel = fm[1].toLowerCase();
        }
        const tm = /^tokens:\s*(.+)$/i.exec(s);
        if (tm) {
            const body = tm[1];
            const inM = /thread_in=(\d+(?:\.\d+)?)(k|m)?/i.exec(body);
            if (inM) {
                const val = Number(inM[1]);
                const unit = (inM[2] || '').toLowerCase();
                tokensInK = unit === 'm' ? val * 1000 : unit === 'k' ? val : val / 1000;
            }
            const caM = /cache=(\d+(?:\.\d+)?)%/i.exec(body);
            if (caM)
                cachePct = Math.round(Number(caM[1]));
            const tuM = /turns=(\d+)/i.exec(body);
            if (tuM)
                turns = Number(tuM[1]);
        }
    }
    if (!sessionId && !fitLabel && !tokensInK && !turns)
        return null;
    const budgetPct = Math.min(100, Math.round((tokensInK / Math.max(1, maxTokensK)) * 100));
    let tier = 'healthy';
    if (fitLabel === 'fresh' || (turns <= 1 && cachePct === 0)) {
        tier = 'cold';
    }
    else if (budgetPct >= 75 || turns >= 20) {
        tier = 'heavy';
    }
    else if (budgetPct >= 45 || turns >= 10 || (turns >= 3 && cachePct < 20)) {
        tier = 'warm';
    }
    else {
        tier = 'healthy';
    }
    const parts = [`ctx ${tier}`];
    if (budgetPct > 0)
        parts.push(`${budgetPct}%`);
    if (cachePct > 0)
        parts.push(`cache ${cachePct}%`);
    if (turns > 0)
        parts.push(`${turns}t`);
    return {
        sessionId,
        runner,
        tier,
        tokensInK: Number(tokensInK.toFixed(1)),
        budgetPct,
        cachePct,
        turns,
        fitLabel,
        summary: parts.join(' · '),
    };
}
