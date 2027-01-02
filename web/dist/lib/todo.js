// Auto-Todo & Context Regression Discovery Engine.
// Deterministically infers unclosed operational todos (permissions, CI/MR waits,
// E2E verification, seed-node rollout, nmem/harness sedimentation, and Lark/chat
// context drift) directly from Relay loop history, gated by the lightweight
// `todo-value` small model (`todo-model.ts`).
import { scoreTodoValue } from './todo-model.js?v=c094e37b';
const CAT_META = {
    permission: { label: '权限卡点', priority: 'P0' },
    ci_mr: { label: 'CI/MR验收', priority: 'P0' },
    e2e: { label: 'E2E验证', priority: 'P1' },
    seed_rollout: { label: '种子/全量', priority: 'P1' },
    context_drift: { label: '上下文回归', priority: 'P1' },
    contract: { label: '契约未闭环', priority: 'P0' },
    review_sla: { label: 'Review SLA', priority: 'P0' },
    knowledge: { label: '沉淀/Harness', priority: 'P2' },
    continuation: { label: '接力待续', priority: 'P1' },
};
/**
 * Contract-first monotonic ledger across ALL reports in a thread:
 * parses ```relay-contract blocks (`- [ ] <id> ...` / `- [x] <id> ...`).
 * A side-task closing its own item NEVER closes unrelated contract items;
 * only an explicit `- [x] <id>` closes `<id>`.
 */
function collectContractLedger(reports) {
    const ledger = new Map();
    for (const rep of reports) {
        const nar = parseReportPayload(rep?.body || '').narrative;
        const blocks = nar.matchAll(/```relay-contract\s*\n([\s\S]*?)```/gi);
        for (const bm of blocks) {
            for (const rawLine of bm[1].split('\n')) {
                const t = rawLine.trim();
                const m = /^-\s*\[([ xX])\]\s*([A-Za-z0-9_.-]+)(?:\s*\(([^)]+)\))?(?:\s*[—:-]\s*(.*))?$/.exec(t);
                if (!m)
                    continue;
                const done = m[1].toLowerCase() === 'x';
                const id = m[2];
                const meta = m[3] || '';
                const ownerM = /@([A-Za-z0-9_-]+)/.exec(meta + ' ' + (m[4] || ''));
                const prev = ledger.get(id);
                ledger.set(id, {
                    id,
                    done,
                    owner: ownerM ? ownerM[1] : (prev?.owner || ''),
                    evidence: (m[4] || meta || id).trim(),
                    refId: Number(rep.id || 0),
                    ts: Number(rep.ts || 0),
                });
            }
        }
    }
    return ledger;
}
function extractTruncatedJsonString(src, key) {
    const re = new RegExp(`"${key}"\\s*:\\s*"`);
    const m = re.exec(src);
    if (!m)
        return null;
    let i = m.index + m[0].length;
    let out = '';
    while (i < src.length) {
        const ch = src[i++];
        if (ch === '"')
            return out;
        if (ch === '\\') {
            if (i >= src.length)
                break;
            const esc = src[i++];
            switch (esc) {
                case '"':
                    out += '"';
                    break;
                case '\\':
                    out += '\\';
                    break;
                case '/':
                    out += '/';
                    break;
                case 'n':
                    out += '\n';
                    break;
                case 'r':
                    out += '\r';
                    break;
                case 't':
                    out += '\t';
                    break;
                case 'b':
                    out += '\b';
                    break;
                case 'f':
                    out += '\f';
                    break;
                case 'u': {
                    const hex = src.slice(i, i + 4);
                    if (/^[0-9a-fA-F]{4}$/.test(hex)) {
                        out += String.fromCharCode(parseInt(hex, 16));
                        i += 4;
                    }
                    break;
                }
                default:
                    out += esc;
                    break;
            }
        }
        else {
            out += ch;
        }
    }
    return out;
}
function parseReportPayload(body) {
    const s = String(body || '').trim();
    if (s.startsWith('{')) {
        try {
            const j = JSON.parse(s);
            return {
                narrative: String(j.narrative || ''),
                status: String(j.status || 'ok'),
                notes: Array.isArray(j.notes) ? j.notes.map((x) => String(x)) : [],
                chip: String(j.chip || ''),
            };
            // code-lint: allow(taste.swallowed-failure) - truncated JSON or JSON+trailing-markdown fallback
        }
        catch {
            // Case 1: complete JSON object followed by trailing markdown (e.g. appended ```relay-contract).
            const nlIdx = s.indexOf('\n');
            if (nlIdx > 0 && s[nlIdx - 1] === '}') {
                try {
                    const j = JSON.parse(s.slice(0, nlIdx));
                    const trailing = s.slice(nlIdx);
                    return {
                        narrative: String(j.narrative || '') + trailing,
                        status: String(j.status || 'ok'),
                        notes: Array.isArray(j.notes) ? j.notes.map((x) => String(x)) : [],
                        chip: String(j.chip || ''),
                    };
                    // code-lint: allow(taste.swallowed-failure) - fall through to truncated JSON extractor
                }
                catch { }
            }
            // Case 2: JSON report truncated mid-payload by /v1/state preview cap.
            const nar = extractTruncatedJsonString(s, 'narrative');
            if (nar !== null) {
                const status = extractTruncatedJsonString(s, 'status') || 'ok';
                const chip = extractTruncatedJsonString(s, 'chip') || '';
                const notes = [];
                const nm = /"notes"\s*:\s*(\[[\s\S]*?\])/.exec(s);
                if (nm) {
                    try {
                        const arr = JSON.parse(nm[1]);
                        if (Array.isArray(arr)) {
                            for (const x of arr)
                                notes.push(String(x));
                        }
                        // code-lint: allow(taste.swallowed-failure) - truncated notes array ignored
                    }
                    catch { }
                }
                return { narrative: nar, status, notes, chip };
            }
        }
    }
    return { narrative: s, status: 'ok', notes: [], chip: '' };
}
/** A body_cut preview (or a failed hydration) is unknown, not evidence:
 *  suppress nmem=0 and fail inference until the full body is hydrated. */
export function isUnhydratedMessage(m) {
    return !!m && (m.body_cut === true || m.hydration_failed === true);
}
function firstLine(s, max = 140) {
    const flat = String(s || '').replace(/\s+/g, ' ').trim();
    return flat.length > max ? flat.slice(0, max - 1) + '…' : flat;
}
function countBulletRequirements(prompt) {
    let n = 0;
    for (const raw of String(prompt || '').split('\n')) {
        const t = raw.trim();
        if (/^(?:[-*•]|\d+[.)])\s+\S/.test(t))
            n++;
    }
    return n;
}
function primaryAgentForThread(root, replies, byId) {
    for (let i = replies.length - 1; i >= 0; i--) {
        const m = replies[i];
        if (m.kind === 'report' && m.from && !['lead', 'system', 'agy-dev'].includes(m.from)) {
            // Never let a reviewer's report hijack the thread's primary executor.
            const parent = byId ? byId.get(Number(m.reply_to || 0)) : null;
            if (parent && parent.kind === 'review')
                continue;
            return String(m.from);
        }
    }
    const tos = Array.isArray(root?.to) ? root.to : [];
    for (const t of tos) {
        const clean = String(t || '').trim();
        if (clean.startsWith('@') && clean.length > 1)
            return clean.slice(1);
    }
    return 'flowkit';
}
/**
 * Detect a clean report that ends by narrating future/pending action without
 * any structured obligation (relay-wait / relay-contract / dispatch /
 * successor_id). Such reports used to finish the task and strand the work
 * ("waiting for the build, then merge and deploy").
 *
 * Sentence-level so negated or policy-only lines ("不再轮询", post-merge check
 * notes, "无待修复 CI") never trigger a false continuation.
 */
function stripTodoMeta(narrative) {
    return String(narrative || '')
        .replace(/```[\s\S]*?```/g, ' ')
        .replace(/`[^`\n]+`/g, ' ')
        .split('\n')
        .filter((line) => !/^\s*(?:todo_gate|session|followup|trace|dispatched\s+\S+\s*\(depth|\[relay-todo)\b/i.test(line))
        .join('\n');
}
function stripTodoMetaLines(narrative) {
    return String(narrative || '')
        .split('\n')
        .filter((line) => !/^\s*(?:todo_gate|session|followup|trace|dispatched\s+\S+\s*\(depth|\[relay-todo)\b/i.test(line))
        .join('\n');
}
export function detectPendingContinuation(narrative) {
    const text = String(narrative || '').replace(/\r\n/g, '\n');
    if (!text.trim())
        return { pending: false, evidence: '' };
    const prose = stripTodoMeta(text);
    const negative = /(post-merge|after\s+merge|\[Pipeline\]\[after merge\]|按策略不轮询|按团队规则记录一次|待办已完成|待办已闭环|已验收收口|已闭环|完成收口|不再(?:等待|轮询|触发|跟进|派发|重跑|执行|继续|需要|为|处理)|不等待|未等待|未\s*emit\s*relay-wait|未触发|未执行|不重试|不重复派发|不轮询|不重跑|不阻塞|不阻断|未重挂|无需|不需要|无下一步|没有下一步|无后续|无待|没有待|无部署|无\s*open\s*MR|无评审阻塞|并非|尚未|仍未|也未|尚无|未达到|由触发方|本报告发布后|本会话|旧进程|旧二进制|旧\s*inode|自然切换|自然重启|自动切到新二进制|任务结束后自动|platform-owned|再只读读回|人工请求时|merged directly|per team policy|watcher|nothing\s+(?:pending|remaining)|no\s+(?:further|remaining|next)\s+(?:steps?|actions?|work)|without\s+waiting|will\s+not|won't)/i;
    // Retrospective / past-tense reporting of a prior session or interruption is
    // never a live pending continuation (regression: #112346 / #113248).
    const retrospectiveHeadingRe = /^\s*#{1,6}\s*(?:why\s+.*interrupted|background|context|postmortem|root\s+cause|复盘|中断原因|背景|根因)/i;
    const anyHeadingRe = /^\s*#{1,6}\s+\S/;
    const retrospectiveSentenceRe = /\b(?:previous\s+session|report\s+ended|went\s+idle|was\s+interrupted|previously)\b/i;
    const stripQuoted = (s) => s
        .replace(/"[^"\n]*"/g, ' ')
        .replace(/“[^”\n]*”/g, ' ')
        .replace(/「[^」\n]*」/g, ' ');
    const headingRe = /^\s*#{1,6}\s*(?:(?:下一步|后续)(?:动作|计划|步骤|工作|安排)?|next\s+(?:steps?|actions?)|remaining(?:\s+(?:work|items?|tasks?))?|follow[- ]?ups?|todo(?:\s+(?:list|items?))?|to[- ]?do\s+list|待办(?:事项|清单)?|待办工作)\s*(?:[:：].*)?$/i;
    const strongRe = /(?:下一动作|下一步动作|下一步计划|下一步行动|后续动作|后续计划|next\s+actions?|next\s+steps?|follow[- ]?up\s+actions?)\s*[:：]?/i;
    const zhWaitRe = /(?:等待|待(?!办))\s*[^。；;\n]{0,50}?(?:完成|结束|通过|合入|就绪|返回|结果|构建|CI|ci|MR|merge|审批|授权|通知|窗口|终态)/;
    const zhAfterRe = /(?:完成后|结束后|通过后|构建完成后|部署后|就绪后|届时|随后|稍后|后续再|下一步再|待.{0,30}(?:完成|结束|通过|合入|就绪|返回|通知))/;
    const zhActionRe = /(?:再|就|会|将|立即|自动|继续|执行|部署|验证|合并|观测|重启|触发|拉取|更新|推送|检查|运行|收集|读取|回报|确认|修复|升级|安装|采样|抓取|同步|清理|重跑|收口|标记|发布)/;
    const zhContinueRe = /(?:继续等待|等待下一步|稍后继续|届时继续|继续完成|继续跟进|继续观测|继续监控|继续部署|继续验证|自动继续|自动合并|自动部署|完成后再|结束后再)/;
    const enWaitRe = /\b(?:waiting\s+(?:for|on|until)|awaiting|pending\s+(?:build|ci|merge|deploy|completion|verification|result|response|approval)|wait\s+until)\b/i;
    const enFutureRe = /\b(?:once\s+[^.\n]{0,80}(?:green|complete|passes?|finishes?|merges?|lands?)|will\s+(?:merge|deploy|verify|continue|check|report|rerun|retry)\b[^.\n]{0,100}\b(?:once|after|when))\b/i;
    let inRetrospectiveSection = false;
    for (const rawLine of prose.split('\n')) {
        const line = rawLine.trim();
        if (!line)
            continue;
        if (anyHeadingRe.test(line)) {
            inRetrospectiveSection = retrospectiveHeadingRe.test(line);
            if (inRetrospectiveSection)
                continue;
        }
        if (inRetrospectiveSection)
            continue;
        const units = line.split(/(?<=[。！？!?])/);
        for (const raw of units) {
            const s = raw.trim();
            if (!s || s.length < 4)
                continue;
            if (negative.test(s) || retrospectiveSentenceRe.test(s))
                continue;
            const unquoted = stripQuoted(s);
            let hit = '';
            if (headingRe.test(s))
                hit = s;
            else if (strongRe.test(unquoted))
                hit = s;
            else if (zhContinueRe.test(unquoted))
                hit = s;
            else if ((zhWaitRe.test(unquoted) || zhAfterRe.test(unquoted)) && zhActionRe.test(unquoted))
                hit = s;
            else if (enWaitRe.test(unquoted))
                hit = s;
            else if (enFutureRe.test(unquoted))
                hit = s;
            if (hit)
                return { pending: true, evidence: hit.replace(/\s+/g, ' ').trim().slice(0, 220) };
        }
    }
    return { pending: false, evidence: '' };
}
/**
 * Restrict the local (cache/delta-merged) message set to the canonical recent
 * window that `/v1/state` reports via `window_from`. Threads with no message
 * inside that window are historical sediment: the server-side scheduler and
 * completion gate cannot see or act on them, so the UI must not keep counting
 * them as open Todos. Every message of a kept thread (including its older root
 * and reply chain) stays so root titles and relay-contract ledgers resolve.
 * A missing/zero windowFrom keeps the legacy all-messages behavior.
 */
export function selectTodoMessages(messages, liveProgress, windowFrom, serverWindowIds) {
    const list = Array.isArray(messages) ? messages : [];
    const floor = Number(windowFrom || 0);
    const useExactSet = !!(serverWindowIds && serverWindowIds.size > 0);
    if ((!useExactSet && !(floor > 0)) || !list.length)
        return list;
    const byId = new Map();
    for (const m of list)
        if (m && m.id)
            byId.set(Number(m.id), m);
    const rootOf = (m) => {
        let cur = m;
        let guard = 0;
        while (cur && cur.reply_to && byId.has(Number(cur.reply_to)) && guard++ < 16) {
            cur = byId.get(Number(cur.reply_to));
        }
        return Number(cur?.id || m?.id || 0);
    };
    const activeIds = new Set();
    for (const lp of (Array.isArray(liveProgress) ? liveProgress : [])) {
        const tid = Number(lp?.task_id || 0);
        if (tid)
            activeIds.add(tid);
    }
    for (const m of list) {
        if (!m || !m.id)
            continue;
        const st = String(m.state || '');
        if (st === 'queued' || st === 'running')
            activeIds.add(Number(m.id));
    }
    const keepRoots = new Set();
    for (const m of list) {
        if (!m || !m.id)
            continue;
        const id = Number(m.id);
        const inWindow = useExactSet ? serverWindowIds.has(id) : (id >= floor);
        if (inWindow || activeIds.has(id))
            keepRoots.add(rootOf(m));
    }
    return list.filter((m) => {
        if (!m || !m.id)
            return false;
        return keepRoots.has(rootOf(m)) || activeIds.has(Number(m.id));
    });
}
export function extractAutoTodos(messages, liveProgress = [], dismissed = new Set()) {
    const list = Array.isArray(messages) ? messages : [];
    if (!list.length)
        return [];
    const byId = new Map();
    for (const m of list) {
        if (m && m.id)
            byId.set(Number(m.id), m);
    }
    // Extract authoritative thread root: walk `reply_to` chain first; if parent fell outside
    // the `/v1/state` sliding window, recover true root from `session: t<rootId>` in report notes
    // so orphan sub-tasks/reports NEVER split one thread into 5+ duplicate Todo roots.
    const sessionRootOf = (m) => {
        if (!m || m.kind !== 'report')
            return 0;
        const notes = parseReportPayload(m.body).notes;
        for (const n of notes) {
            const sm = /^session:\s*t(\d+)\b/i.exec(String(n || '').trim());
            if (sm)
                return Number(sm[1]);
        }
        return 0;
    };
    // Scheduler-dispatched tasks carry `[relay-todo-scheduler id=<rootId>:<cat> ...]`.
    // When the original root falls outside `/v1/state`'s sliding window, recover
    // `<rootId>` so a scheduler task NEVER becomes a brand-new synthetic Todo root
    // (which previously caused exponential Todo mitosis).
    const isSchedulerTask = (m) => !!m && m.kind === 'task' && String(m.body || '').includes('[relay-todo-scheduler');
    const schedulerOriginRoot = (m) => {
        if (!m)
            return 0;
        const body = String(m.body || '');
        const sm = /\[relay-todo-scheduler\s+id=(\d+):[a-z_]+/i.exec(body);
        if (sm)
            return Number(sm[1]);
        return 0;
    };
    const rootOf = (m) => {
        let cur = m;
        let guard = 0;
        while (cur && cur.reply_to && byId.has(Number(cur.reply_to)) && guard++ < 16) {
            cur = byId.get(Number(cur.reply_to));
        }
        return cur;
    };
    // Group messages by true thread root (merging windowed orphans via `session: t<rootId>`
    // and `[relay-todo-scheduler id=<rootId>:...]`).
    const threads = new Map();
    for (const m of list) {
        if (!m || !m.id || m.kind === 'progress' || m.kind === 'control' || m.kind === 'shutdown')
            continue;
        const r = rootOf(m);
        if (!r || !r.id)
            continue;
        let rid = Number(r.id);
        const schedOrigin = schedulerOriginRoot(r) || schedulerOriginRoot(m);
        if (schedOrigin > 0 && schedOrigin !== rid) {
            rid = schedOrigin;
        }
        else if (Number(r.reply_to || 0) > 0) {
            const sRoot = sessionRootOf(m) || sessionRootOf(r);
            if (sRoot > 0)
                rid = sRoot;
        }
        if (!threads.has(rid)) {
            const trueRoot = byId.get(rid) || r;
            threads.set(rid, { root: trueRoot, replies: [] });
        }
        if (Number(m.id) !== rid)
            threads.get(rid).replies.push(m);
    }
    // Drop synthetic orphan clusters whose root is a mid-thread callback/report OR an
    // orphan scheduler-dispatched task whose original root fell out of the state window.
    for (const [rid, th] of [...threads.entries()]) {
        const schedOrphan = isSchedulerTask(th.root);
        const midThreadOrphan = Number(th.root.reply_to || 0) > 0 && th.root.from !== 'lead' && th.root.kind !== 'task';
        if (schedOrphan || midThreadOrphan) {
            let targetRoot = schedulerOriginRoot(th.root);
            if (!targetRoot || targetRoot === rid) {
                for (const rep of th.replies) {
                    const sr = schedulerOriginRoot(rep) || sessionRootOf(rep);
                    if (sr > 0 && sr !== rid) {
                        targetRoot = sr;
                        break;
                    }
                }
            }
            if (targetRoot > 0 && threads.has(targetRoot)) {
                threads.get(targetRoot).replies.push(th.root, ...th.replies);
                threads.delete(rid);
            }
            else {
                // Pure orphan callback or scheduler task whose original root is outside window ->
                // drop to prevent self-replicating Todo mitosis.
                threads.delete(rid);
            }
        }
    }
    const liveRootTasks = new Set();
    for (const lp of (Array.isArray(liveProgress) ? liveProgress : [])) {
        const tid = Number(lp?.task_id || 0);
        if (!tid)
            continue;
        const m = byId.get(tid);
        const r = m ? rootOf(m) : null;
        // Only suppress todos when the root task itself is still running;
        // clicking one follow-up todo on a thread must not hide remaining sibling todos.
        if (r && Number(r.id) === tid)
            liveRootTasks.add(tid);
    }
    const todos = [];
    const push = (rootId, refMsgId, category, agent, title, evidence, suggestedPrompt, ts, modelCtx) => {
        const id = `${rootId}:${category}`;
        if (dismissed.has(id))
            return;
        const meta = CAT_META[category];
        if (modelCtx) {
            const verdict = scoreTodoValue({
                category,
                priority: meta.priority,
                evidence,
                latestNarrative: modelCtx.latestNarrative,
                reportCount: modelCtx.reportCount,
                hasActiveRelayWait: modelCtx.hasActiveRelayWait,
                hasSchedulerLoop: modelCtx.hasSchedulerLoop,
            });
            if (!verdict.actionable)
                return;
        }
        todos.push({
            id,
            rootId,
            refMsgId,
            category,
            label: meta.label,
            priority: meta.priority,
            agent,
            title,
            evidence: firstLine(evidence, 180),
            suggestedPrompt,
            ts,
        });
    };
    threads.forEach(({ root, replies }, rootId) => {
        if (liveRootTasks.has(rootId))
            return;
        const reports = replies.filter(m => m.kind === 'report');
        if (!reports.length)
            return;
        const escalations = replies.filter(m => m.kind === 'review_escalation');
        if (escalations.length) {
            const esc = escalations[escalations.length - 1];
            const escTs = Number(esc.ts || 0);
            const closed = reports.some(r => Number(r.ts || 0) > escTs);
            if (!closed && !dismissed.has(`${rootId}:review_sla`)) {
                const rv = byId.get(Number(esc.reply_to));
                const recips = rv && Array.isArray(rv.recipients) ? rv.recipients : [];
                const escAgent = String(recips[0] || 'opencode');
                todos.push({
                    id: `${rootId}:review_sla`,
                    rootId,
                    refMsgId: Number(esc.id),
                    category: 'review_sla',
                    label: CAT_META.review_sla.label,
                    priority: CAT_META.review_sla.priority,
                    agent: escAgent,
                    title: `#${rootId} review 超时（10m SLA），需人工决策`,
                    evidence: firstLine(String(esc.body || ''), 220),
                    suggestedPrompt: `@${escAgent} 处理 #${rootId} 的超时 review：重新核对 diff 与证据，给出通过/打回结论并说明原因。`,
                    ts: escTs || Number(root.ts || 0),
                });
            }
        }
        const latestRep = reports[reports.length - 1];
        const parsed = isUnhydratedMessage(latestRep)
            ? { narrative: '', status: 'unknown', notes: [], chip: '' }
            : parseReportPayload(latestRep.body);
        const rootText = isUnhydratedMessage(root)
            ? ''
            : (parseReportPayload(root.body).narrative || String(root.body || ''));
        const allPromptText = [rootText, ...replies.filter(m => m.kind === 'task').map(m => String(m.body || ''))].join('\n');
        const reportNars = reports.map(r => isUnhydratedMessage(r) ? '' : stripTodoMetaLines(parseReportPayload(r.body).narrative));
        const allRepLow = reportNars.join('\n').toLowerCase();
        const latestNar = stripTodoMetaLines(parsed.narrative);
        const latestLow = latestNar.toLowerCase();
        const promptLow = allPromptText.toLowerCase();
        const notesJoined = parsed.notes.join(' | ');
        const agent = primaryAgentForThread(root, replies, byId);
        const ts = Number(latestRep.ts || root.ts || 0);
        const refId = Number(latestRep.id);
        const rootTitle = firstLine(rootText.replace(/^@\S+\s*/, ''), 120);
        const latestRawBodyForWait = String(latestRep.body || '');
        const hasActiveRelayWait = /```relay-wait\b/i.test(latestRawBodyForWait) || /已(?:重)?注册\s*`?relay-wait`?/i.test(latestNar);
        const schedulerTaskCount = replies.filter(m => m.kind === 'task' && String(m.body || '').includes('[relay-todo-scheduler')).length + (isSchedulerTask(root) ? 1 : 0);
        const threadModelCtx = {
            latestNarrative: latestNar,
            reportCount: reports.length,
            hasActiveRelayWait,
            hasSchedulerLoop: schedulerTaskCount >= 1,
        };
        // Helper: true if a trigger appeared in some report[i] and NO later report[j >= i] closed it
        const hasUnresolvedAcrossReports = (triggerRe, closeRe) => {
            let trigIdx = -1;
            for (let i = 0; i < reportNars.length; i++) {
                if (triggerRe.test(reportNars[i].toLowerCase()))
                    trigIdx = i;
            }
            if (trigIdx < 0)
                return null;
            for (let j = trigIdx; j < reportNars.length; j++) {
                if (closeRe.test(reportNars[j].toLowerCase()))
                    return null;
            }
            return reportNars[trigIdx];
        };
        // 0. Contract-first monotonic ledger: aggregate all unclosed `- [ ] <item>` items of this thread
        //    into ONE consolidated P0 Todo (instead of exploding 1 thread into 5-8 fragmented cards).
        const ledger = collectContractLedger(reports);
        const openContractEntries = [...ledger.values()].filter(e => !e.done);
        const hasOpenContractLedger = openContractEntries.length > 0;
        if (hasOpenContractLedger) {
            const cid = `${rootId}:contract`;
            if (!dismissed.has(cid)) {
                const latestEntry = openContractEntries[openContractEntries.length - 1];
                const targetAgent = openContractEntries.length === 1 ? (latestEntry.owner || agent) : 'opencode';
                const openIds = openContractEntries.map(e => e.id);
                const evLines = openContractEntries.map(e => `[${e.id}] ${firstLine(e.evidence, 64)}`).join('；');
                todos.push({
                    id: cid,
                    rootId,
                    refMsgId: latestEntry.refId || refId,
                    category: 'contract',
                    label: CAT_META.contract.label,
                    priority: 'P0',
                    agent: targetAgent,
                    title: `#${rootId} ${openIds.length} 项契约未闭环（${openIds.slice(0, 3).join(', ')}${openIds.length > 3 ? ` 等` : ''}）`,
                    evidence: firstLine(evLines, 220),
                    suggestedPrompt: `@${targetAgent} 收口 #${rootId} 的 ${openIds.length} 项未闭环契约（${openIds.join(', ')}），按域并行派发空闲 specialist，完成后在 \`relay-contract\` 中逐项标记 \`- [x]\` 并附实测证据。`,
                    ts: latestEntry.ts || ts,
                });
            }
        }
        // 1. Permission blocker unresolved across thread reports (a child harness/preflight report like #12840/#12861 must NOT erase it)
        const permEv = hasUnresolvedAcrossReports(/(authority_owner|permission\s*(?:blocked|required|denied|pending|待)|permission:\s*\d|无权限|权限申请|待批|(?:http|status|code|error)\s*[:=]?\s*403\b|403\s+forbidden|permission denied|缺失权限|blocked=[1-9])/, /(权限已通过|已获批|permission ok|权限.*已解决|build_ok.*(?:已合入|merged|通过))/);
        if (permEv) {
            push(rootId, refId, 'permission', agent, `#${rootId} 权限阻塞待跟进 · ${rootTitle}`, permEv, `@${agent} 检查 #${rootId} 的权限阻塞（参考 #${refId}）是否已审批通过；若已获批立即触发重建/验证，若仍未批给出催办对象与替代路径。`, ts, threadModelCtx);
        }
        // 2. CI / MR pending acceptance or unmerged
        const hasOpenContract = /contract:\s*\d+\/\d+\s+closed\s+\(open:\s*([^)]+)\)/i.exec(notesJoined);
        const successorM = /successor_id:[ \t]*([^\n]+)/i.exec(latestNar);
        const successorVal = successorM ? successorM[1].trim() : '';
        const hasUnfinishedSuccessor = successorVal && !/^(?:none|null|n\/a|-)\b/i.test(successorVal) ? [successorM[0], successorVal] : null;
        const ciNoPost = latestLow.replace(/[^\n]*(?:post-merge|after merge|post merge|post_merge)[^\n]*/gi, '');
        const ciPending = /(?:pre-merge|java_ut|jenkins|coverage gate|\bci\b|\bcheck\b)[^\n。；;]{0,50}(?:pending|running|still|仍在运行|运行中|failed|red|未通过|失败|待合入|待验收)|(?:仍在运行|still running)/i.test(ciNoPost);
        if (!hasActiveRelayWait &&
            (ciPending ||
                (hasUnfinishedSuccessor && /ci|mr|merge|pipeline/i.test(hasUnfinishedSuccessor[1])))) {
            push(rootId, refId, 'ci_mr', agent, `#${rootId} CI / MR 待验收合入 · ${rootTitle}`, hasUnfinishedSuccessor ? `successor_id: ${hasUnfinishedSuccessor[1]}` : latestNar, `@${agent} 检查 #${rootId} 关联 MR 的 pre-merge CI 状态：若 all_passed 直接忽略 review 合入；若失败本地复现修复并推送。`, ts, threadModelCtx);
        }
        // 3. E2E verification requested in prompt/thread but not closed with E2E pass in any report
        //    (skip if already tracked inside this thread's open relay-contract ledger to avoid duplicate cards)
        const contractCoversE2e = openContractEntries.some(e => /e2e|replay|回放/i.test(e.id + ' ' + e.evidence));
        if (!contractCoversE2e &&
            /(baton-e2e|本地\s*e2e|跑\s*e2e|e2e\s*测试|本地重放)/.test(promptLow) &&
            !/(e2e.*pass|e2e.*通过|4\/4\s*gates|8\/8\s*phases|full_local_query_e2e_pass\s+true)/i.test(allRepLow)) {
            push(rootId, refId, 'e2e', agent, `#${rootId} 待补齐 E2E / 本地回放验证 · ${rootTitle}`, latestNar, `@${agent} 针对 #${rootId} 当前最新代码补跑本地 E2E / 回放验证，并附实测通过回执。`, ts, threadModelCtx);
        }
        // 4. Seed node / full rollout requested or pending across thread reports
        const seedEv = hasUnresolvedAcrossReports(/(暂缓|未部署|待观测|未验证|pending)/i, /(全量.*完成|种子.*验收通过|lag\s*=\s*0.*已扩展|全量验收通过)/);
        if (!hasActiveRelayWait &&
            /(种子节点|seed\s*node|扩展到全量|线上验证数据)/.test(promptLow) &&
            !/(全量.*完成|种子.*验收通过|lag\s*=\s*0.*已扩展|全量验收通过)/.test(allRepLow) &&
            (hasUnfinishedSuccessor || hasOpenContract || !!seedEv)) {
            push(rootId, refId, 'seed_rollout', agent, `#${rootId} 种子节点部署与观测待收口 · ${rootTitle}`, hasOpenContract ? hasOpenContract[0] : (seedEv || latestNar), `@${agent} 跟进 #${rootId} 的种子节点部署与持续消费观测（注意重启更换 consume id，回报 lag 与 CPU/Mem 曲线）。`, ts, threadModelCtx);
        }
        // 5. Context regression check for Lark / chat / multi-requirement prompts
        //    (skip when thread already has an active relay-contract ledger — contract IS the regression tracker!)
        const hasLarkOrChatCtx = /(lark|feishu|docx\/|群`|群里|聊天|文档https?:\/\/)/i.test(allPromptText);
        const reqCount = countBulletRequirements(rootText);
        if (!hasOpenContractLedger && (hasLarkOrChatCtx || reqCount >= 3) && reports.length >= 2) {
            push(rootId, refId, 'context_drift', 'opencode', `#${rootId} 原始上下文回归对比（${hasLarkOrChatCtx ? 'Lark/群上下文' : `${reqCount}项需求`}）`, `经过 ${reports.length} 轮 loop，由 @opencode 对照原始需求逐条核验并拆解并行派发`, `@opencode 对照 #${rootId} 原始需求（含关联 Lark 群/文档上下文）与 @${agent} 最新交付报告 #${refId} 做逐条回归对比，输出 \`relay-contract\` 清单；对所有未闭合项按仓库/职责拆分为多个独立子任务，通过 \`relay-dispatch\` 并行派发给空闲 specialist（@gw/@velox/@fd/@se/@e2e/@flowkit），禁止全部堆给单一忙碌 agent。`, ts, threadModelCtx);
        }
        // 6. Knowledge sedimentation (nmem=0 across multi-turn thread OR repeated gate failures -> harness improvement)
        let nmemHits = 0;
        let gateFails = 0;
        let nmemComplete = true;
        for (const rep of reports) {
            // `/v1/state` truncates long report bodies to a 4 KiB preview (`body_cut:true`),
            // which drops the JSON envelope's trailing `notes` (where `tools: nmem=N` lives).
            // Parsing that cut preview as `notes:[]` fabricates `nmem=0`; treat the thread's
            // nmem evidence as incomplete until every report body is uncut (cache hydration
            // clears `body_cut` when the full body is available).
            if (isUnhydratedMessage(rep)) {
                nmemComplete = false;
                continue;
            }
            const rp = parseReportPayload(rep.body);
            const nj = rp.notes.join(' ');
            const nm = /nmem=(\d+)/.exec(nj);
            if (nm && Number(nm[1]) > 0)
                nmemHits += Number(nm[1]);
            if (/execution gate failed|code-lint fail|md-lint fail/i.test(rp.chip + ' ' + nj))
                gateFails++;
        }
        if ((nmemComplete && reports.length >= 2 && nmemHits === 0) || gateFails >= 2) {
            const reason = gateFails >= 2
                ? `累计触发 ${gateFails} 次门禁失败，值得反哺 harness / applet`
                : `完成 ${reports.length} 轮 loop 但 nmem=0，经验尚未沉淀`;
            push(rootId, refId, 'knowledge', 'flowkit', `#${rootId} 经验沉淀 / Harness 改进 · ${rootTitle}`, reason, `@flowkit 复盘 #${rootId}（${reason}）：将关键根因、设计与避坑规则沉淀到 nmem（带 ASCII 图），并评估是否补充对应 lint / preflight 脚本到 flowkit harness。`, ts, threadModelCtx);
        }
        // 7. Generic continuation handoff: a clean report that narrates pending /
        //    future work ("等待 build，完成后合并部署") without any structured
        //    relay-wait / relay-contract / dispatch / successor must not end the task.
        const latestRawBody = String(latestRep.body || '');
        const hasStructuredObligation = /```relay-(?:wait|contract|dispatch|approve|blocker)\b/i.test(latestRawBody) || !!hasUnfinishedSuccessor;
        if (!hasStructuredObligation) {
            const pending = detectPendingContinuation(latestNar);
            if (pending.pending) {
                push(rootId, refId, 'continuation', agent, `#${rootId} 接力待续 · ${rootTitle}`, pending.evidence, `@${agent} 继续 #${rootId} 下一步：${pending.evidence}。若确实等待外部条件，请注册合法 relay-wait 块（check/after/interval/timeout/resume）；多步验收用 relay-contract 显式跟踪，不要以 prose 等待结束。`, ts, threadModelCtx);
            }
        }
    });
    const prioRank = { P0: 0, P1: 1, P2: 2 };
    return todos.sort((a, b) => (prioRank[a.priority] - prioRank[b.priority]) || (b.ts - a.ts));
}
/**
 * Reconcile extracted todos with user-dispatched `tracked` todos so clicking
 * Follow-up NEVER makes a todo vanish: instead it tracks `queued -> running -> done (strikethrough) | failed`
 * with a direct `#taskId` link until completed or explicitly dismissed.
 */
export function mergeTrackedTodos(extracted, tracked, messages, liveProgress, dismissed = new Set()) {
    const list = Array.isArray(messages) ? messages : [];
    const lps = Array.isArray(liveProgress) ? liveProgress : [];
    const byId = new Map();
    for (const m of list)
        if (m && m.id)
            byId.set(Number(m.id), m);
    // Index reports by reply_to and child tasks by reply_to for descendant DAG traversal
    const reportsByReply = new Map();
    const childTasksByReply = new Map();
    for (const m of list) {
        if (!m || !m.id)
            continue;
        const r = Number(m.reply_to || 0);
        if (!r)
            continue;
        if (m.kind === 'report') {
            if (!reportsByReply.has(r))
                reportsByReply.set(r, []);
            reportsByReply.get(r).push(m);
        }
        else if (m.kind === 'task') {
            if (!childTasksByReply.has(r))
                childTasksByReply.set(r, []);
            childTasksByReply.get(r).push(m);
        }
    }
    const reportHasUnclosedWork = (rep) => {
        if (isUnhydratedMessage(rep))
            return false;
        const p = parseReportPayload(rep?.body || '');
        const notesJoined = p.notes.join(' | ');
        if (/followup:\s*incomplete/i.test(notesJoined))
            return true;
        const cm = /contract:\s*(\d+)\/(\d+)\s+closed\s+\(open:/i.exec(notesJoined);
        if (cm && Number(cm[1]) < Number(cm[2]))
            return true;
        const head = p.narrative.slice(0, 320);
        if (/(?:VERDICT:\s*FAIL|本轮判定仍为\s*FAIL|总体[：:]\s*FAIL|评审结论[：:]\s*FAIL)/i.test(head)
            && /^\s*FAIL\s+\S+/m.test(p.narrative)) {
            return true;
        }
        return false;
    };
    // Domain closure evidence predicate (mirrors `evidenceClosed` in web/spec/todo_lifecycle.ts):
    // A task returning `status: "ok"` (e.g. fixing a preflight script like #12840/#12861) MUST NOT
    // mark a permission/E2E/seed/CI/knowledge Todo `done` unless the settled report actually provides
    // domain closure evidence for that category.
    const isCategoryClosedByReport = (category, rep) => {
        if (!category || !rep)
            return true;
        if (isUnhydratedMessage(rep))
            return false;
        const p = parseReportPayload(rep?.body || '');
        const nar = p.narrative.toLowerCase();
        const notes = p.notes.join(' | ').toLowerCase();
        switch (category) {
            case 'permission': {
                const stillBlocked = /(blocked=[1-9]|仍.*待批|无权限|缺失权限|403\b|build_failed)/.test(nar);
                const closed = /(权限已通过|已获批|permission ok|权限.*已解决|build_ok.*(已合入|merged|通过))/.test(nar);
                return closed && !stillBlocked;
            }
            case 'ci_mr':
                return /(已合入|已合并|merged into|status:\s*merged|all[_ ]passed|pre-merge[^.\n]{0,30}(?:all[_ ])?passed|全部通过)/.test(nar);
            case 'e2e': {
                const notRun = /(未跑\s*e2e|未执行\s*e2e|e2e\s*skipped|待补齐\s*e2e)/.test(nar);
                const passed = /(e2e.*pass|e2e.*通过|4\/4\s*gates|8\/8\s*phases|full_local_query_e2e_pass\s+true|passed|ctest.*100%)/.test(nar);
                return passed && !notRun;
            }
            case 'seed_rollout': {
                const pending = /(暂缓|未部署|待观测|未验证|不是种子)/.test(nar);
                const closed = /(全量.*完成|种子.*验收通过|lag\s*=\s*0.*已扩展|全量验收通过)/.test(nar);
                return closed && !pending;
            }
            case 'knowledge': {
                const nm = /nmem=(\d+)/.exec(notes);
                return (nm ? Number(nm[1]) > 0 : false) || /(已沉淀|nmem m add|created:\s*[0-9a-f]{8})/.test(nar);
            }
            case 'context_drift':
                return !reportHasUnclosedWork(rep);
            case 'contract':
                return !reportHasUnclosedWork(rep);
            case 'review_sla':
                return !reportHasUnclosedWork(rep);
            case 'continuation':
                return !detectPendingContinuation(parseReportPayload(rep.body || '').narrative).pending;
            default:
                return true;
        }
    };
    // TLA+-verified Todo lifecycle resolver (mirrors web/spec/todo_lifecycle.ts):
    // Traverses the full descendant task DAG spawned from `taskId`.
    // Invariants:
    // - invNeverDoneWhileAnyTaskActive: any running/queued descendant keeps Todo running/queued
    // - invNeverDoneOnFailure: any failed settled leaf marks Todo failed
    // - invNeverDoneWithOpenContract: open contract / followup:incomplete on settled leaf -> open (never done)
    // - invDoneRequiresFullClosure: done iff all tasks settled ok, 0 open contract, AND domain closure evidence verified
    const resolveTreeState = (startTaskId, category) => {
        if (!startTaskId)
            return { lifecycle: 'open', activeTaskId: 0 };
        const visited = new Set([startTaskId]);
        const queue = [startTaskId];
        const childrenOf = new Map();
        while (queue.length) {
            // code-lint: allow(taste.inefficient-data-structure) - bounded thread DAG traversal queue
            const tid = queue.shift();
            const kids = new Set();
            for (const ct of (childTasksByReply.get(tid) || [])) {
                const cid = Number(ct.id);
                if (cid && cid !== tid)
                    kids.add(cid);
            }
            for (const rep of (reportsByReply.get(tid) || [])) {
                const rid = Number(rep.id);
                for (const ct of (childTasksByReply.get(rid) || [])) {
                    const cid = Number(ct.id);
                    if (cid && cid !== tid)
                        kids.add(cid);
                }
                const p = parseReportPayload(rep.body || '');
                for (const note of p.notes) {
                    const dm = /dispatched\s+[^#]*message\s+#(\d+)/i.exec(note);
                    if (dm) {
                        const cid = Number(dm[1]);
                        if (cid && cid !== tid)
                            kids.add(cid);
                    }
                }
            }
            const kidArr = [...kids];
            childrenOf.set(tid, kidArr);
            for (const cid of kidArr) {
                if (!visited.has(cid)) {
                    visited.add(cid);
                    queue.push(cid);
                }
            }
        }
        const activeIds = [...visited].filter(id => byId.get(id)?.state !== 'abandoned');
        if (!activeIds.length)
            return { lifecycle: 'open', activeTaskId: startTaskId };
        // 1. Running dominates queued across the entire descendant DAG
        for (const id of activeIds) {
            const m = byId.get(id);
            if (lps.some(lp => Number(lp?.task_id) === id) || m?.state === 'running') {
                return { lifecycle: 'running', activeTaskId: id };
            }
        }
        for (const id of activeIds) {
            const m = byId.get(id);
            if (m?.state === 'queued') {
                return { lifecycle: 'queued', activeTaskId: id };
            }
        }
        // 2. All tasks in DAG settled: inspect leaf tasks (tasks with no non-abandoned children)
        const leaves = activeIds.filter(id => {
            const kids = (childrenOf.get(id) || []).filter(cid => byId.get(cid)?.state !== 'abandoned');
            return kids.length === 0;
        });
        const frontier = leaves.length ? leaves : [startTaskId];
        for (const id of frontier) {
            const m = byId.get(id);
            const reps = reportsByReply.get(id) || [];
            const latestRep = reps.length ? reps[reps.length - 1] : null;
            if (latestRep) {
                if (isUnhydratedMessage(latestRep))
                    return { lifecycle: 'open', activeTaskId: id };
                const p = parseReportPayload(latestRep.body || '');
                if (p.status !== 'ok')
                    return { lifecycle: 'failed', activeTaskId: id };
            }
            else if (m?.state === 'failed') {
                return { lifecycle: 'failed', activeTaskId: id };
            }
        }
        // 3. Settled ok, but check whether any leaf still reports open contract / incomplete follow-up
        //    AND verify domain closure evidence exists across the settled DAG reports.
        for (const id of frontier) {
            const reps = reportsByReply.get(id) || [];
            const latestRep = reps.length ? reps[reps.length - 1] : null;
            if (latestRep && reportHasUnclosedWork(latestRep)) {
                return { lifecycle: 'open', activeTaskId: id };
            }
        }
        const allTreeReports = [];
        for (const id of activeIds) {
            for (const rep of (reportsByReply.get(id) || []))
                allTreeReports.push(rep);
        }
        if (category && allTreeReports.length > 0) {
            const closedByAny = allTreeReports.some(rep => isCategoryClosedByReport(category, rep));
            if (!closedByAny) {
                return { lifecycle: 'open', activeTaskId: startTaskId };
            }
        }
        // 4. Verify at least one settled ok report or done task exists
        const anyDone = frontier.some(id => {
            const m = byId.get(id);
            const reps = reportsByReply.get(id) || [];
            return reps.length > 0 || m?.state === 'done';
        });
        return { lifecycle: anyDone ? 'done' : 'queued', activeTaskId: startTaskId };
    };
    const rootOf = (m) => {
        let cur = m;
        let guard = 0;
        while (cur && cur.reply_to && byId.has(Number(cur.reply_to)) && guard++ < 16) {
            cur = byId.get(Number(cur.reply_to));
        }
        return Number(cur?.id || m?.reply_to || 0);
    };
    const catRe = {
        permission: /权限阻塞|权限申请|authority_owner|permission/i,
        ci_mr: /关联\s*MR|pre-merge\s*CI|MR\s*!\d+|ci.*合入|定期.*ci|daily.*ci/i,
        e2e: /补跑本地\s*E2E|本地\s*e2e|回放验证/i,
        seed_rollout: /种子节点部署|consume id|种子.*观测/i,
        context_drift: /原始需求.*回归对比|逐条回归对比|relay-contract|SOTA Review & 并行派发/i,
        contract: /未闭环契约项|relay-contract/i,
        review_sla: /review\s*(?:SLA|超时)|review_escalation/i,
        knowledge: /复盘\s*#\d+|沉淀到\s*nmem|flowkit\s*harness/i,
        continuation: /\[relay-todo\b|接力待续|继续\s*#\d+/i,
    };
    // Resolve `[relay-todo-scheduler id=<rootId>:<category>]` chains transitively:
    // the pre-5e43d25 scheduler nested one Todo hop per dispatch (88078 -> 94601 ->
    // 95895 -> 97455); every hop must collapse onto the top non-scheduler root.
    const schedOriginByTaskId = new Map();
    for (const m of list) {
        if (!m || m.kind !== 'task' || !Number(m.id))
            continue;
        const sm = /\[relay-todo-scheduler\s+id=(\d+):([a-z_]+)/i.exec(String(m.body || ''));
        if (!sm)
            continue;
        const category = sm[2].toLowerCase();
        if (!Object.prototype.hasOwnProperty.call(CAT_META, category))
            continue;
        schedOriginByTaskId.set(Number(m.id), { rootId: Number(sm[1]), category });
    }
    const resolveSchedulerRoot = (startId, startCat) => {
        let rootId = startId;
        let category = startCat;
        const seen = new Set();
        for (let hop = 0; hop < 16 && rootId > 0 && !seen.has(rootId); hop++) {
            seen.add(rootId);
            const up = schedOriginByTaskId.get(rootId);
            if (!up)
                break;
            rootId = up.rootId;
            category = up.category;
        }
        return { rootId, category };
    };
    const classifyFollowupTask = (m) => {
        if (!m || m.kind !== 'task' || !Number(m.reply_to) || m.state === 'abandoned')
            return null;
        const body = String(m.body || '');
        // Scheduler-dispatched follow-ups carry their canonical origin in the
        // `[relay-todo-scheduler id=<rootId>:<category>]` marker. Trust the marker
        // instead of prompt prose so a scheduler task that was itself chained from
        // another scheduler task (historical Todo mitosis, e.g. 88078 -> 94601 ->
        // 95895 -> 97455) collapses back onto the original root instead of minting
        // a new Todo per hop.
        if (/\[relay-todo-scheduler\b/i.test(body)) {
            const sm = /\[relay-todo-scheduler\s+id=(\d+):([a-z_]+)/i.exec(body);
            if (!sm)
                return null;
            const originId = Number(sm[1]);
            const originCat = sm[2].toLowerCase();
            if (!originId || !Object.prototype.hasOwnProperty.call(CAT_META, originCat))
                return null;
            const resolved = resolveSchedulerRoot(originId, originCat);
            if (!resolved.rootId || resolved.rootId === Number(m.id))
                return null;
            return { rootId: resolved.rootId, category: resolved.category };
        }
        const from = String(m.from || '').trim();
        const isFollowupPrompt = /(?:检查|针对|跟进|对照|复盘)\s*#\d+|SOTA Review & 并行派发|SOTA Guard/.test(body);
        const isOrchestrator = from === 'lead' || from === 'agy-dev' || from === 'gpt' || from === 'opencode';
        // Ignore incidental worker-to-worker harness bug reports (e.g. #12732 fd -> @flowkit preflight fix)
        if (!isFollowupPrompt && !isOrchestrator)
            return null;
        const refMatch = /(?:检查|针对|跟进|对照|复盘)\s*#(\d+)/.exec(body);
        const rootId = refMatch ? Number(refMatch[1]) : rootOf(m);
        if (!rootId || rootId === Number(m.id))
            return null;
        const order = ['permission', 'ci_mr', 'review_sla', 'e2e', 'seed_rollout', 'context_drift', 'knowledge'];
        for (const cat of order) {
            if (catRe[cat].test(body))
                return { rootId, category: cat };
        }
        return null;
    };
    // Index latest server-side follow-up task per "<rootId>:<category>"
    const serverFollowups = new Map();
    for (const m of list) {
        const cls = classifyFollowupTask(m);
        if (!cls)
            continue;
        const key = `${cls.rootId}:${cls.category}`;
        const prev = serverFollowups.get(key);
        if (!prev || Number(m.id) > Number(prev.task.id)) {
            serverFollowups.set(key, { task: m, rootId: cls.rootId, category: cls.category });
        }
    }
    // Index active running/queued child tasks and parked `relay-wait` reports per rootId
    // so Todos match `collect_active_roots()` in `relay-todo-scheduler.py` instead of
    // displaying running or timer-parked threads as misleading `open` cards.
    const activeChildByRoot = new Map();
    const latestReportByRoot = new Map();
    const liveLpTaskIds = new Set(lps.map(lp => Number(lp?.task_id || 0)).filter(n => n > 0));
    for (const m of list) {
        if (!m || !Number(m.id))
            continue;
        const mid = Number(m.id);
        const rid = rootOf(m);
        if (!rid)
            continue;
        const st = String(m.state || '').toLowerCase();
        if (liveLpTaskIds.has(mid) || st === 'running' || st === 'queued') {
            const prev = activeChildByRoot.get(rid) || 0;
            if (mid > prev)
                activeChildByRoot.set(rid, mid);
        }
        if (m.kind === 'report') {
            const prev = latestReportByRoot.get(rid);
            if (!prev || mid > Number(prev.id || 0))
                latestReportByRoot.set(rid, m);
        }
    }
    const parkedWaitByRoot = new Map();
    for (const [rid, rep] of latestReportByRoot.entries()) {
        const rawBody = String(rep?.body || '');
        const nar = parseReportPayload(rawBody).narrative;
        if (/```relay-wait\b/i.test(rawBody) || /```relay-wait\b/i.test(nar) || /已(?:重)?注册\s*`?relay-wait`?/i.test(nar)) {
            parkedWaitByRoot.set(rid, Number(rep.id || rid));
        }
    }
    const outMap = new Map();
    for (const item of extracted) {
        const matched = serverFollowups.get(item.id)?.task;
        if (matched) {
            const mid = Number(matched.id);
            const res = resolveTreeState(mid, item.category);
            if (res.lifecycle === 'open' && activeChildByRoot.has(item.rootId)) {
                outMap.set(item.id, { ...item, lifecycle: 'running', dispatchedTaskId: activeChildByRoot.get(item.rootId) });
            }
            else if (res.lifecycle === 'open' && parkedWaitByRoot.has(item.rootId)) {
                outMap.set(item.id, { ...item, lifecycle: 'waiting', dispatchedTaskId: parkedWaitByRoot.get(item.rootId) });
            }
            else {
                outMap.set(item.id, { ...item, lifecycle: res.lifecycle, dispatchedTaskId: res.activeTaskId || mid });
            }
        }
        else if (activeChildByRoot.has(item.rootId)) {
            outMap.set(item.id, { ...item, lifecycle: 'running', dispatchedTaskId: activeChildByRoot.get(item.rootId) });
        }
        else if (parkedWaitByRoot.has(item.rootId)) {
            outMap.set(item.id, { ...item, lifecycle: 'waiting', dispatchedTaskId: parkedWaitByRoot.get(item.rootId) });
        }
        else {
            outMap.set(item.id, { ...item, lifecycle: 'open' });
        }
    }
    // Reconstruct historical/in-flight follow-up todos directly from server messages
    // even when localStorage is empty or the original trigger closed in latest report.
    const now = Date.now();
    const DONE_RETENTION_MS = 4 * 3600000;
    for (const [id, info] of serverFollowups.entries()) {
        if (dismissed.has(id) || outMap.has(id))
            continue;
        const tid = Number(info.task.id);
        const res = resolveTreeState(tid, info.category);
        const body = String(info.task.body || '');
        // Never resurrect a settled `[relay-todo-scheduler` task back into an `open` Todo
        // when `extractAutoTodos` + `scoreTodoValue` already suppressed or converged it,
        // nor an orphaned `done` scheduler clone whose origin root already rolled out of `/v1/state`.
        if (body.includes('[relay-todo-scheduler') && res.lifecycle === 'open')
            continue;
        if (body.includes('[relay-todo-scheduler') && res.lifecycle === 'done' && !byId.has(info.rootId))
            continue;
        const tsMs = Number(info.task.ts || 0) > 1e12 ? Number(info.task.ts) : Number(info.task.ts || 0) * 1000;
        if (res.lifecycle === 'done' && tsMs && (now - tsMs) > DONE_RETENTION_MS)
            continue;
        const meta = CAT_META[info.category];
        const toList = Array.isArray(info.task.to) ? info.task.to : [];
        const agent = (toList.find((t) => String(t).startsWith('@')) || '@flowkit').replace(/^@/, '');
        const rootMsg = byId.get(info.rootId);
        const rootRaw = rootMsg ? (parseReportPayload(rootMsg.body).narrative || String(rootMsg.body || '')) : '';
        const rootTitle = rootRaw ? firstLine(rootRaw.replace(/^@\S+\s*/, ''), 120) : '';
        const title = rootTitle
            ? `#${info.rootId} ${meta.label} · ${rootTitle}`
            : `#${info.rootId} ${meta.label} · ${firstLine(body.replace(/^@\S+\s*/, ''), 120)}`;
        outMap.set(id, {
            id,
            rootId: info.rootId,
            refMsgId: tid,
            category: info.category,
            label: meta.label,
            priority: meta.priority,
            agent,
            title,
            evidence: firstLine(body.replace(/^@\S+\s*/, ''), 260),
            suggestedPrompt: body,
            ts: Number(info.task.ts || 0),
            lifecycle: res.lifecycle,
            dispatchedTaskId: res.activeTaskId || tid,
        });
    }
    const OPTIMISTIC_TRACK_MS = 60000;
    for (const [id, rec] of Object.entries(tracked || {})) {
        if (!rec || dismissed.has(id))
            continue;
        // Prefer newer server-side follow-up task if one superseded the locally tracked taskId
        const serverTaskId = Number(serverFollowups.get(id)?.task?.id || 0);
        const effectiveTaskId = serverTaskId > Number(rec.taskId || 0) ? serverTaskId : Number(rec.taskId || 0);
        const inWindow = byId.has(effectiveTaskId) || lps.some(lp => Number(lp?.task_id) === effectiveTaskId);
        if (!inWindow) {
            // Every genuinely queued/running task is Class 0 and always present in /v1/state.
            // An older locally tracked taskId absent from the canonical state window has
            // already settled and rolled out — never synthesize a ghost `queued` Todo.
            const recTs = Number(rec.ts || 0);
            if (!recTs || (now - recTs) > OPTIMISTIC_TRACK_MS)
                continue;
        }
        const res = resolveTreeState(effectiveTaskId, rec.category);
        if (res.lifecycle === 'done' && rec.ts && (now - rec.ts) > DONE_RETENTION_MS)
            continue;
        const base = outMap.get(id);
        outMap.set(id, {
            ...(base || {
                id: rec.id,
                rootId: rec.rootId,
                refMsgId: effectiveTaskId,
                category: rec.category,
                label: rec.label,
                priority: rec.priority,
                agent: rec.agent,
                title: rec.title,
                evidence: rec.evidence,
                suggestedPrompt: rec.suggestedPrompt,
                ts: rec.ts,
            }),
            lifecycle: res.lifecycle,
            dispatchedTaskId: res.activeTaskId || effectiveTaskId,
        });
    }
    const stateRank = { running: 0, queued: 1, failed: 2, open: 3, waiting: 4, done: 5 };
    const prioRank = { P0: 0, P1: 1, P2: 2 };
    const sorted = [...outMap.values()].sort((a, b) => {
        const sa = stateRank[a.lifecycle || 'open'];
        const sb = stateRank[b.lifecycle || 'open'];
        if (sa !== sb)
            return sa - sb;
        if (prioRank[a.priority] !== prioRank[b.priority])
            return prioRank[a.priority] - prioRank[b.priority];
        return b.ts - a.ts;
    });
    // Contract-item deduplication (mirrors TLA+ `invNoDuplicateContractTodos`):
    // Multiple child/orphan threads referencing the exact same open contract item
    // (e.g. `deploy-and-3h-retest` across #135892/#135374/#133887/#135660) collapse
    // onto the highest-priority / active canonical Todo card instead of exploding.
    const seenContractKeys = new Set();
    const deduped = [];
    for (const item of sorted) {
        if (item.category === 'contract' && item.lifecycle !== 'done') {
            const m = /（([^）]+)）/.exec(String(item.title || ''));
            const sig = m
                ? m[1].split(',').map(s => s.replace(/等$/, '').trim()).filter(Boolean).sort().join('|')
                : '';
            if (sig) {
                if (seenContractKeys.has(sig))
                    continue;
                seenContractKeys.add(sig);
            }
        }
        deduped.push(item);
    }
    return deduped;
}
