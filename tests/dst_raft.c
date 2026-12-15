/* Deterministic Simulation Test (DST) for the raft core.
 *
 * One process, one thread, seeded PRNG: simulated clock, lossy/duplicating/
 * reordering network, partitions, node crashes + restarts, snapshot
 * compaction, client proposals and continuous safety invariants:
 *   - election safety (at most one leader per term)
 *   - state machine safety (same index => same command on every node)
 *   - committed-entry durability across leader changes and restarts
 *   - final convergence after heal/restart (including InstallSnapshot)
 *
 * Same seed => identical execution digest.
 */
#include "raft.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <stdarg.h>

#define MAX_NODES 5
#define MAX_EVENTS_DEFAULT 4000
#define MAX_TOMB 8192

typedef struct { char *key; unsigned char *val; size_t len; } kv_obj;
typedef struct { kv_obj *items; int n; } store_t;

typedef struct {
    int id;
    int alive;
    store_t store;
    raft *r;
    /* state machine */
    char *kv_keys[MAX_TOMB]; char *kv_vals[MAX_TOMB]; int kv_n;
    /* applied */
    unsigned char *applied_set;
    char **applied_val;
    size_t *applied_len;
    int applied_max;
    int snapshots;
    int restores;
    int install_snaps;
} sim_node;

typedef struct { uint64_t time; uint64_t seq; int kind; int node; int from; size_t len; unsigned char *data; } event_t;

enum { EV_TICK = 1, EV_DELIVER, EV_CLIENT, EV_CRASH, EV_RESTART, EV_PART_ON, EV_PART_OFF };
enum { EVK_TICK = 10, EVK_CLIENT = 20, EVK_CHAOS = 30, EVK_FINAL = 40 };

typedef struct {
    uint64_t seed;
    int n_nodes;
    int max_events;
    sim_node nodes[MAX_NODES];
    int blocked[MAX_NODES][MAX_NODES]; /* indexed by array idx */
    event_t *heap; size_t heap_n, heap_cap;
    uint64_t rng;
    uint64_t seq;
    /* invariants */
    int leader_by_term[4096]; /* node id or 0 */
    int violations;
    char viol_msg[256];
    char **seen_val; size_t *seen_len; int seen_max;
    uint64_t digest;
    size_t processed;
    int finalized;
    int proposals;
    int commits_seen;
    int max_term;
    int crash_events, part_events;
    int sends, delivers;
    uint64_t current_time;
} sim_t;

/* ---------------- PRNG / digest ---------------- */
static uint64_t rnd(sim_t *s) { s->rng ^= s->rng << 13; s->rng ^= s->rng >> 7; s->rng ^= s->rng << 17; return s->rng; }
static uint64_t rnd_range(sim_t *s, uint64_t n) { return n ? rnd(s) % n : 0; }
static void digest_add(sim_t *s, const void *p, size_t n) {
    const unsigned char *b = p;
    for (size_t i = 0; i < n; i++) { s->digest ^= b[i]; s->digest *= 1099511628211ULL; }
}
static void violate(sim_t *s, const char *fmt, ...) {
    if (s->violations == 0) {
        va_list ap; va_start(ap, fmt);
        vsnprintf(s->viol_msg, sizeof(s->viol_msg), fmt, ap);
        va_end(ap);
        fprintf(stderr, "VIOLATION seed=%llu: %s\n", (unsigned long long)s->seed, s->viol_msg);
    }
    s->violations++;
}
#include <stdarg.h>

/* ---------------- event heap ---------------- */
static int ev_less(const event_t *a, const event_t *b) {
    if (a->time != b->time) return a->time < b->time;
    return a->seq < b->seq;
}
static void heap_push(sim_t *s, event_t e) {
    if (s->heap_n == s->heap_cap) {
        s->heap_cap = s->heap_cap ? s->heap_cap * 2 : 1024;
        s->heap = xrealloc(s->heap, sizeof(event_t) * s->heap_cap);
    }
    size_t i = s->heap_n++;
    s->heap[i] = e;
    while (i > 0) {
        size_t p = (i - 1) / 2;
        if (!ev_less(&s->heap[i], &s->heap[p])) break;
        event_t t = s->heap[i]; s->heap[i] = s->heap[p]; s->heap[p] = t; i = p;
    }
}
static event_t heap_pop(sim_t *s) {
    event_t top = s->heap[0];
    s->heap[0] = s->heap[--s->heap_n];
    size_t i = 0;
    for (;;) {
        size_t l = i * 2 + 1, r = l + 1, m = i;
        if (l < s->heap_n && ev_less(&s->heap[l], &s->heap[m])) m = l;
        if (r < s->heap_n && ev_less(&s->heap[r], &s->heap[m])) m = r;
        if (m == i) break;
        event_t t = s->heap[i]; s->heap[i] = s->heap[m]; s->heap[m] = t; i = m;
    }
    return top;
}
static void sched(sim_t *s, uint64_t time, int kind, int node, int from, const void *data, size_t len) {
    event_t e = { time, s->seq++, kind, node, from, len, NULL };
    if (len) {
        e.data = xmalloc(len);
        memcpy(e.data, data, len);
    }
    heap_push(s, e);
}

/* ---------------- store ops ---------------- */
static kv_obj *store_find(store_t *st, const char *key) {
    for (int i = 0; i < st->n; i++) if (!strcmp(st->items[i].key, key)) return &st->items[i];
    return NULL;
}
static int sm_put(void *ctx, const char *key, const void *data, size_t len) {
    store_t *st = ctx;
    kv_obj *o = store_find(st, key);
    if (!o) {
        st->items = xrealloc(st->items, sizeof(kv_obj) * (size_t)(st->n + 1));
        o = &st->items[st->n++];
        o->key = xstrdup(key); o->val = NULL; o->len = 0;
    }
    free(o->val);
    o->val = xmalloc(len ? len : 1);
    if (len) memcpy(o->val, data, len);
    o->len = len;
    return 0;
}
static int sm_get(void *ctx, const char *key, void **out, size_t *out_len) {
    store_t *st = ctx;
    kv_obj *o = store_find(st, key);
    if (!o) return 0;
    *out = xmalloc(o->len ? o->len : 1);
    if (o->len) memcpy(*out, o->val, o->len);
    if (out_len) *out_len = o->len;
    return 1;
}
static int sm_del(void *ctx, const char *key) {
    store_t *st = ctx;
    for (int i = 0; i < st->n; i++) {
        if (!strcmp(st->items[i].key, key)) {
            free(st->items[i].key); free(st->items[i].val);
            st->items[i] = st->items[st->n - 1];
            st->n--;
            return 0;
        }
    }
    return 0;
}

/* ---------------- simulation node callbacks ---------------- */
static sim_t *g_sim; /* callbacks need sim; DST is single-threaded: one sim at a time */
static int node_idx(sim_t *s, int id) {
    for (int i = 0; i < s->n_nodes; i++) if (s->nodes[i].id == id) return i;
    return -1;
}
static void sim_send(void *ctx, int to_id, const void *frame, size_t len) {
    sim_t *s = g_sim;
    sim_node *self = ctx;
    int to = node_idx(s, to_id);
    if (to < 0) return;
    s->sends++;
    int self_idx = node_idx(s, self->id);
    if (s->blocked[self_idx][to] || s->blocked[to][self_idx]) return;
    uint64_t delay = 1 + rnd_range(s, 8); /* 1..8 ms, reorders via random delay */
    if (rnd_range(s, 100) < 3) return;    /* 3% loss */
    sched(s, s->current_time + delay, EV_DELIVER, to, self->id, frame, len);
    if (rnd_range(s, 100) < 2)            /* 2% duplication */
        sched(s, s->current_time + delay + 1 + rnd_range(s, 6), EV_DELIVER, to, self->id, frame, len);
}
static void sim_apply(void *ctx, long long index, long long term, const void *data, size_t len) {
    sim_t *s = g_sim;
    sim_node *n = ctx;
    (void)term;
    if (index >= MAX_TOMB) { violate(s, "index too large %lld", index); return; }
    if (!n->applied_set) {
        n->applied_set = xcalloc(MAX_TOMB, 1);
        n->applied_val = xcalloc(MAX_TOMB, sizeof(char *));
        n->applied_len = xcalloc(MAX_TOMB, sizeof(size_t));
        n->applied_max = MAX_TOMB;
    }
    if (n->applied_set[index]) { violate(s, "node %d applied index %lld twice", n->id, index); return; }
    n->applied_set[index] = 1;
    n->applied_val[index] = xmalloc(len + 1);
    memcpy(n->applied_val[index], data, len); n->applied_val[index][len] = 0;
    n->applied_len[index] = len;
    /* global consistency: index => same value */
    if (!s->seen_val) { s->seen_val = xcalloc(MAX_TOMB, sizeof(char *)); s->seen_len = xcalloc(MAX_TOMB, sizeof(size_t)); s->seen_max = MAX_TOMB; }
    if (index < s->seen_max) {
        if (!s->seen_val[index]) {
            s->seen_val[index] = xmalloc(len + 1);
            memcpy(s->seen_val[index], data, len); s->seen_val[index][len] = 0;
            s->seen_len[index] = len;
        } else if (s->seen_len[index] != len || memcmp(s->seen_val[index], data, len) != 0) {
            violate(s, "state machine safety violated at index %lld on node %d", index, n->id);
        }
    }
    /* apply "set k v" to local kv */
    const char *cmd = data;
    if (len > 5 && !memcmp(cmd, "set ", 4)) {
        char *copy = xstrndup(cmd + 4, len - 4);
        char *sp = strchr(copy, ' ');
        if (sp) {
            *sp = 0;
            const char *k = copy, *v = sp + 1;
            int found = -1;
            for (int i = 0; i < n->kv_n; i++) if (!strcmp(n->kv_keys[i], k)) { found = i; break; }
            if (found < 0 && n->kv_n < MAX_TOMB) {
                found = n->kv_n++;
                n->kv_keys[found] = xstrdup(k); n->kv_vals[found] = NULL;
            }
            if (found >= 0) { free(n->kv_vals[found]); n->kv_vals[found] = xstrdup(v); }
        }
        free(copy);
    }
    digest_add(s, &n->id, sizeof(int));
    digest_add(s, &index, sizeof(index));
    digest_add(s, data, len);
    s->commits_seen++;
}

static int sim_snapshot(void *ctx, void **out, size_t *out_len) {
    sim_t *s = g_sim;
    sim_node *n = ctx;
    n->snapshots++;
    sb b; sb_init(&b);
    for (int i = 0; i < n->kv_n; i++) {
        sb_puts(&b, n->kv_keys[i]); sb_putc(&b, '='); sb_puts(&b, n->kv_vals[i] ? n->kv_vals[i] : ""); sb_putc(&b, '\n');
    }
    *out = b.s; *out_len = b.len;
    (void)s;
    return 0;
}
static void kv_clear(sim_node *n) {
    for (int i = 0; i < n->kv_n; i++) { free(n->kv_keys[i]); free(n->kv_vals[i]); }
    n->kv_n = 0;
}
static int sim_restore(void *ctx, const void *data, size_t len) {
    sim_node *n = ctx;
    n->restores++;
    kv_clear(n);
    char *copy = xstrndup(data, len);
    char *save = copy;
    for (;;) {
        char *nl = strchr(copy, '\n');
        if (!nl) break;
        *nl = 0;
        char *eq = strchr(copy, '=');
        if (eq) {
            *eq = 0;
            if (n->kv_n < MAX_TOMB) { n->kv_keys[n->kv_n] = xstrdup(copy); n->kv_vals[n->kv_n] = xstrdup(eq + 1); n->kv_n++; }
        }
        copy = nl + 1;
    }
    free(save);
    return 0;
}

/* ---------------- node lifecycle ---------------- */
static void node_crash(sim_t *s, int idx);
static void kv_clear(sim_node *n);
static void node_crash(sim_t *s, int idx) {
    sim_node *n = &s->nodes[idx];
    if (!n->alive) return;
    n->alive = 0;
    raft_free(n->r);
    n->r = NULL;
    /* volatile memory lost on crash: state machine and applied markers reset;
       restart rebuilds from snapshot + committed log replay */
    kv_clear(n);
    if (n->applied_set) {
        for (int k = 0; k < MAX_TOMB; k++) { free(n->applied_val[k]); n->applied_val[k] = NULL; }
        memset(n->applied_set, 0, MAX_TOMB);
    }
}

/* Since raft_ops has a single ctx, wrap store callbacks with node context. */
static int nm_put(void *ctx, const char *key, const void *data, size_t len) { return sm_put(&((sim_node *)ctx)->store, key, data, len); }
static int nm_get(void *ctx, const char *key, void **out, size_t *out_len) { return sm_get(&((sim_node *)ctx)->store, key, out, out_len); }
static int nm_del(void *ctx, const char *key) { return sm_del(&((sim_node *)ctx)->store, key); }

static void node_start_wrapped(sim_t *s, int idx);
static void node_start_wrapped(sim_t *s, int idx) {
    sim_node *n = &s->nodes[idx];
    if (n->alive) return;
    n->alive = 1;
    raft_node nodes[MAX_NODES];
    static char addr[MAX_NODES][32];
    for (int i = 0; i < s->n_nodes; i++) {
        snprintf(addr[i], sizeof(addr[i]), "sim-%d:9790", s->nodes[i].id);
        nodes[i].id = s->nodes[i].id;
        nodes[i].raft_addr = addr[i];
        nodes[i].http_addr = NULL;
    }
    raft_ops ops = { .ctx = n, .send = sim_send, .store_put = nm_put, .store_get = nm_get, .store_del = nm_del,
                     .apply = sim_apply, .snapshot = sim_snapshot, .restore = sim_restore };
    raft_config cfg = { .election_min_ms = 80, .election_max_ms = 160, .heartbeat_ms = 20,
                        .rpc_timeout_ms = 60, .snapshot_entries = 32,
                        .seed = s->seed * 1000 + (uint64_t)n->id, .verbose = 0 };
    n->r = raft_new(n->id, nodes, s->n_nodes, &ops, &cfg);
    if (raft_load(n->r) != 0) violate(s, "raft_load failed node %d", n->id);
}

/* ---------------- invariant checks ---------------- */
static void check_leader(sim_t *s) {
    for (int i = 0; i < s->n_nodes; i++) {
        sim_node *n = &s->nodes[i];
        if (!n->alive || !n->r) continue;
        if (raft_role_of(n->r) == RAFT_LEADER) {
            long long t = raft_term(n->r);
            if (t > 0 && t < 4096) {
                if (s->leader_by_term[t] == 0) s->leader_by_term[t] = n->id;
                else if (s->leader_by_term[t] != n->id)
                    violate(s, "election safety: two leaders in term %lld (%d and %d)", t, s->leader_by_term[t], n->id);
            }
            if (t > s->max_term) s->max_term = (int)t;
        }
    }
}
static int count_alive(sim_t *s) { int c = 0; for (int i = 0; i < s->n_nodes; i++) if (s->nodes[i].alive) c++; return c; }
static int node_kv_equal(sim_t *s, int a, int b) {
    sim_node *x = &s->nodes[a], *y = &s->nodes[b];
    if (x->kv_n != y->kv_n) return 0;
    for (int i = 0; i < x->kv_n; i++) {
        int f = -1;
        for (int k = 0; k < y->kv_n; k++) if (!strcmp(x->kv_keys[i], y->kv_keys[k])) { f = k; break; }
        if (f < 0) return 0;
        if (strcmp(x->kv_vals[i] ? x->kv_vals[i] : "", y->kv_vals[f] ? y->kv_vals[f] : "") != 0) return 0;
    }
    return 1;
}
static int all_applied_equal(sim_t *s) {
    int alive = 0, first = -1;
    for (int i = 0; i < s->n_nodes; i++) if (s->nodes[i].alive) { alive++; if (first < 0) first = i; }
    if (alive == 0) return 0;
    for (int i = 0; i < s->n_nodes; i++) {
        if (!s->nodes[i].alive || i == first) continue;
        if (raft_last_applied(s->nodes[i].r) != raft_last_applied(s->nodes[first].r)) return 0;
    }
    return 1;
}

/* ---------------- chaos scheduling ---------------- */
static void schedule_chaos(sim_t *s, uint64_t when) {
    sched(s, when, EVK_CHAOS, 0, 0, NULL, 0);
}
static void handle_chaos(sim_t *s) {
    int alive = count_alive(s);
    int kind = (int)rnd_range(s, 4);
    if (kind == 0 && alive >= 2) {
        /* crash a random alive node, restart later (sometimes long = snapshot catch-up) */
        int pick = (int)rnd_range(s, s->n_nodes);
        for (int k = 0; k < s->n_nodes; k++) { int idx = (pick + k) % s->n_nodes; if (s->nodes[idx].alive) { pick = idx; break; } }
        s->crash_events++;
        sched(s, s->current_time + 1, EV_CRASH, pick, 0, NULL, 0);
        uint64_t down = 100 + rnd_range(s, 400);
        if (rnd_range(s, 3) == 0) down = 1200 + rnd_range(s, 1200); /* long outage -> snapshot install */
        sched(s, s->current_time + down, EV_RESTART, pick, 0, NULL, 0);
    } else if (kind == 1) {
        /* network partition one node off for a while */
        int pick = (int)rnd_range(s, s->n_nodes);
        s->part_events++;
        sched(s, s->current_time + 1, EV_PART_ON, pick, 0, NULL, 0);
        sched(s, s->current_time + 1 + 200 + rnd_range(s, 600), EV_PART_OFF, pick, 0, NULL, 0);
    }
    /* next chaos event */
    schedule_chaos(s, s->current_time + 250 + rnd_range(s, 700));
}

/* ---------------- run one seed ---------------- */
typedef struct { int ok; uint64_t digest; int commits; int max_term; int crashes; int parts; int violations; char vmsg[256]; int snapshots; int restores; } result_t;

static result_t run_seed(uint64_t seed, int n_nodes, int max_events, int trace) {
    sim_t *s = xcalloc(1, sizeof(*s));
    g_sim = s;
    s->seed = seed;
    s->rng = seed ? seed : 0xdeadbeefULL;
    s->n_nodes = n_nodes;
    s->max_events = max_events;
    s->current_time = 0;
    for (int i = 0; i < n_nodes; i++) s->nodes[i].id = i + 1;
    for (int i = 0; i < n_nodes; i++) node_start_wrapped(s, i);
    /* initial periodic events */
    for (int i = 0; i < n_nodes; i++)
        for (uint64_t t = 0; t < 200000; t += 5) sched(s, t, EVK_TICK, i, 0, NULL, 0);
    for (uint64_t t = 20; t < 200000; t += 30) sched(s, t, EVK_CLIENT, 0, 0, NULL, 0);
    schedule_chaos(s, 400 + rnd_range(s, 400));
    sched(s, 60000, EVK_FINAL, 0, 0, NULL, 0);

    int final_phase = 0;
    uint64_t final_deadline = 0;
    int converged_reported = 0;
    while (s->heap_n > 0) {
        event_t e = heap_pop(s);
        s->current_time = e.time;
        if (!final_phase && s->processed >= (size_t)s->max_events) {
            final_phase = 1;
            final_deadline = e.time + 4000;
            for (int i = 0; i < n_nodes; i++) for (int j = 0; j < n_nodes; j++) s->blocked[i][j] = 0;
            for (int i = 0; i < n_nodes; i++) if (!s->nodes[i].alive) node_start_wrapped(s, i);
        }
        s->processed++;
        if (final_phase && (e.kind == EV_CRASH || e.kind == EV_RESTART || e.kind == EV_PART_ON ||
                            e.kind == EV_PART_OFF || e.kind == EVK_CHAOS || e.kind == EVK_CLIENT)) {
            if (e.data) free(e.data);
            continue;
        }
        if (e.kind == EVK_CHAOS) { handle_chaos(s); }
        else
        if (e.kind == EVK_TICK) {
            int idx = e.node;
            if (s->nodes[idx].alive && s->nodes[idx].r) raft_tick(s->nodes[idx].r, e.time);
            check_leader(s);
        } else if (e.kind == EVK_CLIENT) {
            int pick = (int)rnd_range(s, s->n_nodes);
            if (s->nodes[pick].alive && s->nodes[pick].r && raft_role_of(s->nodes[pick].r) == RAFT_LEADER) {
                char cmd[96];
                snprintf(cmd, sizeof(cmd), "set k%llu v%llu", (unsigned long long)rnd_range(s, 64), (unsigned long long)(s->proposals));
                s->proposals++;
                long long rc = raft_propose(s->nodes[pick].r, cmd, strlen(cmd), e.time);
                (void)rc;
            }
        } else if (e.kind == EV_DELIVER) {
            s->delivers++;
            int idx = e.node;
            if (s->nodes[idx].alive && s->nodes[idx].r) raft_recv(s->nodes[idx].r, e.from, e.data, e.len, e.time);
            check_leader(s);
        } else if (e.kind == EV_CRASH) {
            node_crash(s, e.node);
        } else if (e.kind == EV_RESTART) {
            if (!s->nodes[e.node].alive) node_start_wrapped(s, e.node);
        } else if (e.kind == EV_PART_ON) {
            int i = e.node;
            for (int j = 0; j < n_nodes; j++) { s->blocked[i][j] = 1; s->blocked[j][i] = 1; }
        } else if (e.kind == EV_PART_OFF) {
            int i = e.node;
            for (int j = 0; j < n_nodes; j++) { s->blocked[i][j] = 0; s->blocked[j][i] = 0; }
        } else if (e.kind == EVK_FINAL) {
            final_phase = 1;
            final_deadline = e.time + 4000;
            for (int i = 0; i < n_nodes; i++) for (int j = 0; j < n_nodes; j++) s->blocked[i][j] = 0;
            for (int i = 0; i < n_nodes; i++) if (!s->nodes[i].alive) node_start_wrapped(s, i);
        }
        if (e.data) free(e.data);
        if (final_phase) {
            int leader = 0;
            for (int i = 0; i < n_nodes; i++) if (s->nodes[i].alive && s->nodes[i].r && raft_role_of(s->nodes[i].r) == RAFT_LEADER) leader = 1;
            if (leader && all_applied_equal(s) && count_alive(s) == n_nodes) {
                int kv_ok = 1;
                for (int i = 1; i < n_nodes; i++) if (!node_kv_equal(s, 0, i)) kv_ok = 0;
                if (kv_ok) { converged_reported = 1; break; }
            }
            if (s->current_time > final_deadline) break;
        }
        if (s->violations) break;
    }
    /* checks */
    int ok = 1;
    if (s->violations) ok = 0;
    if (!converged_reported) { violate(s, "did not converge after heal/restart"); ok = 0; }
    if (s->commits_seen == 0) { violate(s, "no committed entries applied"); ok = 0; }
    int total_snaps = 0, total_restores = 0;
    for (int i = 0; i < n_nodes; i++) { total_snaps += s->nodes[i].snapshots; total_restores += s->nodes[i].restores; }
    result_t res = { .ok = ok, .digest = s->digest, .commits = s->commits_seen, .max_term = s->max_term,
                     .crashes = s->crash_events, .parts = s->part_events, .violations = s->violations,
                     .snapshots = total_snaps, .restores = total_restores };
    snprintf(res.vmsg, sizeof(res.vmsg), "%s", s->viol_msg);
    if (trace) printf("seed=%llu ok=%d digest=%016llx commits=%d max_term=%d crashes=%d parts=%d snaps=%d restores=%d sends=%d delivers=%d\n",
                      (unsigned long long)seed, ok, (unsigned long long)s->digest, s->commits_seen, s->max_term,
                      s->crash_events, s->part_events, total_snaps, total_restores, s->sends, s->delivers);
    /* cleanup */
    for (int i = 0; i < n_nodes; i++) {
        sim_node *n = &s->nodes[i];
        if (n->r) raft_free(n->r);
        for (int k = 0; k < n->store.n; k++) { free(n->store.items[k].key); free(n->store.items[k].val); }
        free(n->store.items);
        kv_clear(n);
        for (int k = 0; k < MAX_TOMB; k++) {
            if (n->applied_val && n->applied_val[k]) free(n->applied_val[k]);
            if (s->seen_val && s->seen_val[k]) { /* freed once below */ }
        }
        free(n->applied_val); free(n->applied_set); free(n->applied_len);
    }
    if (s->seen_val) { for (int k = 0; k < MAX_TOMB; k++) free(s->seen_val[k]); free(s->seen_val); free(s->seen_len); }
    free(s->heap);
    free(s);
    return res;
}

int main(int argc, char **argv) {
    int seeds = 32, events = 3000, n_nodes = 3, trace = 0;
    uint64_t seed_start = 1;
    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "--seeds") && i + 1 < argc) seeds = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--events") && i + 1 < argc) events = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--nodes") && i + 1 < argc) n_nodes = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--seed-start") && i + 1 < argc) seed_start = strtoull(argv[++i], NULL, 10);
        else if (!strcmp(argv[i], "--trace")) trace = 1;
    }
    if (n_nodes < 1 || n_nodes > MAX_NODES) { fprintf(stderr, "nodes must be 1..%d\n", MAX_NODES); return 2; }
    printf("dst_raft: seeds=%d events=%d nodes=%d\n", seeds, events, n_nodes);
    int failed = 0;
    uint64_t total_commits = 0, total_snaps = 0, total_restores = 0;
    for (int i = 0; i < seeds; i++) {
        uint64_t seed = seed_start + (uint64_t)i;
        result_t a = run_seed(seed, n_nodes, events, trace);
        if (!a.ok) { fprintf(stderr, "seed %llu FAILED: %s (violations=%d)\n", (unsigned long long)seed, a.vmsg, a.violations); failed++; continue; }
        total_commits += (uint64_t)a.commits; total_snaps += (uint64_t)a.snapshots; total_restores += (uint64_t)a.restores;
        if (i < 3) {
            result_t b = run_seed(seed, n_nodes, events, 0);
            if (b.digest != a.digest || b.commits != a.commits) {
                fprintf(stderr, "seed %llu NOT DETERMINISTIC: %llx vs %llx\n", (unsigned long long)seed, (unsigned long long)a.digest, (unsigned long long)b.digest);
                failed++;
            }
        }
        if (trace) printf("seed %llu ok digest=%016llx commits=%d snaps=%d restores=%d\n", (unsigned long long)seed, (unsigned long long)a.digest, a.commits, a.snapshots, a.restores);
    }
    printf("dst_raft: %d/%d seeds passed; total commits=%llu snapshots=%llu restores=%llu\n",
           seeds - failed, seeds, (unsigned long long)total_commits, (unsigned long long)total_snaps, (unsigned long long)total_restores);
    return failed ? 1 : 0;
}
