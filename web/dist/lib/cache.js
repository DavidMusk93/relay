// Persistent browser-side cache (IndexedDB with safe in-memory fallback) for
// immutable Relay messages and fetched Markdown documents.
// Eliminates redundant re-fetching of historical threads/messages and docs
// across reloads and navigation.
const DB_NAME = 'relay-cache-v1';
const DB_VERSION = 1;
const STORE_MSGS = 'messages';
const STORE_DOCS = 'docs';
const MAX_CACHED_MSGS = 600;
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
 */
export function mergeMessagesWithCache(serverMsgs, cachedMsgs) {
    const byId = new Map();
    for (const [id, cm] of cachedMsgs.entries()) {
        byId.set(id, cm);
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
export class RelayBrowserCache {
    constructor() {
        this.dbPromise = null;
        this.msgMem = new Map();
        this.docMem = new Map();
        this.dirtyMsgs = new Map();
        this.flushTimer = null;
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
            return { messages: [], docs: 0 };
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
        return { messages: recent, docs: docs.length };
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
}
