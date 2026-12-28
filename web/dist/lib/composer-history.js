// Pure composer input history: bind sent messages to the addressed target
// (agent or channel) and navigate them with ArrowUp/ArrowDown or the stepper.
// No DOM access so the browser shell and node tests share the same rules.
export const COMPOSER_HISTORY_LIMIT = 50;
export const LIVE_DRAFT_INDEX = -1;
/**
 * Bind history to the current addressing target: the sorted @agent set when
 * addressed directly, otherwise the active channel. In a bound session the
 * composer target is the bound agent, so every session with that agent shares
 * the same recallable history.
 */
export function composerHistoryKey(to, fallbackRoom = '') {
    const targets = Array.isArray(to)
        ? to.map((t) => String(t || '').trim()).filter(Boolean)
        : [];
    if (targets.length)
        return [...new Set(targets)].sort().join(',');
    const room = String(fallbackRoom || '').trim();
    return room || 'channel';
}
/** Append a sent message, deduplicating and bounding the per-target list. */
export function pushComposerHistory(map, key, text, limit = COMPOSER_HISTORY_LIMIT) {
    const clean = String(text ?? '').trim();
    if (!key || !clean)
        return map;
    const prev = Array.isArray(map[key]) ? map[key] : [];
    const next = prev.filter((entry) => entry !== clean);
    next.push(clean);
    while (next.length > Math.max(1, limit))
        next.shift();
    return { ...map, [key]: next };
}
/** Normalize whatever localStorage returned into a safe history map. */
export function normalizeComposerHistory(raw) {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw))
        return {};
    const out = {};
    for (const [key, value] of Object.entries(raw)) {
        if (!key || !Array.isArray(value))
            continue;
        const entries = value
            .map((entry) => String(entry ?? '').trim())
            .filter(Boolean)
            .slice(-COMPOSER_HISTORY_LIMIT);
        if (entries.length)
            out[key] = entries;
    }
    return out;
}
/**
 * Step through history. `up` remembers the live draft the first time it leaves
 * the input; `down` restores that draft after the newest entry.
 */
export function stepComposerHistory(entries, cursor, dir) {
    const list = Array.isArray(entries) ? entries : [];
    if (!list.length)
        return { cursor, value: null };
    const index = Number.isInteger(cursor.index) ? cursor.index : LIVE_DRAFT_INDEX;
    if (dir === 'up') {
        if (index === LIVE_DRAFT_INDEX) {
            const next = list.length - 1;
            return { cursor: { index: next, draft: cursor.draft }, value: list[next] };
        }
        if (index <= 0)
            return { cursor, value: list[0] };
        const next = index - 1;
        return { cursor: { index: next, draft: cursor.draft }, value: list[next] };
    }
    if (index === LIVE_DRAFT_INDEX)
        return { cursor, value: null };
    if (index >= list.length - 1) {
        return { cursor: { index: LIVE_DRAFT_INDEX, draft: '' }, value: cursor.draft };
    }
    const next = index + 1;
    return { cursor: { index: next, draft: cursor.draft }, value: list[next] };
}
