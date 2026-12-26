function extractJsonStringField(src, key) {
    const needle = `"${key}"`;
    let idx = src.indexOf(needle);
    while (idx >= 0) {
        let p = idx + needle.length;
        while (p < src.length && (src[p] === ' ' || src[p] === '\t' || src[p] === '\n' || src[p] === '\r'))
            p++;
        if (src[p] === ':') {
            p++;
            while (p < src.length && (src[p] === ' ' || src[p] === '\t' || src[p] === '\n' || src[p] === '\r'))
                p++;
            if (src[p] === '"') {
                let q = p + 1;
                while (q < src.length) {
                    const ch = src[q];
                    if (ch === '\\') {
                        q += 2;
                        continue;
                    }
                    if (ch === '"') {
                        try {
                            return JSON.parse(src.slice(p, q + 1));
                        }
                        catch {
                            return null;
                        }
                    }
                    q++;
                }
                // Unterminated string at truncation boundary: salvage prefix up to last safe char.
                let end = src.length;
                if (end > p + 1 && src[end - 1] === '\\')
                    end--;
                try {
                    return JSON.parse(src.slice(p, end) + '"');
                }
                catch {
                    return src.slice(p + 1, end);
                }
            }
        }
        idx = src.indexOf(needle, idx + needle.length);
    }
    return null;
}
function recoverTruncatedReport(s) {
    if (!/"v"\s*:\s*1\b/.test(s.slice(0, 64)))
        return null;
    const narrative = extractJsonStringField(s, 'narrative');
    if (narrative === null)
        return null;
    const status = extractJsonStringField(s, 'status') || 'ok';
    const chip = extractJsonStringField(s, 'chip') || '';
    return { v: 1, status, chip, narrative, trace: [], notes: [] };
}
export function unwrapNestedReportJson(raw) {
    let cur = String(raw ?? '');
    for (let depthIter = 0; depthIter < 3; depthIter++) {
        const trimmed = cur.trimStart();
        if (!trimmed.startsWith('{'))
            break;
        const headPreview = trimmed.slice(0, 128);
        if (!/"narrative"\s*:/.test(headPreview) && !(/"v"\s*:\s*1\b/.test(headPreview) && /"status"\s*:/.test(headPreview))) {
            break;
        }
        let depth = 0;
        let inStr = false;
        let esc = false;
        let end = -1;
        for (let i = 0; i < trimmed.length; i++) {
            const ch = trimmed[i];
            if (inStr) {
                if (esc) {
                    esc = false;
                    continue;
                }
                if (ch === '\\') {
                    esc = true;
                    continue;
                }
                if (ch === '"')
                    inStr = false;
                continue;
            }
            if (ch === '"')
                inStr = true;
            else if (ch === '{')
                depth++;
            else if (ch === '}') {
                depth--;
                if (depth === 0) {
                    end = i;
                    break;
                }
            }
        }
        if (end < 0) {
            const rec = recoverTruncatedReport(trimmed);
            if (rec && typeof rec.narrative === 'string') {
                cur = rec.narrative;
                continue;
            }
            break;
        }
        const head = trimmed.slice(0, end + 1);
        const tail = trimmed.slice(end + 1).trim();
        try {
            const obj = JSON.parse(head);
            if (obj && typeof obj === 'object' && typeof obj.narrative === 'string' && ('v' in obj || 'status' in obj)) {
                const inner = obj.narrative.trimEnd();
                cur = tail ? (inner ? `${inner}\n\n${tail}` : tail) : inner;
                continue;
            }
        }
        catch {
            const rec = recoverTruncatedReport(head);
            if (rec && typeof rec.narrative === 'string') {
                const inner = rec.narrative.trimEnd();
                cur = tail ? (inner ? `${inner}\n\n${tail}` : tail) : inner;
                continue;
            }
        }
        break;
    }
    return cur;
}
export function parseReport(raw) {
    const s = String(raw ?? '').trim();
    if (!s.startsWith('{'))
        return null;
    try {
        const v = JSON.parse(s);
        if (v && typeof v === 'object' && typeof v.narrative === 'string') {
            return { ...v, narrative: unwrapNestedReportJson(v.narrative) };
        }
    }
    catch (e) {
        const recovered = recoverTruncatedReport(s);
        if (recovered) {
            return { ...recovered, narrative: unwrapNestedReportJson(recovered.narrative || '') };
        }
    }
    return null;
}
export function reportParts(raw) {
    const r = parseReport(raw);
    if (r) {
        return {
            chip: r.chip || '',
            status: r.status || '',
            narrative: r.narrative || '',
            trace: Array.isArray(r.trace) ? r.trace : [],
            notes: Array.isArray(r.notes) ? r.notes : [],
            diff: (r.diff && Array.isArray(r.diff.files) && r.diff.files.length > 0) ? r.diff : null,
            docs: Array.isArray(r.docs)
                ? r.docs.filter((d) => !!d && typeof d.path === 'string' && typeof d.content === 'string')
                : [],
        };
    }
    let s = String(raw ?? '');
    const out = { chip: '', status: '', narrative: '', trace: [], notes: [], diff: null, docs: [] };
    const bracketed = s.match(/^\[([^\]\n]{3,120})\]\s*(?:\n|$)/);
    const parens = s.match(/^\(([^)\n]{3,200})\)\s*(?:\n|$)/);
    if (bracketed) {
        out.chip = bracketed[1];
        s = s.slice(bracketed[0].length);
    }
    else if (parens) {
        out.chip = parens[1];
        s = s.slice(parens[0].length);
    }
    const traceMark = '\n\n--- execution trace (last lines) ---\n';
    const ti = s.indexOf(traceMark);
    if (ti >= 0) {
        out.trace = s.slice(ti + traceMark.length).trim().split('\n').map(l => l.trimEnd()).filter(l => l.trim());
        s = s.slice(0, ti);
    }
    out.narrative = s.trim();
    return out;
}
export const isTimeout = (b) => {
    const r = parseReport(b);
    if (r)
        return r.status === 'timeout';
    return /^timed out/.test(reportParts(b).chip);
};
/** Parse agent file annotations from fenced ```relay-notes blocks in narrative. */
export function parseRelayNotes(narrative) {
    const map = new Map();
    const re = /```relay-notes\s*\n([\s\S]*?)```/gi;
    let m;
    while ((m = re.exec(String(narrative || '')))) {
        for (const raw of m[1].split('\n')) {
            const line = raw.trim().replace(/^[-*]\s*/, '');
            const idx = line.indexOf(':');
            if (idx <= 0)
                continue;
            const file = line.slice(0, idx).replace(/`/g, '').trim();
            const note = line.slice(idx + 1).trim();
            if (file && note)
                map.set(file, note);
        }
    }
    return map;
}
/** Suggest the best repo-specialist reviewer agent for a changed file list. */
export function suggestReviewer(paths, author = '') {
    const joined = paths.join(' ').toLowerCase();
    const rules = [
        [/stream_engine|velox_stream|ingest|compaction|flush/, 'se'],
        [/fringedb|\bwal\b|sidecar|parquet|reopen|metadata/, 'fd'],
        [/\bvelox\b|arrow|operators|expression/, 'velox'],
        [/gateway|tiview|cube|gw-pulse|auth/, 'gw'],
        [/\be2e\b|baton|cmake-foundation|cdn-hourly/, 'e2e'],
        [/flowkit|harness|lint|skills|agents\.md/, 'flowkit'],
    ];
    for (const [re, ag] of rules) {
        if (re.test(joined) && ag !== author)
            return ag;
    }
    return author !== 'flowkit' ? 'flowkit' : 'se';
}
/** Split a unified diff patch into per-file sections keyed by target path. */
export function splitPatchByFile(patch) {
    const out = new Map();
    if (!patch)
        return out;
    const parts = patch.split(/^diff --git /m);
    for (const raw of parts) {
        if (!raw.trim())
            continue;
        const chunk = 'diff --git ' + raw;
        const first = raw.split('\n')[0] || '';
        const m = first.match(/\bb\/([^\s]+)/);
        const path = m ? m[1] : '';
        if (path)
            out.set(path, chunk);
    }
    return out;
}
