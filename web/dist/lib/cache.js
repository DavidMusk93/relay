// Persistent browser-side cache (IndexedDB with safe in-memory fallback) for
// immutable Relay messages and fetched Markdown documents.
// Eliminates redundant re-fetching of historical threads/messages and docs
// across reloads and navigation.
const DB_NAME = 'relay-cache-v1';
const DB_VERSION = 2;
const STORE_MSGS = 'messages';
const STORE_DOCS = 'docs';
const STORE_TRACES = 'traces';
const MAX_CACHED_MSGS = 600;
const MAX_CACHED_TRACES = 120;
const MAX_TRACE_LINES = 4000;
export function isPriorityTraceLine(line) {
    if (!line)
        return false;
    if (line.startsWith('>> ') || line.startsWith('!! '))
        return true;
    if (line.startsWith('+')) {
        const sp = line.indexOf(' ');
        if (sp > 0) {
            const rest = line.slice(sp + 1);
            return rest.startsWith('>> ') || rest.startsWith('!! ');
        }
    }
    return false;
}
/**
 * Bound trace lines for IndexedDB storage while ALWAYS preserving 100% of
 * assistant text (`>>`) and warning (`!!`) lines in chronological order.
 */
export function compactTraceLines(lines, maxLines = MAX_TRACE_LINES) {
    if (!Array.isArray(lines) || lines.length <= maxLines)
        return [...(lines || [])];
    let excess = lines.length - maxLines;
    const out = [];
    for (const l of lines) {
        if (excess > 0 && !isPriorityTraceLine(l)) {
            excess--;
            continue;
        }
        out.push(l);
    }
    return out;
}
export function isCacheableMessage(m) {
    if (!m || !m.id)
        return false;
    if (m.kind === 'progress' || m.kind === 'control' || m.kind === 'shutdown')
        return false;
    if (m.body_cut)
        return false;
    return true;
}
/**
 * Merge freshly polled `/state` messages with locally cached historical messages.
 * Fresh server messages always win on `state`/`attempts`/`lease_until_ms`, while
 * a cached full body replaces a `body_cut` preview for the same id.
 *
 * Authoritative liveness invariant: `/state` ALWAYS includes every currently
 * `running` or `queued` message. Therefore any cached message absent from
 * `serverMsgs` with stale `state === 'running' | 'queued'` is reconciled to
 * `done` so completed tasks that rolled out of the `/state` window never appear
 * as ghost stuck tasks in the UI.
 */
export function mergeMessagesWithCache(serverMsgs, cachedMsgs) {
    const serverIds = new Set();
    for (const sm of (serverMsgs || [])) {
        const id = Number(sm && sm.id || 0);
        if (id)
            serverIds.add(id);
    }
    const byId = new Map();
    for (const [id, cm] of cachedMsgs.entries()) {
        if (!serverIds.has(id) && (cm.state === 'running' || cm.state === 'queued')) {
            byId.set(id, { ...cm, state: 'done', lease_until_ms: 0 });
        }
        else {
            byId.set(id, cm);
        }
    }
    for (const sm of (serverMsgs || [])) {
        const id = Number(sm.id || 0);
        if (!id)
            continue;
        const prev = byId.get(id);
        if (sm.body_cut && prev && !prev.body_cut && typeof prev.body === 'string' && prev.body.length > String(sm.body || '').length) {
            byId.set(id, { ...sm, body: prev.body, body_cut: false });
        }
        else {
            byId.set(id, sm);
        }
    }
    return [...byId.values()].sort((a, b) => Number(a.id || 0) - Number(b.id || 0));
}
/**
 * Merge an incremental `/state?since=` response into the previous state.
 * Every delta carries all queued/running messages; an earlier active message
 * absent from the delta has reached a terminal state and is marked done.
 */
export function mergeStateDelta(prev, delta) {
    const base = prev || {};
    const byId = new Map();
    for (const m of (base.messages || []))
        if (m && m.id)
            byId.set(Number(m.id), m);
    const activeSeen = new Set();
    for (const m of (delta && delta.messages) || []) {
        if (!m || !m.id)
            continue;
        byId.set(Number(m.id), m);
        if (m.state === 'queued' || m.state === 'running')
            activeSeen.add(Number(m.id));
    }
    for (const [id, m] of byId) {
        if ((m.state === 'queued' || m.state === 'running') && !activeSeen.has(id)) {
            byId.set(id, { ...m, state: 'done', lease_until_ms: 0 });
        }
    }
    let messages = [...byId.values()].sort((a, b) => Number(a.id) - Number(b.id));
    if (messages.length > 900)
        messages = messages.slice(-600);
    const merged = {
        ...base,
        ...delta,
        messages,
        agents: (delta && delta.agents) || base.agents || [],
        groups: (delta && delta.groups) || base.groups || [],
        live_progress: Array.isArray(delta && delta.live_progress)
            ? delta.live_progress
            : (base.live_progress || []),
    };
    delete merged.delta;
    return merged;
}
export class RelayBrowserCache {
    constructor() {
        this.dbPromise = null;
        this.msgMem = new Map();
        this.docMem = new Map();
        this.traceMem = new Map();
        this.dirtyMsgs = new Map();
        this.dirtyTraces = new Map();
        this.flushTimer = null;
        this.traceFlushTimer = null;
    }
    open() {
        if (this.dbPromise)
            return this.dbPromise;
        if (typeof indexedDB === 'undefined') {
            this.dbPromise = Promise.resolve(null);
            return this.dbPromise;
        }
        this.dbPromise = new Promise((resolve) => {
            try {
                const req = indexedDB.open(DB_NAME, DB_VERSION);
                req.onupgradeneeded = () => {
                    const db = req.result;
                    if (!db.objectStoreNames.contains(STORE_MSGS)) {
                        db.createObjectStore(STORE_MSGS, { keyPath: 'id' });
                    }
                    if (!db.objectStoreNames.contains(STORE_DOCS)) {
                        db.createObjectStore(STORE_DOCS, { keyPath: 'key' });
                    }
                    if (!db.objectStoreNames.contains(STORE_TRACES)) {
                        db.createObjectStore(STORE_TRACES, { keyPath: 'key' });
                    }
                };
                req.onsuccess = () => resolve(req.result);
                req.onerror = () => resolve(null);
            }
            catch {
                resolve(null);
            }
        });
        return this.dbPromise;
    }
    async hydrate() {
        const db = await this.open();
        if (!db)
            return { messages: [], docs: 0, traces: [] };
        const messages = await new Promise((resolve) => {
            try {
                const tx = db.transaction(STORE_MSGS, 'readonly');
                const req = tx.objectStore(STORE_MSGS).getAll();
                req.onsuccess = () => resolve(Array.isArray(req.result) ? req.result : []);
                req.onerror = () => resolve([]);
            }
            catch {
                resolve([]);
            }
        });
        const docs = await new Promise((resolve) => {
            try {
                const tx = db.transaction(STORE_DOCS, 'readonly');
                const req = tx.objectStore(STORE_DOCS).getAll();
                req.onsuccess = () => resolve(Array.isArray(req.result) ? req.result : []);
                req.onerror = () => resolve([]);
            }
            catch {
                resolve([]);
            }
        });
        const tracesRaw = await new Promise((resolve) => {
            try {
                if (!db.objectStoreNames.contains(STORE_TRACES)) {
                    resolve([]);
                    return;
                }
                const tx = db.transaction(STORE_TRACES, 'readonly');
                const req = tx.objectStore(STORE_TRACES).getAll();
                req.onsuccess = () => resolve(Array.isArray(req.result) ? req.result : []);
                req.onerror = () => resolve([]);
            }
            catch {
                resolve([]);
            }
        });
        messages.sort((a, b) => Number(a.id || 0) - Number(b.id || 0));
        const recent = messages.slice(-MAX_CACHED_MSGS);
        for (const m of recent) {
            if (isCacheableMessage(m))
                this.msgMem.set(Number(m.id), m);
        }
        for (const d of docs) {
            if (d && d.key && typeof d.content === 'string')
                this.docMem.set(d.key, d);
        }
        tracesRaw.sort((a, b) => Number(a.updatedAt || 0) - Number(b.updatedAt || 0));
        const recentTraces = tracesRaw.slice(-MAX_CACHED_TRACES);
        for (const t of recentTraces) {
            if (t && t.key && Array.isArray(t.lines))
                this.traceMem.set(t.key, t);
        }
        return { messages: recent, docs: docs.length, traces: recentTraces };
    }
    putMessages(msgs) {
        let added = 0;
        for (const m of (msgs || [])) {
            if (!isCacheableMessage(m))
                continue;
            const id = Number(m.id);
            const prev = this.msgMem.get(id);
            if (prev && prev.state === m.state && String(prev.body || '').length === String(m.body || '').length)
                continue;
            this.msgMem.set(id, m);
            this.dirtyMsgs.set(id, m);
            added++;
        }
        if (this.msgMem.size > MAX_CACHED_MSGS + 100) {
            const ids = [...this.msgMem.keys()].sort((a, b) => a - b);
            for (const drop of ids.slice(0, ids.length - MAX_CACHED_MSGS))
                this.msgMem.delete(drop);
        }
        if (added > 0 && !this.flushTimer) {
            this.flushTimer = setTimeout(() => {
                this.flushTimer = null;
                void this.flushMessages();
            }, 600);
        }
    }
    async flushMessages() {
        if (!this.dirtyMsgs.size)
            return;
        const batch = [...this.dirtyMsgs.values()];
        this.dirtyMsgs.clear();
        const db = await this.open();
        if (!db)
            return;
        try {
            const tx = db.transaction(STORE_MSGS, 'readwrite');
            const st = tx.objectStore(STORE_MSGS);
            for (const m of batch)
                st.put(m);
        }
        catch { }
    }
    getDoc(key) {
        return this.docMem.get(key);
    }
    putDoc(key, content, source) {
        const entry = { key, content, source, ts: Date.now() };
        this.docMem.set(key, entry);
        void this.open().then(db => {
            if (!db)
                return;
            try {
                const tx = db.transaction(STORE_DOCS, 'readwrite');
                tx.objectStore(STORE_DOCS).put(entry);
            }
            catch { }
        });
    }
    putTrace(key, tr) {
        if (!key || !tr || !Array.isArray(tr.lines) || !tr.lines.length)
            return;
        const lines = compactTraceLines(tr.lines, MAX_TRACE_LINES);
        const prev = this.traceMem.get(key);
        const secs = Number(tr.secs || 0);
        const status = String(tr.status || '');
        const lastId = Number(tr.lastId || 0);
        const closed = !!tr.closed;
        if (prev &&
            prev.lines.length === lines.length &&
            prev.lines[prev.lines.length - 1] === lines[lines.length - 1] &&
            prev.secs === secs &&
            prev.status === status &&
            prev.lastId === lastId &&
            prev.closed === closed) {
            return;
        }
        const entry = {
            key,
            agent: String(tr.agent || ''),
            taskId: Number(tr.taskId || 0),
            rootId: Number(tr.rootId || 0),
            lines: [...lines],
            status,
            secs,
            lastId,
            closed,
            updatedAt: Date.now(),
        };
        this.traceMem.set(key, entry);
        this.dirtyTraces.set(key, entry);
        if (this.traceMem.size > MAX_CACHED_TRACES + 20) {
            const sorted = [...this.traceMem.values()].sort((a, b) => a.updatedAt - b.updatedAt);
            for (const drop of sorted.slice(0, sorted.length - MAX_CACHED_TRACES)) {
                this.traceMem.delete(drop.key);
            }
        }
        if (!this.traceFlushTimer) {
            this.traceFlushTimer = setTimeout(() => {
                this.traceFlushTimer = null;
                void this.flushTraces();
            }, 700);
        }
    }
    async flushTraces() {
        if (!this.dirtyTraces.size)
            return;
        const batch = [...this.dirtyTraces.values()];
        this.dirtyTraces.clear();
        const db = await this.open();
        if (!db || !db.objectStoreNames.contains(STORE_TRACES))
            return;
        try {
            const tx = db.transaction(STORE_TRACES, 'readwrite');
            const st = tx.objectStore(STORE_TRACES);
            for (const t of batch)
                st.put(t);
        }
        catch { }
    }
    flushNow() {
        if (this.flushTimer) {
            clearTimeout(this.flushTimer);
            this.flushTimer = null;
        }
        if (this.traceFlushTimer) {
            clearTimeout(this.traceFlushTimer);
            this.traceFlushTimer = null;
        }
        void this.flushMessages();
        void this.flushTraces();
    }
}
