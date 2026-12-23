/* ---------- trace parsing ---------- */
export function parseProgress(body) {
    const rows = String(body || '').split('\n');
    const head = rows[0] || '';
    const now = head.match(/^#(\d+)\s*·\s*(\d+)s\s*(?:·\s*(.*))?$/);
    const old = head.match(/^#(\d+)\s*\((\d+)s\)\s*[—-]\s*(.*)$/);
    const m = now || old;
    return { secs: m ? Number(m[2]) : 0, status: m ? (m[3] || '').trim() : head, lines: rows.slice(1) };
}
export function merge(prev, next) {
    if (!prev.length)
        return next.slice(-2000);
    if (!next.length)
        return prev;
    for (let k = Math.min(prev.length, next.length); k > 0; k--) {
        let ok = true;
        for (let i = 0; i < k; i++)
            if (prev[prev.length - k + i] !== next[i]) {
                ok = false;
                break;
            }
        if (ok)
            return prev.concat(next.slice(k)).slice(-2000);
    }
    const seen = new Set(prev.slice(-400));
    const add = next.filter(l => !seen.has(l));
    return add.length ? prev.concat(add).slice(-2000) : prev;
}
export const TAGS = ['->', '<-', '±', '|', '>>', '::', '!!'];
export function parseEvents(lines) {
    const events = [];
    const pendingTools = [];
    let lastTool = null;
    for (const raw of lines) {
        const m = raw.match(/^\+(\d+)s\s+(.*)$/);
        const t = m ? Number(m[1]) : null;
        const rest = m ? m[2] : raw;
        let tag = '', body = rest;
        for (const k of TAGS)
            if (rest.startsWith(k + ' ')) {
                tag = k;
                body = rest.slice(k.length + 1);
                break;
            }
        if (tag === '->') {
            const [name, ...d] = body.split(' · ');
            const tool = { kind: 'tool', t, endT: null, name, detail: d.join(' · '), out: [], diff: [], result: null };
            pendingTools.push(tool);
            lastTool = tool;
            events.push(tool);
        }
        else if (tag === '<-') {
            // Match the earliest pending tool with the same name (supports parallel tool calls);
            // fall back to the earliest pending tool if names differ.
            const rName = (body.split(/\s+/)[0] || '').trim();
            let idx = pendingTools.findIndex(x => x.name && x.name === rName);
            if (idx < 0 && pendingTools.length)
                idx = 0;
            let target;
            if (idx >= 0) {
                target = pendingTools.splice(idx, 1)[0];
            }
            else {
                target = { kind: 'tool', t, endT: t, name: rName, detail: '', out: [], diff: [], result: null };
                events.push(target);
            }
            target.result = body;
            target.endT = t;
            lastTool = target;
        }
        else if (tag === '±') {
            if (lastTool)
                lastTool.diff.push(body);
            else {
                events.push({ kind: 'diff', t, lines: [body] });
            }
        }
        else if (tag === '|') {
            if (lastTool)
                lastTool.out.push(body);
            else {
                events.push({ kind: 'out', t, lines: [body] });
            }
        }
        else if (tag === '>>') {
            if (events.length && events[events.length - 1].kind === 'text')
                events[events.length - 1].lines.push(body);
            else
                events.push({ kind: 'text', t, lines: [body] });
            lastTool = null;
        }
        else if (tag === '::') {
            events.push({ kind: 'meta', t, text: body });
            lastTool = null;
        }
        else if (tag === '!!') {
            events.push({ kind: 'warn', t, text: body });
            lastTool = null;
        }
        else if (body.trim()) {
            events.push({ kind: 'raw', t, text: body });
        }
    }
    return events;
}
export const PHASES = [
    [/finished/, 'done'], [/writing/, 'writing'], [/reason/i, 'reasoning'], [/running (\S+)/, 'tool'],
    [/waiting on runner/, 'stalled'], [/thinking/, 'thinking'],
];
export function phaseOf(status) {
    for (const [re, label] of PHASES) {
        const m = String(status || '').match(re);
        if (m)
            return label === 'tool' ? `tool ${m[1]}` : label;
    }
    return 'working';
}
export function signalBars(lines) {
    const secs = lines.map(l => { const m = l.match(/^\+(\d+)s/); return m ? Number(m[1]) : 0; });
    const span = Math.max(1, secs.length ? secs[secs.length - 1] : 1);
    const buckets = new Array(24).fill(0);
    secs.forEach(s => { buckets[Math.min(23, Math.floor((s / span) * 24))] += 1; });
    const max = Math.max(1, ...buckets);
    return buckets.map((n, i) => `<i class="${n ? 'on' : ''}${i >= 20 ? ' hot' : ''}" style="height:${3 + Math.round((n / max) * 9)}px"></i>`).join('');
}
const TEST_CMD_RE = /\b(test|pytest|unittest|cargo\s+test|make\s+test|make\s+verify|make\s+perf|make\s+docs|code-lint|md-lint|mr-lint|nmem-lint|vitest|jest|node\s+--test)\b/i;
export function summarizeActivity(events) {
    const fileMap = new Map();
    const checks = [];
    let stage = 'Working';
    let currentAction = '';
    for (const e of events || []) {
        if (e.kind === 'warn' && /no output|stalled/i.test(e.text || '')) {
            stage = 'Stalled';
            currentAction = e.text || 'stalled';
            continue;
        }
        if (e.kind === 'text' && e.lines && e.lines.length) {
            stage = 'Reporting';
            currentAction = 'writing response';
            continue;
        }
        if (e.kind !== 'tool')
            continue;
        const name = String(e.name || '').toLowerCase();
        const detail = String(e.detail || '').trim();
        currentAction = detail ? `${e.name || 'tool'} · ${detail.slice(0, 320)}` : (e.name || 'tool');
        if (name === 'write' || name === 'edit' || name === 'file_change' || (e.diff && e.diff.length)) {
            stage = 'Editing';
            const path = detail.split(/\s+/)[0] || '';
            if (path && !path.startsWith('-')) {
                const prev = fileMap.get(path) || { path, adds: 0, dels: 0 };
                for (const l of e.diff || []) {
                    if (l.startsWith('+'))
                        prev.adds++;
                    else if (l.startsWith('-'))
                        prev.dels++;
                }
                fileMap.set(path, prev);
            }
        }
        else if ((name === 'bash' || name === 'command_execution') && TEST_CMD_RE.test(detail)) {
            stage = 'Testing';
            const res = e.result || '';
            const ok = res ? !/failed|err|exit\s+[1-9]/i.test(res) : null;
            const dur = (res.match(/(\d+(?:\.\d+)?(?:ms|s))/) || [])[1] || '';
            checks.push({ cmd: detail.slice(0, 200), ok, dur });
        }
        else if (name === 'read' || name === 'grep' || name === 'glob' || name === 'search' || name.includes('mcp')) {
            stage = 'Exploring';
        }
        else {
            stage = 'Working';
        }
    }
    return {
        stage,
        currentAction,
        files: [...fileMap.values()].slice(0, 8),
        checks: checks.slice(-6),
    };
}
