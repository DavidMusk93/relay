export function parseReport(raw) {
    const s = String(raw ?? '').trim();
    if (!s.startsWith('{'))
        return null;
    try {
        const v = JSON.parse(s);
        if (v && typeof v === 'object' && typeof v.narrative === 'string')
            return v;
    }
    catch (e) { }
    return null;
}
export const isTimeout = (b) => {
    const r = parseReport(b);
    return r ? r.status === 'timeout' : false;
};
