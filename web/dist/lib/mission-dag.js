import { esc } from './text.js?v=6600c36b';
import { parseReport, validateReceipt, receiptIsRevoked, receiptIsExpired } from './report.js?v=1f7ab1f5';
// Track keywords intentionally avoid raw MR numbers so cross-track MR references
// cannot leak messages from Cube or QSC into CDN.
export const MISSION_TRACKS = [
    {
        id: 'cdn-jitter',
        title: 'CDN 集群 CPU & Mem 抖动',
        subtitle: 'Joint CPU + Memory SOTA Pareto convergence · smq_mirror >=12h soak · release-0.0.3',
        keywords: /\b(?:cdn|jitter|rss_ratio|watermark|pacing|smoothness|partial\s+cap|64\s*mib|8647|8636|8622)\b|抖动|内存.*cpu|cpu.*内存/i,
        seedIds: [115475, 136922, 141670, 152241],
    },
    {
        id: 'cube-delivery',
        title: 'Cube 交付',
        subtitle: 'Frontier Cube & OLAP delivery · late-bind / cancel / mirror verification',
        docUrl: 'https://bytedance.my.larkoffice.com/docx/Z0hrdsgW0obUhwxOlTdmQCA7y7e?from=from_copylink',
        keywords: /\b(?:cube|cuboid|frontier|late-bind|olap-cancel|z0hrdsgw0obuhwxoltdmqca7y7e)\b|cube\s*交付/i,
        seedIds: [],
    },
    {
        id: 'query-selection-cache',
        title: 'Query-Selection-Cache SOTA',
        subtitle: 'Row-selection cache SOTA implementation & smq_mirror acceptance',
        keywords: /\b(?:query-selection-cache|selection-cache|row-selection-cache|row_selection|selection\s+probe|tlb-source-host|exclusive-window)\b|query.*cache/i,
        seedIds: [10777, 138081, 139416],
    },
];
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
/** Clip string by visual column width (CJK / wide chars = 2, ASCII = 1) so SVG text never overflows a box. */
export function clipDisplayWidth(text, maxCols) {
    let cols = 0;
    let out = '';
    for (const ch of String(text || '')) {
        const cp = ch.codePointAt(0) || 0;
        const w = (cp >= 0x1100 && (cp <= 0x115f || cp === 0x2329 || cp === 0x232a ||
            (cp >= 0x2e80 && cp <= 0xa4cf && cp !== 0x303f) ||
            (cp >= 0xac00 && cp <= 0xd7a3) ||
            (cp >= 0xf900 && cp <= 0xfaff) ||
            (cp >= 0xfe10 && cp <= 0xfe19) ||
            (cp >= 0xfe30 && cp <= 0xfe6f) ||
            (cp >= 0xff00 && cp <= 0xff60) ||
            (cp >= 0xffe0 && cp <= 0xffe6) ||
            cp >= 0x20000)) ? 2 : 1;
        if (cols + w > maxCols - 1)
            return out + '…';
        out += ch;
        cols += w;
    }
    return out;
}
function cleanHeadline(raw, maxLen = 72) {
    const lines = String(raw || '')
        .split('\n')
        .map((l) => l.trim())
        .filter((l) => l && !l.startsWith('```') && !l.startsWith('|') && !l.startsWith('---') && !/^contract_id=/i.test(l));
    const pick = lines[0] || String(raw || '').replace(/\s+/g, ' ').trim();
    const clean = pick
        .replace(/^#+\s*/, '')
        .replace(/\*\*/g, '')
        .replace(/`/g, '')
        .replace(/^@\S+\s+/, '')
        .replace(/^(?:状态|结论|status)\s*[:：]\s*/i, '')
        .trim();
    return clean.length > maxLen ? clean.slice(0, maxLen - 1) + '…' : clean;
}
function hasRealCommitSha(text) {
    for (const m of String(text || '').matchAll(/\b([0-9a-f]{8,40})\b/g)) {
        if (/[a-f]/.test(m[1]) && /\d/.test(m[1]))
            return true;
    }
    return false;
}
function hasActiveBlocker(text) {
    const low = text.toLowerCase();
    const negatedBlocker = /(?:非阻塞|无阻塞|阻塞已解除|解除阻塞|不再阻塞|unblocked|non-blocking|no\s+blockers?)/i.test(low);
    if (negatedBlocker)
        return false;
    return /```relay-approve\b|阻塞|\bblocked\b|未获批|hard\s*gate\s*fail|硬门禁\s*fail/i.test(low);
}
function classifyNodeKind(m, nar, isLive) {
    if (isLive)
        return 'running';
    const low = nar.toLowerCase();
    if (/\btla_update\b|tla-ts|tla\+|invariant/i.test(low))
        return 'tla_update';
    if (/\bdesign_update\b|设计更新|架构|pareto/i.test(low))
        return 'design_update';
    if (hasActiveBlocker(nar))
        return 'blocker';
    if (/\bsmq_mirror\b|\bmirror\b.*(?:soak|12h|验收|槽|7510|8510|6510)/i.test(low))
        return 'gate_release';
    if (/\bbaton-e2e\b|\bcf\b.*(?:闭环|pass|通过|test|replay)|products\s+ci/i.test(low))
        return 'gate_dev';
    if (/(?:mr\s*!\d+|已合入|已合并|\bmerged\b|pin\s+已更新)/i.test(low))
        return 'mr';
    if (/\bauto-plan\b|\bcontract_id=|\bplan\b|规划/i.test(low) && m.kind === 'task')
        return 'plan';
    if (/\bauto-study\b|收敛|verdict|最终判定|结论/i.test(low))
        return 'decision';
    return 'experiment';
}
/** Parse and bind a report receipt to its source_commit / criteria_sha256.
 *  Explicit envelope fields and prose `source_commit=...` / `criteria_sha256=...`
 *  markers must agree with the receipt; mismatches fail closed. */
function boundReceipt(m, nar) {
    let report = null;
    try {
        report = parseReport(m && m.body);
    }
    catch {
        report = null;
    }
    const raw = report && report.receipt;
    if (!raw || typeof raw !== 'object' || Array.isArray(raw))
        return null;
    const v = validateReceipt(raw);
    const errors = [...v.errors];
    const rec = v.receipt;
    const status = String((report && report.status) || '');
    if (rec) {
        if (report.source_commit && String(report.source_commit) !== rec.source_commit) {
            errors.push('source_commit binding mismatch');
        }
        if (report.criteria_sha256 && String(report.criteria_sha256) !== rec.criteria_sha256) {
            errors.push('criteria_sha256 binding mismatch');
        }
        const sc = /source_commit\s*[=:]\s*([0-9a-f]{40,64})/i.exec(nar);
        if (sc && sc[1].toLowerCase() !== rec.source_commit)
            errors.push('prose source_commit mismatch');
        const cs = /criteria_sha256\s*[=:]\s*([0-9a-f]{64})/i.exec(nar);
        if (cs && cs[1].toLowerCase() !== rec.criteria_sha256)
            errors.push('prose criteria_sha256 mismatch');
        if (receiptIsRevoked(rec))
            errors.push('receipt revoked');
        if (receiptIsExpired(rec))
            errors.push('receipt expired');
        if ((status === 'timeout' || status === 'error' || status === 'stopped') && rec.verdict === 'pass') {
            errors.push('pass receipt conflicts with report status');
        }
        const srv = m && m.receipt_server;
        if (srv && typeof srv === 'object') {
            if (srv.revoked === true)
                errors.push('server evidence revoked');
            const srvState = String(srv.state || '');
            if (srvState && srvState !== 'valid')
                errors.push(`server evidence ${srvState}`);
            if (srv.verdict && String(srv.verdict) !== String(rec.verdict || ''))
                errors.push('server verdict mismatch');
            if (srv.verification_level && String(srv.verification_level) !== String(rec.verification_level || '')) {
                errors.push('server tier mismatch');
            }
            if (srv.can_pass === false && rec.verdict === 'pass')
                errors.push('server evidence cannot pass');
        }
    }
    return rec ? { receipt: rec, valid: errors.length === 0, errors, status } : null;
}
function mapReceiptVerdict(v) {
    if (v === 'pass')
        return 'ok';
    if (v === 'fail')
        return 'fail';
    if (v === 'waiting')
        return 'waiting';
    if (v === 'warn')
        return 'warn';
    return 'unknown';
}
function inferVerdictFromProse(m, nar, isLive) {
    if (isLive)
        return 'running';
    const low = nar.toLowerCase();
    // A scheduled/future gate whose outcome is explicitly still expected (e.g.
    // "23:05:30 旧终判预期 FAIL" with armed timers) is waiting, not an observed fail.
    const futureExpectedFail = /(?:旧终判|终判|下一门禁|下一阶段|未来|预计|expected|scheduled)[^\n。]{0,48}(?:预期|预计|expected)\s*(?:为\s*)?fail/i.test(nar);
    const scheduledGate = /下一门禁|下一阶段时间线|next\s+gate|定时器[^\n]{0,20}(?:armed|active)|OnCalendar/i.test(nar)
        && /(?:\d{1,2}:\d{2}(?::\d{2})?|CST|armed|定时器)/i.test(nar);
    if ((futureExpectedFail || scheduledGate) && !/硬性门禁预期为\s*fail/i.test(nar)) {
        return 'waiting';
    }
    if (/```relay-wait\b|已(?:重)?注册\s*`?relay-wait`?|waiting,\s*not\s*done|等待窗口|进行中|soak\s*进行中/i.test(nar)) {
        return 'waiting';
    }
    const negatedFail = /\b(?:no|0|zero|without|never)\s+(?:remaining\s+)?fail(?:ed|ure)?s?\b|没有\s*fail|无(?:剩余)?\s*fail|0\s*failed/i.test(low);
    if (/\bverdict\s*:?\s*fail\b|\bacceptance_rc=1\b|硬门禁\s*fail|硬性门禁预期为\s*fail|timed\s*out|超时/i.test(low)
        || hasActiveBlocker(nar)
        || (!negatedFail && /\bfail(?:ed|ure)?\b/i.test(low))) {
        return 'fail';
    }
    if (/未闭环|未开始|尚未|保持\s*open|partial|warn/i.test(low)) {
        return 'warn';
    }
    if (/\bpass\b|通过验收|已合并|已合入|回放通过|merged|ok/i.test(low)) {
        return 'ok';
    }
    return m && m.state === 'failed' ? 'fail' : 'ok';
}
function classifyVerdict(m, nar, isLive) {
    if (isLive)
        return { verdict: 'running', source: 'live', receipt: null };
    // A body_cut preview or failed hydration is unknown/truncated: never infer fail/waiting/pass from it.
    if (m && (m.body_cut === true || m.hydration_failed === true)) {
        return { verdict: 'unknown', source: 'unknown', receipt: null };
    }
    const bound = boundReceipt(m, nar);
    if (bound) {
        const rec = bound.receipt;
        if (receiptIsRevoked(rec) || receiptIsExpired(rec)) {
            return { verdict: 'unknown', source: 'unknown', receipt: rec };
        }
        if ((bound.status === 'timeout' || bound.status === 'error' || bound.status === 'stopped')
            && rec.verdict === 'pass') {
            return { verdict: 'unknown', source: 'receipt', receipt: rec };
        }
        const srv = m && m.receipt_server;
        if (srv && (srv.revoked === true || (srv.state && String(srv.state) !== 'valid'))) {
            return { verdict: 'unknown', source: 'unknown', receipt: rec };
        }
        if (rec.verification_level === 'producer_reported') {
            // Producer-reported evidence is upload-only: it can never render PASS.
            if (rec.verdict === 'pass')
                return { verdict: 'warn', source: 'receipt', receipt: rec };
            return { verdict: mapReceiptVerdict(String(rec.verdict || 'unknown')), source: 'receipt', receipt: rec };
        }
        if (bound.valid) {
            return { verdict: mapReceiptVerdict(String(rec.verdict || 'unknown')), source: 'receipt', receipt: rec };
        }
        // Invalid/unbound receipt fails closed to unknown; never inferred prose pass.
        return { verdict: 'unknown', source: 'unknown', receipt: rec };
    }
    return { verdict: inferVerdictFromProse(m, nar, isLive), source: 'inferred', receipt: null };
}
function isDevGateReceipt(rec) {
    const t = String(rec.receipt_type || '');
    if (t === 'gate_dev' || t === 'test' || t === 'deploy' || t === 'review')
        return true;
    return /baton-e2e|products\s+ci|\bcf\b|dev\s+gate/i.test(String(rec.scope || ''));
}
function isReleaseGateReceipt(rec) {
    const t = String(rec.receipt_type || '');
    if (t === 'gate_release' || t === 'soak' || t === 'readback' || t === 'audit')
        return true;
    return /smq_mirror|mirror|soak|release/i.test(String(rec.scope || ''));
}
function receiptCanSatisfyGate(rec) {
    return rec.verification_level === 'independently_read' || rec.verification_level === 'service_attested';
}
function extractMetrics(nar) {
    const pills = [];
    const mr = /(?:MR\s*!|!)(\d{4,5})\b/i.exec(nar);
    if (mr)
        pills.push(`!${mr[1]}`);
    const soak = /(\d+(?:\.\d+)?)\s*(?:h|hours?|小时)\s*(?:soak|浸泡|验收|窗口)?/i.exec(nar);
    if (soak && Number(soak[1]) >= 1 && Number(soak[1]) <= 72)
        pills.push(`${soak[1]}h`);
    if (/\brss_ratio\b|\brss\b.*(?:pass|达标)/i.test(nar)) {
        pills.push(/rss.*(?:fail|超限|超标)/i.test(nar) ? 'RSS FAIL' : 'RSS OK');
    }
    else if (/\bcpu\b.*(?:fail|超限)/i.test(nar)) {
        pills.push('CPU FAIL');
    }
    if (pills.length < 2) {
        const sha = /\b([0-9a-f]{8})\b/.exec(nar);
        if (sha && /[a-f]/.test(sha[1]) && /\d/.test(sha[1]))
            pills.push(sha[1]);
    }
    return pills.slice(0, 2);
}
function mapEmbeddedOutcome(raw) {
    const s = String(raw || '').trim().toLowerCase();
    if (s === 'fail' || s === 'failed' || s === 'blocked' || s === 'error')
        return 'fail';
    if (s === 'waiting' || s === 'pending')
        return 'waiting';
    if (s === 'running' || s === 'active')
        return 'running';
    if (s === 'warn' || s === 'warning' || s === 'partial')
        return 'warn';
    return 'ok';
}
function extractEmbeddedDagNodes(nar, fallbackMsgId, fallbackAgent, fallbackTs) {
    const out = [];
    const validKinds = new Set([
        'plan', 'tla_update', 'design_update', 'experiment', 'gate_dev',
        'gate_release', 'mr', 'blocker', 'decision', 'running',
    ]);
    for (const bm of nar.matchAll(/```(?:relay-dag|auto-study-dag)\s*\n([\s\S]*?)```/gi)) {
        try {
            const parsed = JSON.parse(bm[1] || '{}');
            const rawNodes = Array.isArray(parsed.nodes) ? parsed.nodes : [];
            // Namespace embedded IDs negatively (`-id`) so they never collide with positive Relay msg IDs.
            const toEmbId = (rawId) => -Math.abs(rawId);
            for (const rn of rawNodes) {
                if (!rn || !Number(rn.id))
                    continue;
                const rawId = Number(rn.id);
                const k = String(rn.kind || 'experiment').toLowerCase();
                const kind = (validKinds.has(k) ? k : 'experiment');
                out.push({
                    id: toEmbId(rawId),
                    msgId: Number(rn.msg_id || rn.ref_msg_id || fallbackMsgId),
                    taskId: Number(rn.task_id || rn.msg_id || fallbackMsgId),
                    kind,
                    agent: String(rn.agent || fallbackAgent).replace(/^@/, ''),
                    title: cleanHeadline(String(rn.summary || rn.title || `#${rawId}`), 68),
                    verdict: mapEmbeddedOutcome(rn.outcome),
                    verdictSource: 'embedded',
                    metrics: Array.isArray(rn.metrics) ? rn.metrics.slice(0, 2).map(String) : [],
                    parents: Array.isArray(rn.parents) ? rn.parents.map((x) => toEmbId(Number(x))).filter((x) => x !== 0) : [],
                    supersedes: Number(rn.supersedes || rn.supersedes_id || 0) ? toEmbId(Number(rn.supersedes || rn.supersedes_id)) : 0,
                    ts: Number(rn.ts || fallbackTs),
                });
            }
        }
        catch {
            // Ignore malformed embedded DAG JSON blocks
        }
    }
    return out;
}
/**
 * Evaluate the 6 `rl-feedback-delivery` stages using latest-verdict semantics
 * (chronological reverse scan for pass/fail gates so a later PASS recovers an
 * earlier FAIL instead of remaining permanently stuck).
 */
function buildStages(trackMsgs, nodes, liveCount, waitingCount, mrCount, tlaDesignCount) {
    const nars = trackMsgs.map((m) => unwrapNarrative(m.body));
    const joined = nars.join('\n');
    const low = joined.toLowerCase();
    const hasPlan = /\bauto-plan\b|\bcontract_id=|\bplan\b|规划/i.test(low) || nodes.some((n) => n.kind === 'plan');
    const hasAutoStudy = /\bauto-study\b|\bsqlite\b|optimization_ledger|topic_ledger/i.test(low);
    // Latest-state evaluation for dev gate (baton-e2e+cf / products CI).
    // A valid attested receipt drives the gate; producer_reported can never pass;
    // prose-only fallback is explicitly labeled inferred.
    let devGateState = 'pending';
    let devGateDetail = 'Required before dev merge';
    let devSawUnhydrated = false;
    for (let i = trackMsgs.length - 1; i >= 0; i--) {
        const m = trackMsgs[i];
        if (!m || m.body_cut === true || m.hydration_failed === true) {
            devSawUnhydrated = true;
            continue;
        }
        const nar = nars[i];
        const bound = boundReceipt(m, nar);
        if (bound && isDevGateReceipt(bound.receipt)) {
            const rec = bound.receipt;
            const tag = `receipt ${String(rec.artifact_digest || '').slice(0, 8)}`;
            if (devSawUnhydrated) {
                devGateState = 'active';
                devGateDetail = `latest report unhydrated — dev gate unknown (${tag})`;
                break;
            }
            if (receiptIsRevoked(rec) || receiptIsExpired(rec)) {
                devGateState = 'active';
                devGateDetail = `receipt ${receiptIsRevoked(rec) ? 'revoked' : 'expired'} cannot satisfy dev gate (${tag})`;
                break;
            }
            if ((bound.status === 'timeout' || bound.status === 'error' || bound.status === 'stopped')
                && rec.verdict === 'pass') {
                devGateState = 'active';
                devGateDetail = `pass receipt conflicts with ${bound.status} report (${tag})`;
                break;
            }
            if (!receiptCanSatisfyGate(rec)) {
                if (rec.verdict === 'pass') {
                    devGateState = 'active';
                    devGateDetail = `producer-reported receipt cannot satisfy dev gate (${tag})`;
                }
                else if (rec.verdict === 'fail') {
                    devGateState = 'failed';
                    devGateDetail = `Dev gate failed (producer-reported, ${tag})`;
                }
                else {
                    devGateState = 'active';
                    devGateDetail = `Dev gate ${rec.verdict} (producer-reported, ${tag})`;
                }
                break;
            }
            if (!bound.valid) {
                devGateState = 'active';
                devGateDetail = `invalid receipt cannot satisfy dev gate (${tag}): ${bound.errors.join('; ')}`;
                break;
            }
            if (rec.verdict === 'pass') {
                devGateState = 'done';
                devGateDetail = `Local baton-e2e+cf passed via ${rec.verification_level} ${tag}`;
            }
            else if (rec.verdict === 'fail') {
                devGateState = 'failed';
                devGateDetail = `Dev gate failed via ${rec.verification_level} ${tag}`;
            }
            else {
                devGateState = 'active';
                devGateDetail = `Dev gate ${rec.verdict} via ${rec.verification_level} ${tag}`;
            }
            break;
        }
        const s = nar.toLowerCase();
        if (!/\bbaton-e2e\b|\bproducts\s+ci\b/i.test(s))
            continue;
        if (bound && !bound.valid) {
            devGateState = 'active';
            devGateDetail = `invalid receipt cannot satisfy dev gate (${bound.errors.join('; ')})`;
            break;
        }
        if (devSawUnhydrated) {
            devGateState = 'active';
            devGateDetail = 'latest report unhydrated — dev gate unknown (inferred prose suppressed)';
            break;
        }
        const negFail = /\b(?:no|0|zero)\s+fail|0\s*failed|没有\s*fail/i.test(s);
        if (/baton-e2e.*(?:通过|pass)|回放通过|products.*pass/i.test(s) && (negFail || !/\bfail\b|失败/i.test(s))) {
            devGateState = 'done';
            devGateDetail = 'Local baton-e2e+cf passed (inferred from prose)';
            break;
        }
        if (!negFail && (/\bfail\b|失败/i.test(s))) {
            devGateState = 'failed';
            devGateDetail = 'Dev gate failed on latest run (inferred from prose)';
            break;
        }
        devGateState = 'active';
        devGateDetail = 'In verification (inferred from prose)';
        break;
    }
    // Latest-state evaluation for release gate (smq_mirror >=12h).
    let mirrorState = waitingCount > 0 ? 'active' : 'pending';
    let mirrorDetail = waitingCount > 0 ? `${waitingCount} soak/wait active` : 'Required before release merge';
    let mirrorSawUnhydrated = false;
    for (let i = trackMsgs.length - 1; i >= 0; i--) {
        const m = trackMsgs[i];
        if (!m || m.body_cut === true || m.hydration_failed === true) {
            mirrorSawUnhydrated = true;
            continue;
        }
        const nar = nars[i];
        const bound = boundReceipt(m, nar);
        if (bound && isReleaseGateReceipt(bound.receipt)) {
            const rec = bound.receipt;
            const tag = `receipt ${String(rec.artifact_digest || '').slice(0, 8)}`;
            if (mirrorSawUnhydrated) {
                mirrorState = 'active';
                mirrorDetail = `latest report unhydrated — mirror gate unknown (${tag})`;
                break;
            }
            if (receiptIsRevoked(rec) || receiptIsExpired(rec)) {
                mirrorState = 'active';
                mirrorDetail = `receipt ${receiptIsRevoked(rec) ? 'revoked' : 'expired'} cannot satisfy release gate (${tag})`;
                break;
            }
            if ((bound.status === 'timeout' || bound.status === 'error' || bound.status === 'stopped')
                && rec.verdict === 'pass') {
                mirrorState = 'active';
                mirrorDetail = `pass receipt conflicts with ${bound.status} report (${tag})`;
                break;
            }
            if (!receiptCanSatisfyGate(rec)) {
                if (rec.verdict === 'pass') {
                    mirrorState = 'active';
                    mirrorDetail = `producer-reported receipt cannot satisfy release gate (${tag})`;
                }
                else if (rec.verdict === 'fail') {
                    mirrorState = 'failed';
                    mirrorDetail = `Hard gate FAIL (producer-reported, ${tag})`;
                }
                else {
                    mirrorState = 'active';
                    mirrorDetail = `Mirror gate ${rec.verdict} (producer-reported, ${tag})`;
                }
                break;
            }
            if (!bound.valid) {
                mirrorState = 'active';
                mirrorDetail = `invalid receipt cannot satisfy release gate (${tag}): ${bound.errors.join('; ')}`;
                break;
            }
            if (rec.verdict === 'pass') {
                mirrorState = 'done';
                mirrorDetail = `smq_mirror acceptance passed via ${rec.verification_level} ${tag}`;
            }
            else if (rec.verdict === 'fail') {
                mirrorState = 'failed';
                mirrorDetail = `Hard gate FAIL via ${rec.verification_level} ${tag}`;
            }
            else {
                mirrorState = 'active';
                mirrorDetail = `Mirror gate ${rec.verdict} via ${rec.verification_level} ${tag}`;
            }
            break;
        }
        const s = nar.toLowerCase();
        if (!/\bsmq_mirror\b|\bmirror\b|\bsoak\b/i.test(s))
            continue;
        if (bound && !bound.valid) {
            mirrorState = 'active';
            mirrorDetail = `invalid receipt cannot satisfy release gate (${bound.errors.join('; ')})`;
            break;
        }
        if (mirrorSawUnhydrated) {
            mirrorState = 'active';
            mirrorDetail = 'latest report unhydrated — mirror gate unknown (inferred prose suppressed)';
            break;
        }
        const futureExpected = /(?:旧终判|终判|下一门禁|下一阶段|未来|预计|expected|scheduled)[^\n。]{0,48}(?:预期|预计|expected)\s*(?:为\s*)?fail/i.test(nar)
            || /下一门禁|下一阶段时间线|next\s+gate|定时器[^\n]{0,20}(?:armed|active)|OnCalendar/i.test(nar);
        if (futureExpected && !/硬性门禁预期为\s*fail/i.test(nar)) {
            mirrorState = 'active';
            mirrorDetail = waitingCount > 0 ? `${waitingCount} soak/wait active (inferred from prose)` : 'Scheduled gate pending (inferred from prose)';
            break;
        }
        const negFail = /\b(?:no|0|zero)\s+fail|0\s*failed|没有\s*fail/i.test(s);
        const isPass = /(?:smq_mirror|mirror|soak).*(?:通过验收|accepted|验收通过|\bpass\b)/i.test(s)
            && (negFail || !/硬门禁\s*fail|rss.*fail|未开始|verdict\s*:?\s*fail|acceptance_rc=1/i.test(s));
        const isFail = !negFail && /(?:硬门禁\s*fail|硬性门禁预期为\s*fail|verdict\s*:?\s*fail|acceptance_rc=1|rss.*(?:fail|超限|超标))/i.test(s);
        if (isPass) {
            mirrorState = 'done';
            mirrorDetail = 'smq_mirror acceptance passed (inferred from prose)';
            break;
        }
        if (isFail) {
            mirrorState = 'failed';
            mirrorDetail = 'Hard gate FAIL (RSS/CPU) on latest soak (inferred from prose)';
            break;
        }
        mirrorState = 'active';
        mirrorDetail = waitingCount > 0 ? `${waitingCount} soak/wait active (inferred from prose)` : 'Mirror verification in progress (inferred from prose)';
        break;
    }
    const mrMerged = /已合入|已合并|\bmerged\b/i.test(low);
    const hasPolicySync = /\bmr-lint\b|\bnmem\b|policy-update|flowkit\s*`?main`?/i.test(low);
    const hasDev = nodes.some((n) => n.kind === 'experiment' || n.kind === 'mr')
        || hasRealCommitSha(joined)
        || devGateState === 'done'
        || mirrorState === 'done'
        || mrMerged;
    return [
        {
            key: 'plan',
            label: '1. Plan',
            state: hasPlan ? 'done' : liveCount > 0 ? 'active' : 'pending',
            detail: hasPlan ? 'auto-plan / contract bound' : 'No auto-plan detected yet',
        },
        {
            key: 'dev',
            label: '2. Branch Dev',
            state: liveCount > 0 ? 'active' : hasDev ? 'done' : 'pending',
            detail: liveCount > 0 ? `${liveCount} active runner(s)` : hasDev ? 'Commits / experiments recorded' : 'Waiting for branch work',
        },
        {
            key: 'dag',
            label: '3. TLA/DAG',
            state: (tlaDesignCount > 0 || hasAutoStudy) ? 'done' : mrCount >= 3 ? 'warn' : 'pending',
            detail: (tlaDesignCount > 0 || hasAutoStudy)
                ? `${tlaDesignCount} TLA/design node(s)${hasAutoStudy ? ' · auto-study' : ''}`
                : mrCount >= 3 ? 'Many MRs without TLA/auto-study' : 'Record SQLite3 DAG',
        },
        {
            key: 'gate_dev',
            label: '4. baton-e2e+cf',
            state: devGateState,
            detail: devGateDetail,
        },
        {
            key: 'gate_release',
            label: '5. smq_mirror 12h',
            state: mirrorState,
            detail: mirrorDetail,
        },
        {
            key: 'mr_sync',
            label: '6. MR & Sync',
            state: (mrMerged && hasPolicySync) ? 'done' : mrCount > 0 ? 'active' : 'pending',
            detail: (mrMerged && hasPolicySync) ? `${mrCount} MR(s) merged + synced` : mrCount > 0 ? `${mrCount} MR(s) in flight` : 'Complete MR only',
        },
    ];
}
/**
 * Assign each message to at most one primary mission track (seed match first,
 * then most specific keyword match: QSC -> Cube -> CDN) to prevent cross-track
 * contamination.
 */
function primaryTrackForMessage(m, rootId) {
    const mid = Number(m.id);
    for (const def of MISSION_TRACKS) {
        if (def.seedIds.includes(mid) || def.seedIds.includes(rootId))
            return def.id;
    }
    const nar = unwrapNarrative(m.body);
    // Check most specific tracks first (QSC, Cube, then CDN)
    const order = ['query-selection-cache', 'cube-delivery', 'cdn-jitter'];
    for (const id of order) {
        const def = MISSION_TRACKS.find((d) => d.id === id);
        if (def && def.keywords.test(nar))
            return def.id;
    }
    return null;
}
const TOPIC_TO_TRACK_ID = {
    'cdn-cpu-mem-jitter': 'cdn-jitter',
    'cdn-jitter': 'cdn-jitter',
    'cube-delivery': 'cube-delivery',
    'query-selection-cache': 'query-selection-cache',
};
function mapDeliveryNodeKind(kind) {
    const k = String(kind || '').toLowerCase();
    if (k === 'plan')
        return 'plan';
    if (k === 'tla_update')
        return 'tla_update';
    if (k === 'design_update')
        return 'design_update';
    if (k === 'experiment')
        return 'experiment';
    if (k === 'convergence' || k === 'decision' || k === 'hypothesis')
        return 'decision';
    return 'experiment';
}
function mapDeliveryNodeVerdict(n) {
    const gng = String(n.go_no_go || '').toLowerCase();
    const sum = String(n.summary || '').toLowerCase();
    if (/no-?go|\bfail(?:ed|ure)?\b|rejected/.test(gng) || /\bno-?go\b/.test(sum))
        return 'fail';
    if (/warn|partial|defer|pending/.test(gng))
        return 'warn';
    if (/\bgo\b|\bpass\b|converged|merged/.test(gng) || n.kind === 'convergence')
        return 'ok';
    return 'ok';
}
function buildDeliveryTrackView(dt, base) {
    const trackId = TOPIC_TO_TRACK_ID[dt.topic] || dt.topic;
    const rawNodes = Array.isArray(dt.nodes) ? dt.nodes : [];
    const agents = new Set(base ? base.agents : []);
    if (dt.owner)
        agents.add(dt.owner.replace(/^@/, ''));
    const commits = new Set();
    const nodes = rawNodes.map((rn) => {
        const ag = String(rn.author || dt.owner || 'agent').replace(/^@/, '');
        if (ag)
            agents.add(ag);
        if (rn.commit_sha)
            commits.add(rn.commit_sha);
        const metrics = [];
        if (rn.go_no_go)
            metrics.push(rn.go_no_go.toUpperCase().slice(0, 12));
        if (rn.commit_sha)
            metrics.push(rn.commit_sha.slice(0, 8));
        if (rn.branch)
            metrics.push(rn.branch.slice(0, 18));
        return {
            id: Number(rn.id),
            msgId: base ? base.latestMsgId : 0,
            taskId: base ? base.latestTaskId : 0,
            kind: mapDeliveryNodeKind(rn.kind),
            agent: ag || 'agent',
            title: cleanHeadline(String(rn.summary || rn.kind || ''), 62),
            verdict: mapDeliveryNodeVerdict(rn),
            verdictSource: 'receipt',
            sourceCommit: rn.commit_sha || undefined,
            metrics: metrics.slice(0, 3),
            parents: Array.isArray(rn.parents) ? rn.parents.map(Number).filter((p) => Number.isFinite(p)) : [],
            supersedes: Number(rn.supersedes || 0) || 0,
            ts: rn.recorded_at ? Date.parse(rn.recorded_at) || 0 : 0,
        };
    });
    const idSet = new Set(nodes.map((n) => n.id));
    const edgePrio = { feeds: 1, blocks: 2, supersedes: 3 };
    const edgeMap = new Map();
    const addEdge = (from, to, relation) => {
        if (from === to || !idSet.has(from) || !idSet.has(to))
            return;
        const k = `${from}->${to}`;
        const prev = edgeMap.get(k);
        if (!prev || edgePrio[relation] > edgePrio[prev.relation]) {
            edgeMap.set(k, { from, to, relation });
        }
    };
    for (let i = 0; i < nodes.length; i++) {
        const n = nodes[i];
        if (n.supersedes && idSet.has(n.supersedes))
            addEdge(n.supersedes, n.id, 'supersedes');
        if (n.parents.length) {
            for (const p of n.parents)
                addEdge(p, n.id, n.verdict === 'fail' ? 'blocks' : 'feeds');
        }
        else if (i > 0 && !n.supersedes) {
            addEdge(nodes[i - 1].id, n.id, n.verdict === 'fail' ? 'blocks' : 'feeds');
        }
    }
    const edges = [...edgeMap.values()];
    const comps = dt.score?.components || [];
    const stageKeys = ['plan', 'dev', 'dag', 'gate_dev', 'gate_release', 'mr_sync'];
    const stages = comps.length
        ? comps.slice(0, 6).map((c, idx) => {
            const full = c.weight > 0 && c.earned >= c.weight;
            const zero = c.weight > 0 && c.earned === 0;
            const st = full ? 'done' : zero ? 'failed' : c.deductions.length ? 'warn' : 'active';
            const ded = c.deductions.length ? ` — ${c.deductions[0]}` : '';
            return {
                key: stageKeys[idx] || 'dag',
                label: `${idx + 1}. ${c.id} (${c.earned}/${c.weight})`,
                state: st,
                detail: `${c.label}${ded}`,
            };
        })
        : (base ? base.stages : []);
    const findings = Array.isArray(dt.findings) ? dt.findings : [];
    const hasErrors = findings.some((f) => f.severity === 'error');
    const outNorm = String(dt.outcome || 'unknown').toLowerCase();
    const outcome = outNorm === 'pass' || outNorm === 'fail' || outNorm === 'blocked' ? outNorm : 'unknown';
    const statusNorm = String(dt.status || '').toLowerCase();
    const status = (base && base.liveCount > 0)
        ? 'running'
        : (outcome === 'fail' || outcome === 'blocked' || hasErrors)
            ? 'blocked'
            : (statusNorm === 'converged' && outcome === 'pass')
                ? 'converged'
                : 'waiting';
    const errCount = findings.filter((f) => f.severity === 'error').length;
    const warnCount = findings.filter((f) => f.severity !== 'error').length;
    const diagnosis = status === 'converged'
        ? `Converged (${dt.score ? `Grade ${dt.score.grade} ${dt.score.total}/${dt.score.max}` : 'PASS'}) — SOTA practice recorded`
        : `${errCount} error(s), ${warnCount} warning(s) · status=${dt.status || 'unknown'} · ${dt.score ? `Grade ${dt.score.grade} ${dt.score.total}/${dt.score.max}` : 'not converged'}`;
    const tlaDesignCount = nodes.filter((n) => n.kind === 'tla_update' || n.kind === 'design_update' || n.supersedes !== 0).length;
    return {
        id: trackId,
        title: base ? base.title : dt.title,
        subtitle: `${dt.topic} · SQLite3 / auto-study ledger (${dt.source || 'live'})`,
        docUrl: base?.docUrl,
        dataSource: 'rl-delivery',
        outcome,
        score: dt.score,
        findings,
        sotaDecision: dt.decision || '',
        nextAction: dt.next_action || '',
        recordCount: dt.record_count ?? rawNodes.length,
        metricCount: dt.metric_count ?? 0,
        updatedAt: dt.updated_at || '',
        status,
        diagnosis,
        latestHeadline: dt.decision || (nodes[nodes.length - 1]?.title || dt.title),
        latestMsgId: base ? base.latestMsgId : 0,
        latestTaskId: base ? base.latestTaskId : 0,
        latestTs: dt.generated_at_unix_ms || (base ? base.latestTs : 0),
        agents: [...agents].sort(),
        liveCount: base ? base.liveCount : 0,
        waitingCount: base ? base.waitingCount : 0,
        mrCount: base ? base.mrCount : 0,
        commitCount: Math.max(commits.size, base ? base.commitCount : 0),
        tlaDesignCount,
        totalNodes: dt.record_count ?? nodes.length,
        truncated: (dt.record_count ?? nodes.length) > nodes.length,
        stages,
        nodes,
        edges,
    };
}
/**
 * Synthesize WYSIWYG Mission Progress & Flat Optimization Flow DAGs.
 * Prefers real `skill:rl-feedback-delivery` SQLite3 / `auto-study` snapshots
 * when available, falling back to Relay message telemetry with an explicit
 * missing-ledger warning for tracks not yet recording `auto-study` data.
 */
export function buildMissionDags(messages, liveProgress = [], deliverySnapshot) {
    const list = [...(Array.isArray(messages) ? messages : [])]
        .filter((m) => m && Number(m.id) > 0 && m.kind !== 'progress' && m.kind !== 'control' && m.kind !== 'status' && m.kind !== 'feedback')
        .sort((a, b) => Number(a.id) - Number(b.id));
    const byId = new Map();
    for (const m of list)
        byId.set(Number(m.id), m);
    const rootOf = (m) => {
        let cur = m;
        let guard = 0;
        while (cur && Number(cur.reply_to) > 0 && byId.has(Number(cur.reply_to)) && guard++ < 20) {
            cur = byId.get(Number(cur.reply_to));
        }
        return Number(cur?.id || m?.reply_to || m?.id || 0);
    };
    const liveByTask = new Map();
    for (const lp of (Array.isArray(liveProgress) ? liveProgress : [])) {
        const tid = Number(lp?.task_id || 0);
        const ag = String(lp?.from || '').replace(/^@/, '').trim();
        if (tid > 0 && ag)
            liveByTask.set(tid, ag);
    }
    const msgsByTrack = new Map();
    for (const def of MISSION_TRACKS)
        msgsByTrack.set(def.id, []);
    for (const m of list) {
        const tid = primaryTrackForMessage(m, rootOf(m));
        if (tid && msgsByTrack.has(tid))
            msgsByTrack.get(tid).push(m);
    }
    const baseTracks = MISSION_TRACKS.map((def) => {
        const trackMsgs = msgsByTrack.get(def.id) || [];
        const agents = new Set();
        const mrs = new Set();
        const commits = new Set();
        let liveCount = 0;
        let waitingCount = 0;
        const nodeById = new Map();
        const nodeOrder = [];
        const upsertNode = (n) => {
            if (nodeById.has(n.id)) {
                // Re-append on update so the bounded window orders by latest write, not first sight.
                const idx = nodeOrder.indexOf(n.id);
                if (idx >= 0)
                    nodeOrder.splice(idx, 1);
            }
            nodeOrder.push(n.id);
            nodeById.set(n.id, n); // Latest report wins on duplicate embedded IDs
        };
        for (const m of trackMsgs) {
            const mid = Number(m.id);
            const nar = unwrapNarrative(m.body);
            const ag = String(m.from || 'lead').replace(/^@/, '').trim();
            if (ag && ag !== 'lead' && ag !== 'ops' && ag !== 'system')
                agents.add(ag);
            for (const mm of nar.matchAll(/(?:MR\s*!|!)(\d{4,5})\b/gi))
                mrs.add(mm[1]);
            for (const cm of nar.matchAll(/\b([0-9a-f]{8})\b/g)) {
                if (/[a-f]/.test(cm[1]) && /\d/.test(cm[1]))
                    commits.add(cm[1]);
            }
            const embedded = extractEmbeddedDagNodes(nar, mid, ag, Number(m.ts || 0));
            for (const en of embedded)
                upsertNode(en);
            const proseNar = nar.replace(/```(?:relay-dag|auto-study-dag)\s*\n[\s\S]*?```/gi, '').trim() || nar;
            const taskId = m.kind === 'report' && Number(m.reply_to || 0) > 0 ? Number(m.reply_to) : mid;
            const isLive = m.kind !== 'report' && (liveByTask.has(mid) || m.state === 'running');
            if (isLive && m.kind === 'task')
                liveCount++;
            const isSignal = m.kind === 'report' || isLive || Number(m.reply_to || 0) === 0 || /```relay-approve\b|auto-plan/i.test(proseNar);
            if (!isSignal)
                continue;
            const kind = classifyNodeKind(m, proseNar, isLive);
            const classified = classifyVerdict(m, proseNar, isLive);
            const verdict = classified.verdict;
            if (verdict === 'waiting')
                waitingCount++;
            const parents = [];
            const rt = Number(m.reply_to || 0);
            if (rt > 0 && nodeById.has(rt))
                parents.push(rt);
            upsertNode({
                id: mid,
                msgId: mid,
                taskId,
                kind,
                agent: ag || 'agent',
                title: cleanHeadline(nar, 62),
                verdict,
                verdictSource: classified.source,
                evidenceDigest: classified.receipt ? String(classified.receipt.artifact_digest || '') || undefined : undefined,
                verificationLevel: classified.receipt ? String(classified.receipt.verification_level || '') || undefined : undefined,
                sourceCommit: classified.receipt ? String(classified.receipt.source_commit || '') || undefined : undefined,
                criteriaSha256: classified.receipt ? String(classified.receipt.criteria_sha256 || '') || undefined : undefined,
                metrics: extractMetrics(nar),
                parents,
                supersedes: 0,
                ts: Number(m.ts || 0),
            });
        }
        const rawNodes = nodeOrder.map((id) => nodeById.get(id)).filter(Boolean);
        const totalNodes = rawNodes.length;
        const DAG_WINDOW = 12;
        const DAG_WINDOW_MAX = 24;
        const truncated = totalNodes > DAG_WINDOW;
        const selectedIds = new Set(nodeOrder.slice(-DAG_WINDOW));
        if (truncated) {
            // Preserve parent edges by pulling missing direct parents into the bounded window.
            for (const id of [...selectedIds].reverse()) {
                if (selectedIds.size >= DAG_WINDOW_MAX)
                    break;
                const n = nodeById.get(id);
                if (!n)
                    continue;
                for (const p of n.parents) {
                    if (selectedIds.size >= DAG_WINDOW_MAX)
                        break;
                    if (!selectedIds.has(p) && nodeById.has(p))
                        selectedIds.add(p);
                }
            }
        }
        const nodes = nodeOrder.filter((id) => selectedIds.has(id)).map((id) => nodeById.get(id)).filter(Boolean);
        const idSet = new Set(nodes.map((n) => n.id));
        // Deduplicate edges per `(from, to)` with priority: supersedes > blocks > feeds.
        const edgePrio = { feeds: 1, blocks: 2, supersedes: 3 };
        const edgeMap = new Map();
        const addEdge = (from, to, relation) => {
            if (from === to || !idSet.has(from) || !idSet.has(to))
                return;
            const k = `${from}->${to}`;
            const prev = edgeMap.get(k);
            if (!prev || edgePrio[relation] > edgePrio[prev.relation]) {
                edgeMap.set(k, { from, to, relation });
            }
        };
        const lastByKindAgent = new Map();
        for (let i = 0; i < nodes.length; i++) {
            const n = nodes[i];
            n.parents = n.parents.filter((p) => p !== n.id && nodeById.has(p));
            if (n.supersedes === n.id || !nodeById.has(n.supersedes))
                n.supersedes = 0;
            const ka = `${n.agent}:${n.kind}`;
            const prevSame = n.id > 0 ? lastByKindAgent.get(ka) : undefined;
            if (n.supersedes !== 0) {
                addEdge(n.supersedes, n.id, 'supersedes');
            }
            else if (prevSame && prevSame.id !== n.id && (prevSame.verdict === 'fail' || prevSame.verdict === 'warn' || prevSame.verdict === 'waiting')) {
                n.supersedes = prevSame.id;
                addEdge(prevSame.id, n.id, 'supersedes');
            }
            if (n.id > 0)
                lastByKindAgent.set(ka, n);
            if (n.parents.length) {
                for (const p of n.parents) {
                    addEdge(p, n.id, n.kind === 'blocker' ? 'blocks' : 'feeds');
                }
            }
            else if (i > 0 && n.supersedes === 0) {
                addEdge(nodes[i - 1].id, n.id, n.kind === 'blocker' ? 'blocks' : 'feeds');
            }
        }
        const edges = [...edgeMap.values()];
        const tlaDesignCount = nodes.filter((n) => n.kind === 'tla_update' || n.kind === 'design_update' || n.supersedes !== 0).length;
        const stages = buildStages(trackMsgs, nodes, liveCount, waitingCount, mrs.size, tlaDesignCount);
        const latest = nodes[nodes.length - 1];
        const hasFailStage = stages.some((s) => s.state === 'failed') || (latest && (latest.verdict === 'fail' || latest.kind === 'blocker'));
        const allGatesDone = stages[3].state === 'done' && stages[4].state === 'done';
        const status = liveCount > 0
            ? 'running'
            : hasFailStage
                ? 'blocked'
                : waitingCount > 0
                    ? 'waiting'
                    : allGatesDone
                        ? 'converged'
                        : nodes.length > 0
                            ? 'waiting'
                            : 'quiet';
        const diagnosis = nodes.length === 0
            ? 'No messages in current window — open historical thread or dispatch rl-feedback-delivery check'
            : hasFailStage
                ? 'Gate/blocker detected — converge on isolated branch + smq_mirror before next MR'
                : (mrs.size >= 4 && tlaDesignCount === 0)
                    ? 'patch-spraying risk — record TLA/design evolution in SQLite3 + auto-study'
                    : allGatesDone
                        ? 'converged — dev & mirror gates passed'
                        : liveCount > 0
                            ? `active (${liveCount} running) — tracking rl-feedback-delivery stages`
                            : waitingCount > 0
                                ? `waiting on ${waitingCount} async soak/watcher gate(s)`
                                : 'in progress — awaiting next verified gate receipt';
        return {
            id: def.id,
            title: def.title,
            subtitle: def.subtitle,
            docUrl: def.docUrl,
            dataSource: 'task-fallback',
            outcome: 'unknown',
            findings: [
                {
                    id: 'ledger.missing',
                    severity: 'warn',
                    title: 'No rl-feedback-delivery SQLite3 / auto-study ledger yet',
                    detail: 'Showing fallback Relay task telemetry only — record plan, experiments, metrics, and convergence in SQLite3 + auto-study.',
                },
            ],
            sotaDecision: '',
            nextAction: '',
            status,
            diagnosis,
            latestHeadline: latest ? latest.title : 'No recent activity in state window',
            latestMsgId: latest ? latest.msgId : (def.seedIds[0] || 0),
            latestTaskId: latest ? latest.taskId : (def.seedIds[0] || 0),
            latestTs: latest ? latest.ts : 0,
            agents: [...agents].sort(),
            liveCount,
            waitingCount,
            mrCount: mrs.size,
            commitCount: commits.size,
            tlaDesignCount,
            totalNodes,
            truncated,
            stages,
            nodes,
            edges,
        };
    });
    const snapTracks = Array.isArray(deliverySnapshot?.tracks) ? deliverySnapshot.tracks : [];
    if (!snapTracks.length)
        return baseTracks;
    const trackById = new Map();
    for (const t of baseTracks)
        trackById.set(t.id, t);
    const out = [];
    const consumed = new Set();
    // Put real rl-feedback-delivery tracks FIRST (real SQLite3/auto-study data),
    // merging with known track metadata/docUrl when applicable.
    for (const dt of snapTracks) {
        const mappedId = TOPIC_TO_TRACK_ID[dt.topic] || dt.topic;
        const base = trackById.get(mappedId) || null;
        if (base)
            consumed.add(base.id);
        out.push(buildDeliveryTrackView(dt, base));
    }
    for (const t of baseTracks) {
        if (!consumed.has(t.id))
            out.push(t);
    }
    return out;
}
function fnv1a(str) {
    let h = 0x811c9dc5;
    for (let i = 0; i < str.length; i++) {
        h ^= str.charCodeAt(i);
        h = Math.imul(h, 0x01000193) >>> 0;
    }
    return h.toString(16).padStart(8, '0');
}
/** Deterministic repaint key for the Mission DAG view: hashes node verdicts,
 *  metrics, evidence digests, stages, and edges so verdict-only changes repaint. */
export function missionDagKey(tracks) {
    const parts = (Array.isArray(tracks) ? tracks : []).map((t) => {
        const nodes = t.nodes.map((n) => [
            n.id, n.msgId, n.verdict, n.verdictSource || '', n.evidenceDigest || '',
            n.verificationLevel || '', n.title, n.supersedes, (n.metrics || []).join(','),
            (n.parents || []).join(','),
        ].join(':')).join(';');
        const edges = t.edges.map((e) => `${e.from}>${e.to}:${e.relation}`).join(';');
        const stages = t.stages.map((s) => `${s.key}:${s.state}:${s.detail}`).join(';');
        return [
            t.id, t.dataSource, t.outcome || '', t.score ? `${t.score.grade}:${t.score.total}` : '',
            t.findings.map((f) => `${f.severity}:${f.title}`).join(';'),
            t.sotaDecision || '', t.nextAction || '',
            t.status, t.latestMsgId, t.latestTs, t.liveCount, t.waitingCount,
            t.mrCount, t.commitCount, t.tlaDesignCount, t.totalNodes, t.truncated ? 1 : 0,
            nodes, edges, stages,
        ].join('|');
    }).join('||');
    return fnv1a(parts);
}
const NODE_W = 216;
const NODE_H = 74;
const COL_GAP = 48;
const ROW_GAP = 20;
const PAD_X = 16;
const PAD_Y = 16;
/** Filter out self-edges and DFS back-edges so cyclic inputs never blow up layering. */
function acyclicEdges(nodes, edges) {
    const idSet = new Set(nodes.map((n) => n.id));
    const state = new Map(); // 0=unvisited, 1=visiting, 2=done
    const adj = new Map();
    for (const e of edges) {
        if (e.from === e.to || !idSet.has(e.from) || !idSet.has(e.to))
            continue;
        const arr = adj.get(e.from) || [];
        arr.push(e);
        adj.set(e.from, arr);
    }
    const kept = [];
    const dfs = (u) => {
        state.set(u, 1);
        for (const e of (adj.get(u) || [])) {
            const st = state.get(e.to) || 0;
            if (st === 1)
                continue; // drop cycle-closing back-edge
            kept.push(e);
            if (st === 0)
                dfs(e.to);
        }
        state.set(u, 2);
    };
    for (const n of nodes) {
        if ((state.get(n.id) || 0) === 0)
            dfs(n.id);
    }
    return kept;
}
/**
 * Deterministic, cycle-safe, collision-free layered DAG layout.
 * Guarantees zero bounding-box overlap and strictly bounded `O(N)` width.
 */
export function layoutMissionDag(nodes, edges) {
    if (!nodes.length)
        return { nodes: [], edges: [], width: 320, height: 84 };
    const safeEdges = acyclicEdges(nodes, edges);
    const colById = new Map();
    for (const n of nodes)
        colById.set(n.id, 0);
    const maxCol = Math.max(0, nodes.length - 1);
    for (let pass = 0; pass < nodes.length; pass++) {
        let changed = false;
        for (const e of safeEdges) {
            const cf = colById.get(e.from);
            const ct = colById.get(e.to);
            if (cf !== undefined && ct !== undefined && ct < cf + 1) {
                colById.set(e.to, Math.min(maxCol, cf + 1));
                changed = true;
            }
        }
        if (!changed)
            break;
    }
    const cols = new Map();
    for (const n of nodes) {
        const c = colById.get(n.id) || 0;
        const arr = cols.get(c) || [];
        arr.push(n);
        cols.set(c, arr);
    }
    const colKeys = [...cols.keys()].sort((a, b) => a - b);
    const layoutNodes = [];
    const byId = new Map();
    let maxRows = 1;
    for (let ci = 0; ci < colKeys.length; ci++) {
        const arr = cols.get(colKeys[ci]) || [];
        if (arr.length > maxRows)
            maxRows = arr.length;
        for (let ri = 0; ri < arr.length; ri++) {
            const ln = {
                node: arr[ri],
                col: ci,
                row: ri,
                x: PAD_X + ci * (NODE_W + COL_GAP),
                y: PAD_Y + ri * (NODE_H + ROW_GAP),
                w: NODE_W,
                h: NODE_H,
            };
            layoutNodes.push(ln);
            byId.set(ln.node.id, ln);
        }
    }
    const layoutEdges = [];
    for (const e of safeEdges) {
        const from = byId.get(e.from);
        const to = byId.get(e.to);
        if (from && to && from.node.id !== to.node.id) {
            layoutEdges.push({ from, to, relation: e.relation });
        }
    }
    const width = PAD_X * 2 + colKeys.length * NODE_W + Math.max(0, colKeys.length - 1) * COL_GAP;
    const height = PAD_Y * 2 + maxRows * NODE_H + Math.max(0, maxRows - 1) * ROW_GAP;
    return { nodes: layoutNodes, edges: layoutEdges, width, height };
}
const KIND_LABELS = {
    plan: 'PLAN',
    tla_update: 'TLA+',
    design_update: 'DESIGN',
    experiment: 'EXP',
    gate_dev: 'DEV GATE',
    gate_release: 'MIRROR',
    mr: 'MR',
    blocker: 'BLOCKER',
    decision: 'VERDICT',
    running: 'RUNNING',
};
/**
 * Render a track's flat Optimization Flow DAG as an interactive, clickable SVG
 * with track-scoped marker IDs and CJK-aware text clipping.
 */
export function renderMissionDagSvg(track) {
    const layout = layoutMissionDag(track.nodes, track.edges);
    if (!layout.nodes.length) {
        return `<div class="mdag-empty">No recent nodes in state window for <b>${esc(track.title)}</b>. Click <b>Open</b> or dispatch a check to populate the live DAG.</div>`;
    }
    const mPrefix = `mdag-${track.id.replace(/[^a-z0-9_-]/gi, '')}`;
    const edgePaths = layout.edges.map((e) => {
        const x1 = e.from.x + e.from.w;
        const y1 = e.from.y + e.from.h / 2;
        const x2 = e.to.x;
        const y2 = e.to.y + e.to.h / 2;
        const dx = Math.max(24, (x2 - x1) * 0.48);
        const d = `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;
        const cls = e.relation === 'supersedes' ? 'mdag-edge supersedes' : e.relation === 'blocks' ? 'mdag-edge blocks' : 'mdag-edge feeds';
        const marker = e.relation === 'supersedes'
            ? `url(#${mPrefix}-warn)`
            : e.relation === 'blocks'
                ? `url(#${mPrefix}-err)`
                : `url(#${mPrefix}-arr)`;
        return `<path class="${cls}" d="${d}" marker-end="${marker}" />`;
    }).join('');
    const nodeEls = layout.nodes.map((ln) => {
        const n = ln.node;
        const kindLbl = KIND_LABELS[n.kind] || 'STEP';
        const vCls = `v-${n.verdict}`;
        const titleClip = clipDisplayWidth(n.title, 26);
        const displayId = n.id < 0 ? `L${Math.abs(n.id)}` : `#${n.msgId}`;
        const supLabel = n.supersedes < 0 ? `L${Math.abs(n.supersedes)}` : `#${n.supersedes}`;
        const sourceTag = n.verdictSource === 'inferred' ? ' · inferred' : (n.verdictSource === 'receipt' && n.evidenceDigest ? ` · ${n.evidenceDigest.slice(0, 8)}` : '');
        const metricTxt = (n.metrics.length ? n.metrics.join(' · ') : (n.supersedes ? `supersedes ${supLabel}` : n.verdict)) + sourceTag;
        return `<g class="mdag-node ${vCls} k-${esc(n.kind)}" data-dag-open="${esc(n.taskId)}" data-dag-msg="${esc(n.msgId)}" role="button" tabindex="0" aria-label="${esc(`${kindLbl} ${displayId} by @${n.agent}: ${n.title}${sourceTag}`)}" transform="translate(${ln.x},${ln.y})">
      <title>${esc(displayId)} [${esc(kindLbl)}] @${esc(n.agent)}: ${esc(n.title)}${esc(sourceTag)}</title>
      <rect class="mdag-box" width="${ln.w}" height="${ln.h}" rx="10" />
      <rect class="mdag-stripe" width="4" height="${ln.h}" rx="2" />
      <text class="mdag-kind" x="14" y="18">${esc(kindLbl)} · @${esc(n.agent)}</text>
      <text class="mdag-id" x="${ln.w - 10}" y="18" text-anchor="end">${esc(displayId)}</text>
      <text class="mdag-title" x="14" y="40">${esc(titleClip)}</text>
      <text class="mdag-meta" x="14" y="60">${esc(clipDisplayWidth(metricTxt, 28))}</text>
    </g>`;
    }).join('');
    return `<div class="mdag-canvas" role="region" aria-label="${esc(track.title)} Optimization Flow DAG">
    <svg class="mdag-svg" viewBox="0 0 ${layout.width} ${layout.height}" width="${layout.width}" height="${layout.height}">
      <defs>
        <marker id="${mPrefix}-arr" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M 0 1 L 10 5 L 0 9 z" class="mdag-arr-fill"/></marker>
        <marker id="${mPrefix}-warn" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M 0 1 L 10 5 L 0 9 z" class="mdag-arr-warn"/></marker>
        <marker id="${mPrefix}-err" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M 0 1 L 10 5 L 0 9 z" class="mdag-arr-err"/></marker>
      </defs>
      ${edgePaths}
      ${nodeEls}
    </svg>
  </div>`;
}
