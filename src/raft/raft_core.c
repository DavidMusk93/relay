/* raft core: deterministic consensus state machine + binary wire codec.
 *
 * No OS calls here: time is passed in, all I/O and persistence go through
 * raft_ops callbacks. This is what makes DST (deterministic simulation
 * testing) possible with the exact production algorithm.
 */
#include "raft.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>

#define RFT_MAGIC 0x31544652u /* "RFT1" little-endian */
#define META_MAGIC 0x31464D52u /* "RMF1" */
#define MAX_FRAME (256u * 1024u * 1024u)
#define MAX_LOG_ENTRIES (2000000)

enum frame_type {
    FR_PREVOTE_REQ = 1, FR_PREVOTE_RESP = 2,
    FR_VOTE_REQ = 3, FR_VOTE_RESP = 4,
    FR_APPEND_REQ = 5, FR_APPEND_RESP = 6,
    FR_SNAP_REQ = 7, FR_SNAP_RESP = 8
};

enum peer_inflight { PI_IDLE = 0, PI_PREVOTE, PI_VOTE, PI_APPEND, PI_SNAP };

typedef struct {
    long long term;
    uint8_t *data;
    uint32_t len;
} entry_t;

typedef struct {
    int inflight;
    uint64_t sent_ms;
    long long next_index;
    long long match_index;
    uint64_t last_ack_ms;
    int read_acked;
} peer_t;

struct raft {
    int self_id, self_idx, n_nodes;
    struct { int id; char *raft_addr; char *http_addr; } nodes[64];
    raft_ops ops;
    raft_config cfg;
    raft_role role;
    long long term;
    int voted_for;
    int leader_id;

    entry_t *log;
    long long log_start, log_len, log_cap;
    long long snap_index, snap_term;
    uint8_t *snap_data;
    size_t snap_len;
    long long commit_index, last_applied;

    peer_t peers[64];
    uint64_t rng;
    int initialized;
    uint64_t start_ms, last_leader_ms;
    uint64_t election_deadline, heartbeat_due, leader_since;
    int prevote_running;
    long long prevote_term;
    int prevote_votes;
    uint64_t prevote_deadline;
    int votes_got;

    int read_pending, read_quorum;
    int read_acks;
    long long read_target;
    uint64_t read_started;

    void (*apply_hook)(void *arg, long long idx);
    void *apply_hook_arg;
};

/* ---------------- helpers ---------------- */
static int is_verbose(raft *r) { return r->cfg.verbose || getenv("RAFT_VERBOSE") != NULL; }
static void rlog(raft *r, const char *fmt, ...) {
    if (!is_verbose(r)) return;
    va_list ap; va_start(ap, fmt);
    fprintf(stderr, "[raft:%d] ", r->self_id); vfprintf(stderr, fmt, ap); fprintf(stderr, "\n");
    va_end(ap);
}
const char *raft_role_name(int role) {
    switch (role) { case RAFT_LEADER: return "leader"; case RAFT_CANDIDATE: return "candidate"; default: return "follower"; }
}
static uint64_t rnd_next(raft *r) {
    uint64_t x = r->rng ? r->rng : 0x9e3779b97f4a7c15ULL;
    x ^= x << 13; x ^= x >> 7; x ^= x << 17;
    r->rng = x;
    return x;
}
static long long election_timeout(raft *r) {
    long long span = r->cfg.election_max_ms - r->cfg.election_min_ms + 1;
    if (span < 1) span = 1;
    return r->cfg.election_min_ms + (long long)(rnd_next(r) % (uint64_t)span);
}
static long long last_index(raft *r) { return r->log_start + r->log_len - 1; }
static long long term_at(raft *r, long long idx) {
    if (idx == 0) return 0;
    if (idx == r->snap_index) return r->snap_term;
    if (idx < r->log_start || idx > last_index(r)) return -1;
    return r->log[idx - r->log_start].term;
}
static int peer_index_of(raft *r, int id) {
    for (int i = 0; i < r->n_nodes; i++) if (r->nodes[i].id == id) return i;
    return -1;
}
static int node_id_at(raft *r, int peer_idx) { return r->nodes[peer_idx].id; }
static void log_key(long long idx, char key[32]) { snprintf(key, 32, "log/%010lld", idx); }

static void reset_election_deadline(raft *r, uint64_t now) {
    r->election_deadline = now + (uint64_t)election_timeout(r);
}

/* ---------------- binary codec ---------------- */
static void sb_u8(sb *b, uint8_t v) { sb_putc(b, (char)v); }
static void sb_u32(sb *b, uint32_t v) {
    unsigned char x[4] = { (unsigned char)v, (unsigned char)(v >> 8), (unsigned char)(v >> 16), (unsigned char)(v >> 24) };
    sb_putn(b, (const char *)x, 4);
}
static void sb_u64(sb *b, uint64_t v) {
    unsigned char x[8];
    for (int i = 0; i < 8; i++) x[i] = (unsigned char)(v >> (8 * i));
    sb_putn(b, (const char *)x, 8);
}
typedef struct { const uint8_t *p; size_t len, off; } rdr;
static int rd_u8(rdr *d, uint8_t *v) {
    if (d->off + 1 > d->len) return -1;
    *v = d->p[d->off++]; return 0;
}
static int rd_u32(rdr *d, uint32_t *v) {
    if (d->off + 4 > d->len) return -1;
    uint32_t x = 0;
    for (int i = 0; i < 4; i++) x |= (uint32_t)d->p[d->off + i] << (8 * i);
    d->off += 4; *v = x; return 0;
}
static int rd_u64(rdr *d, uint64_t *v) {
    if (d->off + 8 > d->len) return -1;
    uint64_t x = 0;
    for (int i = 0; i < 8; i++) x |= (uint64_t)d->p[d->off + i] << (8 * i);
    d->off += 8; *v = x; return 0;
}

static void frame_header(sb *b, uint8_t type, uint64_t term, int from) {
    sb_u32(b, RFT_MAGIC);
    sb_u8(b, type); sb_u8(b, 0); sb_u8(b, 0); sb_u8(b, 0);
    sb_u64(b, term);
    sb_u32(b, (uint32_t)from);
}
typedef struct { uint8_t type; uint64_t term; uint32_t from; rdr body; } frame_hdr;
static int parse_header(const uint8_t *m, size_t len, frame_hdr *h) {
    rdr d = { m, len, 0 };
    uint32_t magic = 0;
    if (len < 20) return -1;
    if (rd_u32(&d, &magic) || magic != RFT_MAGIC) return -1;
    if (rd_u8(&d, &h->type)) return -1;
    uint8_t skip[3];
    if (rd_u8(&d, &skip[0]) || rd_u8(&d, &skip[1]) || rd_u8(&d, &skip[2])) return -1;
    if (rd_u64(&d, &h->term)) return -1;
    if (rd_u32(&d, &h->from)) return -1;
    h->body = d;
    return 0;
}

/* ---------------- persistence ---------------- */
static int persist_meta(raft *r) {
    unsigned char meta[44];
    uint32_t m = META_MAGIC;
    for (int i = 0; i < 4; i++) meta[i] = (unsigned char)(m >> (8 * i));
    uint64_t vals[5] = { (uint64_t)r->term, (uint64_t)(uint32_t)r->voted_for, (uint64_t)r->commit_index,
                         (uint64_t)r->snap_index, (uint64_t)r->snap_term };
    for (int v = 0; v < 5; v++)
        for (int i = 0; i < 8; i++) meta[4 + v * 8 + i] = (unsigned char)(vals[v] >> (8 * i));
    return r->ops.store_put(r->ops.ctx, "meta", meta, sizeof(meta));
}
static int load_meta(raft *r) {
    void *raw = NULL; size_t len = 0;
    int rc = r->ops.store_get(r->ops.ctx, "meta", &raw, &len);
    if (rc == 0) return 0;
    if (rc < 0) return -1;
    if (len != 44) { free(raw); return -1; }
    rdr d = { raw, len, 0 };
    uint32_t magic = 0; uint64_t v = 0;
    if (rd_u32(&d, &magic) || magic != META_MAGIC) { free(raw); return -1; }
    if (rd_u64(&d, &v)) { free(raw); return -1; } r->term = (long long)v;
    if (rd_u64(&d, &v)) { free(raw); return -1; } r->voted_for = (int)(uint32_t)v;
    if (rd_u64(&d, &v)) { free(raw); return -1; } r->commit_index = (long long)v;
    if (rd_u64(&d, &v)) { free(raw); return -1; } r->snap_index = (long long)v;
    if (rd_u64(&d, &v)) { free(raw); return -1; } r->snap_term = (long long)v;
    free(raw);
    return 0;
}
static int log_append_mem(raft *r, long long idx, long long term, const uint8_t *data, uint32_t len) {
    if (r->log_len == r->log_cap) {
        r->log_cap = r->log_cap ? r->log_cap * 2 : 64;
        r->log = xrealloc(r->log, sizeof(entry_t) * (size_t)r->log_cap);
    }
    if (r->log_len == 0) r->log_start = idx;
    entry_t *e = &r->log[r->log_len++];
    e->term = term;
    e->data = xmalloc((size_t)len + 1);
    if (len) memcpy(e->data, data, len);
    e->data[len] = 0;
    e->len = len;
    return 0;
}
/* Persist + append. Returns new index or negative on store error. */
static long long log_append(raft *r, long long term, const void *data, uint32_t len) {
    long long idx = last_index(r) + 1;
    sb b; sb_init(&b);
    sb_u64(&b, (uint64_t)term);
    sb_u32(&b, len);
    if (len) sb_putn(&b, data, len);
    char key[32]; log_key(idx, key);
    int rc = r->ops.store_put(r->ops.ctx, key, b.s, b.len);
    sb_free(&b);
    if (rc != 0) return -2;
    log_append_mem(r, idx, term, data, len);
    return idx;
}
static void log_truncate_from(raft *r, long long idx) {
    if (idx <= r->log_start) {
        for (long long i = 0; i < r->log_len; i++) {
            char key[32]; log_key(r->log_start + i, key);
            r->ops.store_del(r->ops.ctx, key);
            free(r->log[i].data);
        }
        r->log_len = 0;
        return;
    }
    long long last = last_index(r);
    if (idx > last) return;
    for (long long i = idx; i <= last; i++) {
        char key[32]; log_key(i, key);
        r->ops.store_del(r->ops.ctx, key);
    }
    long long keep = idx - r->log_start;
    for (long long i = keep; i < r->log_len; i++) free(r->log[i].data);
    r->log_len = keep;
}

static int save_snapshot_blob(raft *r, long long sidx, long long sterm, const void *blob, size_t blen) {
    sb b; sb_init(&b);
    sb_u64(&b, (uint64_t)sidx); sb_u64(&b, (uint64_t)sterm);
    if (blen) sb_putn(&b, blob, blen);
    int rc = r->ops.store_put(r->ops.ctx, "snap", b.s, b.len);
    sb_free(&b);
    if (rc != 0) return -1;
    free(r->snap_data);
    r->snap_data = xmalloc(blen ? blen : 1);
    if (blen) memcpy(r->snap_data, blob, blen);
    r->snap_len = blen;
    r->snap_index = sidx;
    r->snap_term = sterm;
    return 0;
}

/* ---------------- apply + compaction ---------------- */
static void maybe_compact(raft *r) {
    if (r->cfg.snapshot_entries <= 0) return;
    if (r->last_applied - r->snap_index < r->cfg.snapshot_entries) return;
    long long sidx = r->last_applied;
    long long sterm = term_at(r, sidx);
    if (sterm < 0 || !r->ops.snapshot) return;
    void *blob = NULL; size_t blen = 0;
    if (r->ops.snapshot(r->ops.ctx, &blob, &blen) != 0) { free(blob); return; }
    if (save_snapshot_blob(r, sidx, sterm, blob, blen) != 0) { free(blob); return; }
    free(blob);
    /* compact in-memory + stored log up to sidx */
    long long drop = sidx - r->log_start + 1;
    if (drop > r->log_len) drop = r->log_len;
    for (long long i = 0; i < drop; i++) {
        char key[32]; log_key(r->log_start + i, key);
        r->ops.store_del(r->ops.ctx, key);
        free(r->log[i].data);
    }
    if (drop > 0) {
        memmove(r->log, r->log + drop, sizeof(entry_t) * (size_t)(r->log_len - drop));
        r->log_len -= drop;
        r->log_start = sidx + 1;
    }
    persist_meta(r);
    rlog(r, "compacted log at %lld", sidx);
}

static void apply_committed(raft *r) {
    int applied_any = 0;
    while (r->last_applied < r->commit_index) {
        long long idx = r->last_applied + 1;
        if (idx < r->log_start || idx > last_index(r)) break;
        entry_t *e = &r->log[idx - r->log_start];
        r->last_applied = idx;
        r->ops.apply(r->ops.ctx, idx, e->term, e->data, e->len);
        if (r->apply_hook) r->apply_hook(r->apply_hook_arg, idx);
        applied_any = 1;
    }
    if (applied_any) maybe_compact(r);
}

/* ---------------- role transitions ---------------- */
static void reset_peer_inflight(raft *r) {
    for (int i = 0; i < r->n_nodes; i++) r->peers[i].inflight = PI_IDLE;
}
static void clear_read(raft *r) { r->read_pending = 0; r->read_quorum = 0; }
static void become_follower(raft *r, long long new_term, uint64_t now, int persist) {
    int changed = 0;
    if (new_term > r->term) { r->term = new_term; r->voted_for = 0; changed = 1; }
    if (r->role != RAFT_FOLLOWER) changed = 1;
    r->role = RAFT_FOLLOWER;
    r->leader_id = -1;
    r->prevote_running = 0;
    clear_read(r);
    reset_peer_inflight(r);
    reset_election_deadline(r, now);
    if (persist && changed) persist_meta(r);
    if (changed) rlog(r, "follower term=%lld", r->term);
}

static void advance_commit(raft *r) {
    long long last = last_index(r);
    for (long long n = last; n > r->commit_index; n--) {
        if (term_at(r, n) != r->term) continue;
        int cnt = 1;
        for (int i = 0; i < r->n_nodes; i++) {
            if (i == r->self_idx) continue;
            if (r->peers[i].match_index >= n) cnt++;
        }
        if (cnt * 2 > r->n_nodes) {
            r->commit_index = n;
            persist_meta(r);
            apply_committed(r);
            rlog(r, "commit=%lld", n);
            break;
        }
    }
}

static void do_send(raft *r, int peer_idx, sb *frame) {
    r->ops.send(r->ops.ctx, node_id_at(r, peer_idx), frame->s, frame->len);
}

static void send_append(raft *r, int pi, uint64_t now, int probe_only) {
    peer_t *p = &r->peers[pi];
    long long ni = p->next_index;
    if (ni < 1) ni = 1;
    if (ni <= r->snap_index) {
        /* send snapshot */
        if (!r->snap_data && r->snap_len == 0 && r->snap_index > 0) {
            /* no in-memory snapshot: trigger by leaving peer idle and retrying later */
            p->sent_ms = now;
            p->inflight = PI_IDLE;
            return;
        }
        sb f; sb_init(&f);
        frame_header(&f, FR_SNAP_REQ, (uint64_t)r->term, r->self_id);
        sb_u64(&f, (uint64_t)r->snap_index);
        sb_u64(&f, (uint64_t)r->snap_term);
        sb_u32(&f, (uint32_t)r->snap_len);
        if (r->snap_len) sb_putn(&f, (const char *)r->snap_data, r->snap_len);
        p->inflight = PI_SNAP; p->sent_ms = now;
        do_send(r, pi, &f);
        sb_free(&f);
        return;
    }
    long long prev = ni - 1;
    if (prev > last_index(r)) prev = last_index(r);
    long long prev_term = prev > 0 ? term_at(r, prev) : 0;
    sb f; sb_init(&f);
    frame_header(&f, FR_APPEND_REQ, (uint64_t)r->term, r->self_id);
    sb_u64(&f, (uint64_t)r->commit_index);
    sb_u64(&f, (uint64_t)prev);
    sb_u64(&f, (uint64_t)prev_term);
    long long last = last_index(r);
    long long from = prev + 1;
    uint32_t n = 0;
    if (!probe_only && from <= last) {
        long long cnt = last - from + 1;
        if (cnt > 128) cnt = 128;
        n = (uint32_t)cnt;
    }
    sb_u32(&f, n);
    for (uint32_t i = 0; i < n; i++) {
        entry_t *e = &r->log[from + i - r->log_start];
        sb_u64(&f, (uint64_t)(from + i));
        sb_u64(&f, (uint64_t)e->term);
        sb_u32(&f, e->len);
        if (e->len) sb_putn(&f, (const char *)e->data, e->len);
    }
    p->inflight = PI_APPEND; p->sent_ms = now;
    rlog(r, "send append to=%d prev=%lld n=%u commit=%lld", node_id_at(r, pi), prev, n, r->commit_index);
    do_send(r, pi, &f);
    sb_free(&f);
}

static void become_leader(raft *r, uint64_t now) {
    r->role = RAFT_LEADER;
    r->leader_id = r->self_id;
    r->prevote_running = 0;
    r->leader_since = now;
    r->heartbeat_due = now;
    long long ni = last_index(r) + 1;
    for (int i = 0; i < r->n_nodes; i++) {
        r->peers[i].next_index = ni;
        r->peers[i].match_index = 0;
        r->peers[i].last_ack_ms = now;
        r->peers[i].inflight = PI_IDLE;
        r->peers[i].read_acked = 0;
    }
    clear_read(r);
    const char *noop = "{\"op\":\"noop\"}";
    log_append(r, r->term, noop, (uint32_t)strlen(noop));
    if (r->n_nodes == 1) advance_commit(r);
    rlog(r, "become LEADER term=%lld", r->term);
}

static void start_election(raft *r, uint64_t now) {
    r->role = RAFT_CANDIDATE;
    r->term++;
    r->voted_for = r->self_id;
    r->leader_id = -1;
    r->votes_got = 1;
    r->prevote_running = 0;
    clear_read(r);
    reset_peer_inflight(r);
    reset_election_deadline(r, now);
    persist_meta(r);
    rlog(r, "start election term=%lld", r->term);
    long long lidx = last_index(r);
    long long lterm = term_at(r, lidx);
    if (lterm < 0) lterm = 0;
    for (int i = 0; i < r->n_nodes; i++) {
        if (i == r->self_idx) continue;
        sb f; sb_init(&f);
        frame_header(&f, FR_VOTE_REQ, (uint64_t)r->term, r->self_id);
        sb_u64(&f, (uint64_t)lidx);
        sb_u64(&f, (uint64_t)lterm);
        r->peers[i].inflight = PI_VOTE;
        r->peers[i].sent_ms = now;
        do_send(r, i, &f);
        sb_free(&f);
    }
    if (r->n_nodes == 1) become_leader(r, now);
}

static void start_prevote(raft *r, uint64_t now) {
    long long lidx = last_index(r);
    long long lterm = term_at(r, lidx);
    if (lterm < 0) lterm = 0;
    r->prevote_running = 1;
    r->prevote_term = r->term + 1;
    r->prevote_votes = 1;
    r->prevote_deadline = now + (uint64_t)r->cfg.rpc_timeout_ms * 2;
    reset_election_deadline(r, now);
    rlog(r, "start prevote for term=%lld", r->prevote_term);
    for (int i = 0; i < r->n_nodes; i++) {
        if (i == r->self_idx) continue;
        if (r->peers[i].inflight != PI_IDLE) continue;
        sb f; sb_init(&f);
        frame_header(&f, FR_PREVOTE_REQ, (uint64_t)r->prevote_term, r->self_id);
        sb_u64(&f, (uint64_t)lidx);
        sb_u64(&f, (uint64_t)lterm);
        r->peers[i].inflight = PI_PREVOTE;
        r->peers[i].sent_ms = now;
        do_send(r, i, &f);
        sb_free(&f);
    }
    if (r->n_nodes == 1) start_election(r, now);
}

/* ---------------- incoming handlers ---------------- */
static void reply_pre_vote(raft *r, int pi, uint64_t term, int granted, uint64_t now) {
    sb f; sb_init(&f);
    frame_header(&f, FR_PREVOTE_RESP, term, r->self_id);
    sb_u8(&f, (uint8_t)(granted ? 1 : 0));
    do_send(r, pi, &f);
    sb_free(&f);
    (void)now;
}
static void reply_vote(raft *r, int pi, uint64_t term, int granted) {
    sb f; sb_init(&f);
    frame_header(&f, FR_VOTE_RESP, term, r->self_id);
    sb_u8(&f, (uint8_t)(granted ? 1 : 0));
    do_send(r, pi, &f);
    sb_free(&f);
}
static void reply_append(raft *r, int pi, int success, long long match, long long conflict) {
    sb f; sb_init(&f);
    frame_header(&f, FR_APPEND_RESP, (uint64_t)r->term, r->self_id);
    sb_u8(&f, (uint8_t)(success ? 1 : 0));
    sb_u64(&f, (uint64_t)match);
    sb_u64(&f, (uint64_t)conflict);
    do_send(r, pi, &f);
    sb_free(&f);
}
static void reply_snap(raft *r, int pi, int success, long long match) {
    sb f; sb_init(&f);
    frame_header(&f, FR_SNAP_RESP, (uint64_t)r->term, r->self_id);
    sb_u8(&f, (uint8_t)(success ? 1 : 0));
    sb_u64(&f, (uint64_t)match);
    do_send(r, pi, &f);
    sb_free(&f);
}

static int log_up_to_date(raft *r, long long lidx, long long lterm) {
    long long my_li = last_index(r);
    long long my_lt = term_at(r, my_li);
    if (my_li == 0) my_lt = 0;
    if (lterm != my_lt) return lterm > my_lt;
    return lidx >= my_li;
}

static void handle_pre_vote_req(raft *r, int pi, frame_hdr *h, uint64_t now) {
    uint64_t lidx = 0, lterm = 0;
    if (rd_u64(&h->body, &lidx) || rd_u64(&h->body, &lterm)) return;
    int granted = 0;
    int no_recent_leader = (r->role != RAFT_LEADER) &&
                           ((now - r->last_leader_ms) >= (uint64_t)r->cfg.election_min_ms || r->leader_id < 0);
    if (h->term > (uint64_t)r->term && no_recent_leader && log_up_to_date(r, (long long)lidx, (long long)lterm))
        granted = 1;
    reply_pre_vote(r, pi, (uint64_t)r->term, granted, now);
}
static void handle_vote_req(raft *r, int pi, frame_hdr *h, uint64_t now) {
    uint64_t lidx = 0, lterm = 0;
    if (rd_u64(&h->body, &lidx) || rd_u64(&h->body, &lterm)) return;
    if (h->term > (uint64_t)r->term) become_follower(r, (long long)h->term, now, 1);
    int granted = 0;
    if (h->term == (uint64_t)r->term) {
        int cand = (int)h->from;
        if ((r->voted_for == 0 || r->voted_for == cand) && log_up_to_date(r, (long long)lidx, (long long)lterm)) {
            granted = 1;
            if (r->voted_for != cand) { r->voted_for = cand; persist_meta(r); }
            reset_election_deadline(r, now);
        }
    }
    reply_vote(r, pi, (uint64_t)r->term, granted);
}

static void handle_append_req(raft *r, int pi, frame_hdr *h, uint64_t now) {
    uint64_t lc = 0, pidx = 0, pterm = 0;
    uint32_t n = 0;
    if (rd_u64(&h->body, &lc) || rd_u64(&h->body, &pidx) || rd_u64(&h->body, &pterm) || rd_u32(&h->body, &n)) return;
    if (h->term < (uint64_t)r->term) { reply_append(r, pi, 0, 0, last_index(r) + 1); return; }
    if (h->term > (uint64_t)r->term) become_follower(r, (long long)h->term, now, 1);
    else if (r->role != RAFT_FOLLOWER || r->prevote_running) {
        r->role = RAFT_FOLLOWER;
        r->prevote_running = 0;
        clear_read(r);
        reset_peer_inflight(r);
        persist_meta(r);
    }
    r->leader_id = (int)h->from;
    r->last_leader_ms = now;
    reset_election_deadline(r, now);

    long long li = last_index(r);
    if (pidx > 0) {
        if ((long long)pidx > li) { reply_append(r, pi, 0, 0, li + 1); return; }
        if (pidx < (uint64_t)r->snap_index) { reply_append(r, pi, 0, 0, r->snap_index + 1); return; }
        long long t = term_at(r, (long long)pidx);
        if (t != (long long)pterm) {
            long long ci = (long long)pidx;
            while (ci > r->log_start && term_at(r, ci - 1) == t) ci--;
            reply_append(r, pi, 0, 0, ci);
            return;
        }
    }
    for (uint32_t i = 0; i < n; i++) {
        uint64_t eidx = 0, eterm = 0; uint32_t elen = 0;
        if (rd_u64(&h->body, &eidx) || rd_u64(&h->body, &eterm) || rd_u32(&h->body, &elen)) { reply_append(r, pi, 0, 0, li + 1); return; }
        if (h->body.off + elen > h->body.len) { reply_append(r, pi, 0, 0, li + 1); return; }
        const uint8_t *edata = h->body.p + h->body.off;
        h->body.off += elen;
        if (eidx <= (uint64_t)r->snap_index) continue;
        if (eidx <= (uint64_t)last_index(r)) {
            if (term_at(r, (long long)eidx) == (long long)eterm) continue;
            log_truncate_from(r, (long long)eidx);
        }
        if (eidx != (uint64_t)(last_index(r) + 1)) { reply_append(r, pi, 0, 0, last_index(r) + 1); return; }
        if (log_append(r, (long long)eterm, edata, elen) < 0) { reply_append(r, pi, 0, 0, last_index(r) + 1); return; }
    }
    long long last = last_index(r);
    rlog(r, "append req from=%u prev=%llu n=%u lc=%llu ok last=%lld", h->from, (unsigned long long)pidx, n, (unsigned long long)lc, last);
    if ((long long)lc > r->commit_index) {
        long long newc = (long long)lc < last ? (long long)lc : last;
        if (newc > r->commit_index) {
            r->commit_index = newc;
            persist_meta(r);
            apply_committed(r);
        }
    }
    reply_append(r, pi, 1, last_index(r), 0);
}

static void handle_snap_req(raft *r, int pi, frame_hdr *h, uint64_t now) {
    uint64_t sidx = 0, sterm = 0; uint32_t blen = 0;
    if (rd_u64(&h->body, &sidx) || rd_u64(&h->body, &sterm) || rd_u32(&h->body, &blen)) return;
    if (h->body.off + blen > h->body.len) { reply_snap(r, pi, 0, 0); return; }
    if (h->term < (uint64_t)r->term) { reply_snap(r, pi, 0, last_index(r)); return; }
    if (h->term > (uint64_t)r->term) become_follower(r, (long long)h->term, now, 1);
    else if (r->role != RAFT_FOLLOWER || r->prevote_running) { r->role = RAFT_FOLLOWER; r->prevote_running = 0; clear_read(r); reset_peer_inflight(r); }
    r->leader_id = (int)h->from;
    r->last_leader_ms = now;
    reset_election_deadline(r, now);
    if ((long long)sidx <= r->snap_index) { reply_snap(r, pi, 1, last_index(r)); return; }
    const uint8_t *blob = h->body.p + h->body.off;
    if (!r->ops.restore || r->ops.restore(r->ops.ctx, blob, blen) != 0) { reply_snap(r, pi, 0, last_index(r)); return; }
    if (save_snapshot_blob(r, (long long)sidx, (long long)sterm, blob, blen) != 0) { reply_snap(r, pi, 0, last_index(r)); return; }
    /* drop old log */
    for (long long i = 0; i < r->log_len; i++) {
        char key[32]; log_key(r->log_start + i, key);
        r->ops.store_del(r->ops.ctx, key);
        free(r->log[i].data);
    }
    r->log_len = 0;
    r->log_start = (long long)sidx + 1;
    if (r->commit_index < (long long)sidx) r->commit_index = (long long)sidx;
    r->last_applied = (long long)sidx;
    persist_meta(r);
    rlog(r, "installed snapshot at %lld", r->snap_index);
    reply_snap(r, pi, 1, r->snap_index);
}

static void handle_pre_vote_resp(raft *r, int pi, frame_hdr *h, uint64_t now) {
    uint8_t granted = 0;
    if (rd_u8(&h->body, &granted)) return;
    peer_t *p = &r->peers[pi];
    if (p->inflight == PI_PREVOTE) p->inflight = PI_IDLE;
    if (!r->prevote_running || r->role == RAFT_LEADER) return;
    if (granted) {
        r->prevote_votes++;
        if (r->prevote_votes * 2 > r->n_nodes) start_election(r, now);
    }
}
static void handle_vote_resp(raft *r, int pi, frame_hdr *h, uint64_t now) {
    uint8_t granted = 0;
    if (rd_u8(&h->body, &granted)) return;
    peer_t *p = &r->peers[pi];
    if (p->inflight == PI_VOTE) p->inflight = PI_IDLE;
    if (h->term > (uint64_t)r->term) { become_follower(r, (long long)h->term, now, 1); return; }
    if (r->role != RAFT_CANDIDATE || h->term != (uint64_t)r->term) return;
    if (granted) {
        r->votes_got++;
        if (r->votes_got * 2 > r->n_nodes) become_leader(r, now);
    }
}
static void handle_append_resp(raft *r, int pi, frame_hdr *h, uint64_t now) {
    uint8_t success = 0; uint64_t match = 0, conflict = 0;
    if (rd_u8(&h->body, &success) || rd_u64(&h->body, &match) || rd_u64(&h->body, &conflict)) return;
    peer_t *p = &r->peers[pi];
    if (p->inflight == PI_APPEND) p->inflight = PI_IDLE;
    if (h->term > (uint64_t)r->term) { become_follower(r, (long long)h->term, now, 1); return; }
    if (r->role != RAFT_LEADER || h->term != (uint64_t)r->term) return;
    p->last_ack_ms = now;
    rlog(r, "append resp from=%u success=%d match=%llu conflict=%llu", h->from, success, (unsigned long long)match, (unsigned long long)conflict);
    if (success) {
        if ((long long)match > p->match_index) p->match_index = (long long)match;
        if (p->match_index > last_index(r)) p->match_index = last_index(r);
        p->next_index = p->match_index + 1;
        if (r->read_pending && !r->read_quorum && !p->read_acked) {
            p->read_acked = 1;
            r->read_acks++;
            if (r->read_acks * 2 > r->n_nodes) r->read_quorum = 1;
        }
        advance_commit(r);
    } else {
        long long nn = p->next_index - 1;
        if (conflict > 0 && (long long)conflict < nn) nn = (long long)conflict;
        if (nn < 1) nn = 1;
        p->next_index = nn;
        r->heartbeat_due = now; /* retry quickly */
    }
}
static void handle_snap_resp(raft *r, int pi, frame_hdr *h, uint64_t now) {
    uint8_t success = 0; uint64_t match = 0;
    if (rd_u8(&h->body, &success) || rd_u64(&h->body, &match)) return;
    peer_t *p = &r->peers[pi];
    if (p->inflight == PI_SNAP) p->inflight = PI_IDLE;
    if (h->term > (uint64_t)r->term) { become_follower(r, (long long)h->term, now, 1); return; }
    if (r->role != RAFT_LEADER || h->term != (uint64_t)r->term) return;
    p->last_ack_ms = now;
    if (success) {
        p->match_index = (long long)match;
        p->next_index = p->match_index + 1;
        advance_commit(r);
    }
}

/* ---------------- public core API ---------------- */
raft *raft_new(int self_id, const raft_node *nodes, int n_nodes, const raft_ops *ops, const raft_config *cfg) {
    if (n_nodes <= 0 || n_nodes > 64 || !ops) return NULL;
    raft *r = xcalloc(1, sizeof(*r));
    r->self_id = self_id;
    r->self_idx = -1;
    r->n_nodes = n_nodes;
    for (int i = 0; i < n_nodes; i++) {
        r->nodes[i].id = nodes[i].id;
        r->nodes[i].raft_addr = xstrdup(nodes[i].raft_addr ? nodes[i].raft_addr : "");
        r->nodes[i].http_addr = nodes[i].http_addr ? xstrdup(nodes[i].http_addr) : NULL;
        if (nodes[i].id == self_id) r->self_idx = i;
    }
    if (r->self_idx < 0) { raft_free(r); return NULL; }
    r->ops = *ops;
    r->cfg = *cfg;
    if (r->cfg.election_min_ms <= 0) r->cfg.election_min_ms = 800;
    if (r->cfg.election_max_ms < r->cfg.election_min_ms) r->cfg.election_max_ms = r->cfg.election_min_ms + 800;
    if (r->cfg.heartbeat_ms <= 0) r->cfg.heartbeat_ms = 150;
    if (r->cfg.rpc_timeout_ms <= 0) r->cfg.rpc_timeout_ms = 500;
    r->rng = r->cfg.seed ? r->cfg.seed : 0x123456789abcdefULL;
    r->rng ^= (uint64_t)self_id * 0x9e3779b97f4a7c15ULL;
    if (r->rng == 0) r->rng = 1;
    r->role = RAFT_FOLLOWER;
    r->leader_id = -1;
    r->log_start = 1;
    r->snap_index = 0;
    r->snap_term = 0;
    return r;
}

void raft_free(raft *r) {
    if (!r) return;
    for (int i = 0; i < r->n_nodes; i++) { free(r->nodes[i].raft_addr); free(r->nodes[i].http_addr); }
    for (long long i = 0; i < r->log_len; i++) free(r->log[i].data);
    free(r->log);
    free(r->snap_data);
    free(r);
}

int raft_load(raft *r) {
    if (load_meta(r) != 0) return -1;
    /* snapshot */
    void *raw = NULL; size_t len = 0;
    int rc = r->ops.store_get(r->ops.ctx, "snap", &raw, &len);
    if (rc < 0) return -1;
    if (rc == 1) {
        if (len < 16) { free(raw); return -1; }
        rdr d = { raw, len, 0 };
        uint64_t si = 0, st = 0;
        if (rd_u64(&d, &si) || rd_u64(&d, &st)) { free(raw); return -1; }
        size_t blen = len - 16;
        if (r->ops.restore && r->ops.restore(r->ops.ctx, (const uint8_t *)raw + 16, blen) != 0) { free(raw); return -1; }
        r->snap_index = (long long)si;
        r->snap_term = (long long)st;
        r->snap_data = xmalloc(blen ? blen : 1);
        if (blen) memcpy(r->snap_data, (const uint8_t *)raw + 16, blen);
        r->snap_len = blen;
        free(raw);
    }
    /* log from snap_index+1 */
    r->log_start = r->snap_index + 1;
    r->log_len = 0;
    for (long long idx = r->snap_index + 1; idx < MAX_LOG_ENTRIES; idx++) {
        char key[32]; log_key(idx, key);
        void *buf = NULL; size_t blen = 0;
        int grc = r->ops.store_get(r->ops.ctx, key, &buf, &blen);
        if (grc == 0) break;
        if (grc < 0 || blen < 12) { free(buf); return -1; }
        rdr d = { buf, blen, 0 };
        uint64_t et = 0; uint32_t el = 0;
        if (rd_u64(&d, &et) || rd_u32(&d, &el) || d.off + el != blen) { free(buf); return -1; }
        log_append_mem(r, idx, (long long)et, (const uint8_t *)buf + 12, el);
        free(buf);
    }
    if (r->commit_index > last_index(r)) r->commit_index = last_index(r);
    if (r->commit_index < r->snap_index) r->commit_index = r->snap_index;
    r->last_applied = r->snap_index;
    apply_committed(r);
    return 0;
}

void raft_tick(raft *r, uint64_t now) {
    if (!r->initialized) {
        r->initialized = 1;
        r->start_ms = now;
        r->last_leader_ms = now;
        reset_election_deadline(r, now);
        r->heartbeat_due = now;
    }
    /* timeout stale inflight RPCs */
    for (int i = 0; i < r->n_nodes; i++) {
        if (i == r->self_idx) continue;
        peer_t *p = &r->peers[i];
        if (p->inflight != PI_IDLE && now - p->sent_ms > (uint64_t)r->cfg.rpc_timeout_ms) p->inflight = PI_IDLE;
    }
    if (r->role == RAFT_LEADER) {
        /* CheckQuorum */
        if (now - r->leader_since > (uint64_t)r->cfg.election_min_ms) {
            int acks = 1;
            for (int i = 0; i < r->n_nodes; i++) {
                if (i == r->self_idx) continue;
                if (now - r->peers[i].last_ack_ms <= (uint64_t)r->cfg.election_min_ms) acks++;
            }
            if (acks * 2 <= r->n_nodes) {
                rlog(r, "check-quorum failed; stepping down");
                r->role = RAFT_FOLLOWER;
                r->leader_id = -1;
                clear_read(r);
                reset_peer_inflight(r);
                reset_election_deadline(r, now);
                return;
            }
        }
        if (now >= r->heartbeat_due || (r->read_pending && !r->read_quorum)) {
            if (now >= r->heartbeat_due) r->heartbeat_due = now + (uint64_t)r->cfg.heartbeat_ms;
            for (int i = 0; i < r->n_nodes; i++) {
                if (i == r->self_idx) continue;
                if (r->peers[i].inflight != PI_IDLE) continue;
                int probe = (r->read_pending && !r->read_quorum) ? 1 : 0;
                send_append(r, i, now, probe);
            }
        }
        if (r->read_pending && !r->read_quorum && now - r->read_started > (uint64_t)r->cfg.rpc_timeout_ms * 4) clear_read(r);
        return;
    }
    /* follower / candidate */
    if (r->role == RAFT_CANDIDATE) {
        if (now >= r->election_deadline) start_election(r, now);
        return;
    }
    if (r->prevote_running) {
        if (now >= r->prevote_deadline) { r->prevote_running = 0; reset_election_deadline(r, now); }
        else return;
    }
    if (now >= r->election_deadline) start_prevote(r, now);
}

void raft_recv(raft *r, int from_id, const uint8_t *frame, size_t len, uint64_t now) {
    if (!r->initialized) {
        r->initialized = 1;
        r->start_ms = now;
        r->last_leader_ms = now;
        reset_election_deadline(r, now);
        r->heartbeat_due = now;
    }
    if (len > MAX_FRAME) return;
    frame_hdr h;
    if (parse_header(frame, len, &h) != 0) { rlog(r, "recv from=%d BAD FRAME len=%zu", from_id, len); return; }
    if (h.from != (uint32_t)from_id) return;
    int pi = peer_index_of(r, from_id);
    if (pi < 0) return;
    switch (h.type) {
    case FR_PREVOTE_REQ: handle_pre_vote_req(r, pi, &h, now); break;
    case FR_PREVOTE_RESP: handle_pre_vote_resp(r, pi, &h, now); break;
    case FR_VOTE_REQ: handle_vote_req(r, pi, &h, now); break;
    case FR_VOTE_RESP: handle_vote_resp(r, pi, &h, now); break;
    case FR_APPEND_REQ: handle_append_req(r, pi, &h, now); break;
    case FR_APPEND_RESP: handle_append_resp(r, pi, &h, now); break;
    case FR_SNAP_REQ: handle_snap_req(r, pi, &h, now); break;
    case FR_SNAP_RESP: handle_snap_resp(r, pi, &h, now); break;
    default: break;
    }
}

long long raft_propose(raft *r, const void *data, size_t len, uint64_t now) {
    if (r->role != RAFT_LEADER) return -1;
    if (len > 16u * 1024u * 1024u) return -2;
    long long idx = log_append(r, r->term, data, (uint32_t)len);
    if (idx < 0) return -2;
    r->heartbeat_due = now;
    if (r->n_nodes == 1) advance_commit(r);
    return idx;
}

int raft_read_index(raft *r, uint64_t now, long long *out_index) {
    if (r->role != RAFT_LEADER) return -1;
    if (!r->read_pending) {
        r->read_pending = 1;
        r->read_quorum = (r->n_nodes == 1);
        r->read_acks = 1;
        r->read_target = r->commit_index;
        r->read_started = now;
        for (int i = 0; i < r->n_nodes; i++) r->peers[i].read_acked = 0;
        r->heartbeat_due = now;
    } else if (!r->read_quorum && now - r->read_started > (uint64_t)r->cfg.rpc_timeout_ms * 4) {
        clear_read(r);
        return 0;
    }
    if (r->read_pending && r->read_quorum && r->last_applied >= r->read_target) {
        if (out_index) *out_index = r->read_target;
        clear_read(r);
        return 1;
    }
    return 0;
}

void raft_kick(raft *r, uint64_t now) {
    r->heartbeat_due = now;
    if (r->role != RAFT_LEADER && now < r->election_deadline) reset_election_deadline(r, now);
}

int raft_id_of(raft *r) { return r->self_id; }
int raft_role_of(raft *r) { return (int)r->role; }
int raft_is_leader(raft *r) { return r->role == RAFT_LEADER; }
int raft_leader_id(raft *r) { return r->leader_id; }
long long raft_term(raft *r) { return r->term; }
long long raft_commit(raft *r) { return r->commit_index; }
long long raft_last_index(raft *r) { return last_index(r); }
long long raft_last_applied(raft *r) { return r->last_applied; }
long long raft_snapshot_index(raft *r) { return r->snap_index; }
long long raft_last_index_of(raft *r, int peer_id) {
    int pi = peer_index_of(r, peer_id);
    return pi >= 0 ? r->peers[pi].next_index - 1 : -1;
}
long long raft_match_index_of(raft *r, int peer_id) {
    int pi = peer_index_of(r, peer_id);
    return pi >= 0 ? r->peers[pi].match_index : -1;
}
const char *raft_node_http(raft *r, int id) {
    int pi = peer_index_of(r, id);
    if (pi < 0 || !r->nodes[pi].http_addr) return "";
    return r->nodes[pi].http_addr;
}
void raft_set_apply_hook(raft *r, void (*hook)(void *arg, long long index), void *arg) {
    r->apply_hook = hook;
    r->apply_hook_arg = arg;
}
