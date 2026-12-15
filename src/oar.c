/* oar core: leader election, log replication, majority commit, apply callback. */
#define _GNU_SOURCE
#include "oar_internal.h"
#include "util.h"
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
#include <unistd.h>
#include <errno.h>
#include <time.h>
#include <fcntl.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <arpa/inet.h>

struct log_ent { long long term; char *data; int len; };

struct oar {
    int self_id, self_idx, n_nodes;
    oar_node *nodes;
    char *secret;
    oar_store *store;

    pthread_mutex_t mu;
    pthread_cond_t cv;
    int started, stop;
    int listen_fd;
    pthread_t raft_tid, accept_tid;
    int active_conns;

    oar_role role;
    long long term;
    int voted_for;
    int leader_id;

    struct log_ent *log;
    long long log_base, log_len, log_cap;
    long long commit_index, last_applied;

    long long *next_index, *match_index;
    long long election_deadline, heartbeat_due;

    oar_apply_fn apply_cb;
    void *apply_arg;
    uint64_t rng;
};

static int oar_log_on(void) { static int v = -1; if (v < 0) v = getenv("OAR_LOG") != NULL; return v; }
static void olog(oar *r, const char *fmt, ...) {
    if (!oar_log_on()) return;
    va_list ap; va_start(ap, fmt);
    fprintf(stderr, "[oar:%d] ", r ? r->self_id : 0);
    vfprintf(stderr, fmt, ap);
    fprintf(stderr, "\n");
    va_end(ap);
}

const char *oar_role_name(oar_role role) {
    switch (role) { case OAR_LEADER: return "leader"; case OAR_CANDIDATE: return "candidate"; default: return "follower"; }
}

static long long last_index_locked(oar *r) { return r->log_base + r->log_len - 1; }
static long long term_at_locked(oar *r, long long idx) {
    if (idx <= 0) return 0;
    if (idx < r->log_base || idx > last_index_locked(r)) return -1;
    return r->log[idx - r->log_base].term;
}
static uint64_t rnd(oar *r) {
    r->rng ^= r->rng << 13; r->rng ^= r->rng >> 7; r->rng ^= r->rng << 17;
    return r->rng;
}
static void reset_election_deadline_locked(oar *r) {
    r->election_deadline = now_mono_ms() + 800 + (long long)(rnd(r) % 800);
}
static void log_key(long long idx, char *buf, size_t n) { snprintf(buf, n, "log/%010lld", idx); }

static int persist_meta_locked(oar *r) {
    sb b; sb_init(&b);
    sb_printf(&b, "{\"term\":%lld,\"vote\":%d,\"commit\":%lld}", r->term, r->voted_for, r->commit_index);
    int rc = oar_store_put(r->store, "meta", b.s, b.len);
    sb_free(&b);
    return rc;
}

/* Returns new index (>0) or negative on store failure. Persists before returning. */
static long long log_append_locked(oar *r, long long term, const char *data, int len) {
    if (r->log_len == r->log_cap) {
        r->log_cap = r->log_cap ? r->log_cap * 2 : 64;
        r->log = xrealloc(r->log, sizeof(struct log_ent) * (size_t)r->log_cap);
    }
    long long idx = last_index_locked(r) + 1;
    size_t total = 12 + (size_t)len;
    unsigned char *buf = xmalloc(total);
    uint64_t t = (uint64_t)term;
    uint32_t dl = (uint32_t)len;
    for (int i = 0; i < 8; i++) buf[i] = (unsigned char)(t >> (8 * i));
    for (int i = 0; i < 4; i++) buf[8 + i] = (unsigned char)(dl >> (8 * i));
    if (len) memcpy(buf + 12, data, (size_t)len);
    char key[64]; log_key(idx, key, sizeof(key));
    int rc = oar_store_put(r->store, key, buf, total);
    free(buf);
    if (rc != 0) return -2;
    struct log_ent *e = &r->log[r->log_len++];
    e->term = term;
    e->data = xmalloc((size_t)len + 1);
    if (len) memcpy(e->data, data, (size_t)len);
    e->data[len] = 0;
    e->len = len;
    return idx;
}
static int log_truncate_from_locked(oar *r, long long idx) {
    if (idx <= r->log_base) return 0;
    long long last = last_index_locked(r);
    if (idx > last) return 0;
    for (long long i = idx; i <= last; i++) {
        char key[64]; log_key(i, key, sizeof(key));
        oar_store_del(r->store, key);
    }
    for (long long i = idx; i <= last; i++) free(r->log[i - r->log_base].data);
    r->log_len = idx - r->log_base;
    return 0;
}

static void apply_committed_locked(oar *r) {
    while (r->last_applied < r->commit_index) {
        long long idx = r->last_applied + 1;
        if (idx < r->log_base || idx > last_index_locked(r)) break;
        struct log_ent *e = &r->log[idx - r->log_base];
        r->last_applied = idx;
        if (r->apply_cb) r->apply_cb(r->apply_arg, idx, e->term, e->data, e->len);
    }
    pthread_cond_broadcast(&r->cv);
}

static void step_down_locked(oar *r, long long new_term, int persist) {
    if (new_term > r->term) { r->term = new_term; r->voted_for = 0; }
    r->role = OAR_FOLLOWER;
    r->leader_id = -1;
    reset_election_deadline_locked(r);
    if (persist) persist_meta_locked(r);
    pthread_cond_broadcast(&r->cv);
}

static void advance_commit_locked(oar *r) {
    long long last = last_index_locked(r);
    for (long long n = last; n > r->commit_index; n--) {
        if (term_at_locked(r, n) != r->term) continue;
        int cnt = 1;
        for (int p = 0; p < r->n_nodes; p++) {
            if (p == r->self_idx) continue;
            if (r->match_index[p] >= n) cnt++;
        }
        if (cnt * 2 > r->n_nodes) {
            r->commit_index = n;
            persist_meta_locked(r);
            apply_committed_locked(r);
            break;
        }
    }
}

/* ---------- RPC transport (newline-delimited JSON over TCP) ---------- */
static int split_hostport(const char *addr, char *host, size_t hlen, int *port) {
    const char *c = strrchr(addr, ':');
    if (!c) return -1;
    size_t n = (size_t)(c - addr);
    if (n >= hlen) return -1;
    memcpy(host, addr, n); host[n] = 0;
    *port = atoi(c + 1);
    return *port > 0 ? 0 : -1;
}

static jval *rpc_call(oar *r, int peer, sb *req) {
    char host[256]; int port = 0;
    if (split_hostport(r->nodes[peer].raft_addr, host, sizeof(host), &port) != 0) return NULL;
    int fd = sock_connect(host, port, 250);
    if (fd < 0) return NULL;
    sock_set_timeout(fd, 250);
    sb_putc(req, '\n');
    int ok = sock_write_all(fd, req->s, req->len) == 0;
    char *line = ok ? sock_read_line(fd, 16u * 1024 * 1024) : NULL;
    close(fd);
    if (!line) return NULL;
    jval *v = json_parse(line);
    free(line);
    return v;
}

/* ---------- RPC handlers (called with mu held) ---------- */
static void handle_rv(oar *r, const jval *req, sb *out) {
    long long rt = j_int(j_get(req, "term"), 0);
    int cand = (int)j_int(j_get(req, "cand"), 0);
    long long lidx = j_int(j_get(req, "lidx"), 0);
    long long lterm = j_int(j_get(req, "lterm"), 0);
    if (rt > r->term) step_down_locked(r, rt, 1);
    int granted = 0;
    if (rt == r->term) {
        long long my_li = last_index_locked(r);
        long long my_lt = term_at_locked(r, my_li);
        int uptodate = (lterm > my_lt) || (lterm == my_lt && lidx >= my_li);
        if ((r->voted_for == 0 || r->voted_for == cand) && uptodate) {
            granted = 1;
            if (r->voted_for != cand) { r->voted_for = cand; persist_meta_locked(r); }
            reset_election_deadline_locked(r);
        }
    }
    sb_printf(out, "{\"ok\":1,\"term\":%lld,\"granted\":%d}", r->term, granted);
}

static void handle_ae(oar *r, const jval *req, sb *out) {
    long long rt = j_int(j_get(req, "term"), 0);
    int leader = (int)j_int(j_get(req, "leader"), 0);
    if (rt < r->term) {
        sb_printf(out, "{\"ok\":1,\"term\":%lld,\"success\":0,\"match\":0,\"conflict\":%lld}", r->term, last_index_locked(r) + 1);
        return;
    }
    if (rt > r->term || r->role != OAR_FOLLOWER || r->leader_id != leader) {
        if (rt > r->term) { r->term = rt; r->voted_for = 0; }
        r->role = OAR_FOLLOWER;
        r->leader_id = leader;
        reset_election_deadline_locked(r);
        persist_meta_locked(r);
    } else {
        reset_election_deadline_locked(r);
    }
    long long pidx = j_int(j_get(req, "pidx"), 0);
    long long pterm = j_int(j_get(req, "pterm"), 0);
    long long li = last_index_locked(r);
    if (pidx > 0) {
        if (pidx > li) {
            sb_printf(out, "{\"ok\":1,\"term\":%lld,\"success\":0,\"match\":0,\"conflict\":%lld}", r->term, li + 1);
            return;
        }
        long long t = term_at_locked(r, pidx);
        if (t != pterm) {
            long long ci = pidx;
            while (ci > 1 && term_at_locked(r, ci - 1) == t) ci--;
            sb_printf(out, "{\"ok\":1,\"term\":%lld,\"success\":0,\"match\":0,\"conflict\":%lld}", r->term, ci);
            return;
        }
    }
    const jval *earr = j_get(req, "e");
    int ne = j_len(earr);
    for (int i = 0; i < ne; i++) {
        const jval *e = j_at(earr, i);
        long long idx = j_int(j_get(e, "i"), 0);
        long long t = j_int(j_get(e, "t"), 0);
        const char *d = j_str(j_get(e, "d"), "");
        size_t dl = 0;
        unsigned char *data = base64_decode(d, &dl);
        if (!data) { sb_printf(out, "{\"ok\":1,\"term\":%lld,\"success\":0,\"match\":0,\"conflict\":%lld}", r->term, last_index_locked(r) + 1); return; }
        if (idx <= last_index_locked(r)) {
            if (term_at_locked(r, idx) == t) { free(data); continue; }
            log_truncate_from_locked(r, idx);
        }
        if (idx != last_index_locked(r) + 1) {
            free(data);
            sb_printf(out, "{\"ok\":1,\"term\":%lld,\"success\":0,\"match\":0,\"conflict\":%lld}", r->term, last_index_locked(r) + 1);
            return;
        }
        long long rc = log_append_locked(r, t, (const char *)data, (int)dl);
        free(data);
        if (rc < 0) {
            sb_printf(out, "{\"ok\":1,\"term\":%lld,\"success\":0,\"match\":0,\"conflict\":%lld}", r->term, last_index_locked(r) + 1);
            return;
        }
    }
    long long lc = j_int(j_get(req, "commit"), 0);
    if (lc > r->commit_index) {
        long long newc = lc < last_index_locked(r) ? lc : last_index_locked(r);
        if (newc > r->commit_index) {
            r->commit_index = newc;
            persist_meta_locked(r);
            apply_committed_locked(r);
        }
    }
    sb_printf(out, "{\"ok\":1,\"term\":%lld,\"success\":1,\"match\":%lld,\"conflict\":0}", r->term, last_index_locked(r));
}

typedef struct { oar *r; int fd; } conn_arg;

static void *conn_thread(void *varg) {
    conn_arg *ca = varg;
    oar *r = ca->r; int fd = ca->fd; free(ca);
    sock_set_timeout(fd, 2000);
    pthread_mutex_lock(&r->mu);
    r->active_conns++;
    pthread_mutex_unlock(&r->mu);
    for (;;) {
        char *line = sock_read_line(fd, 16u * 1024 * 1024);
        if (!line) break;
        sb out; sb_init(&out);
        jval *req = json_parse(line);
        free(line);
        if (!req) {
            sb_puts(&out, "{\"ok\":0,\"err\":\"bad json\"}");
        } else {
            const char *sec = j_str(j_get(req, "secret"), "");
            const char *want = r->secret ? r->secret : "";
            int auth_ok = (want[0] == 0) || (strcmp(sec, want) == 0);
            if (!auth_ok) {
                sb_puts(&out, "{\"ok\":0,\"err\":\"secret\"}");
            } else {
                const char *op = j_str(j_get(req, "op"), "");
                pthread_mutex_lock(&r->mu);
                if (!strcmp(op, "rv")) handle_rv(r, req, &out);
                else if (!strcmp(op, "ae")) handle_ae(r, req, &out);
                else sb_puts(&out, "{\"ok\":0,\"err\":\"op\"}");
                pthread_mutex_unlock(&r->mu);
            }
            json_free(req);
        }
        sb_putc(&out, '\n');
        int wrc = sock_write_all(fd, out.s, out.len);
        sb_free(&out);
        if (wrc != 0) break;
    }
    close(fd);
    pthread_mutex_lock(&r->mu);
    r->active_conns--;
    pthread_cond_broadcast(&r->cv);
    pthread_mutex_unlock(&r->mu);
    return NULL;
}

static void *accept_thread(void *arg) {
    oar *r = arg;
    for (;;) {
        int fd = accept(r->listen_fd, NULL, NULL);
        if (fd < 0) {
            if (errno == EINTR) continue;
            break;
        }
        conn_arg *ca = xmalloc(sizeof(*ca));
        ca->r = r; ca->fd = fd;
        pthread_t t;
        if (pthread_create(&t, NULL, conn_thread, ca) != 0) { close(fd); free(ca); }
        else pthread_detach(t);
    }
    return NULL;
}

/* ---------- election / replication ---------- */
static void become_leader_locked(oar *r) {
    r->role = OAR_LEADER;
    r->leader_id = r->self_id;
    long long ni = last_index_locked(r) + 1;
    for (int p = 0; p < r->n_nodes; p++) { r->next_index[p] = ni; r->match_index[p] = 0; }
    r->heartbeat_due = 0;
    const char *noop = "{\"op\":\"noop\"}";
    log_append_locked(r, r->term, noop, (int)strlen(noop));
    olog(r, "becomes LEADER term=%lld", r->term);
    pthread_cond_broadcast(&r->cv);
}

static void start_election(oar *r) {
    pthread_mutex_lock(&r->mu);
    if (r->stop || r->role == OAR_LEADER) { pthread_mutex_unlock(&r->mu); return; }
    if (now_mono_ms() < r->election_deadline) { pthread_mutex_unlock(&r->mu); return; }
    r->role = OAR_CANDIDATE;
    r->term++;
    r->voted_for = r->self_id;
    r->leader_id = -1;
    persist_meta_locked(r);
    reset_election_deadline_locked(r);
    long long myterm = r->term;
    long long lidx = last_index_locked(r);
    long long lterm = term_at_locked(r, lidx);
    int votes = 1;
    int n = r->n_nodes;
    olog(r, "start election term=%lld", myterm);
    pthread_mutex_unlock(&r->mu);

    for (int p = 0; p < n; p++) {
        if (p == r->self_idx) continue;
        if (r->stop) return;
        sb req; sb_init(&req);
        sb_printf(&req, "{\"op\":\"rv\",\"term\":%lld,\"cand\":%d,\"lidx\":%lld,\"lterm\":%lld,\"secret\":",
                  myterm, r->self_id, lidx, lterm);
        sb_json_str(&req, r->secret ? r->secret : "", strlen(r->secret ? r->secret : ""));
        sb_putc(&req, '}');
        jval *resp = rpc_call(r, p, &req);
        sb_free(&req);
        if (!resp) continue;
        long long rt = j_int(j_get(resp, "term"), 0);
        int granted = j_bool(j_get(resp, "granted"), 0);
        pthread_mutex_lock(&r->mu);
        if (rt > r->term) { step_down_locked(r, rt, 1); pthread_mutex_unlock(&r->mu); json_free(resp); return; }
        if (r->role == OAR_CANDIDATE && r->term == myterm && granted) {
            votes++;
            if (votes * 2 > n) { become_leader_locked(r); pthread_mutex_unlock(&r->mu); json_free(resp); return; }
        }
        pthread_mutex_unlock(&r->mu);
        json_free(resp);
    }
}

static void replicate_peer(oar *r, int p) {
    pthread_mutex_lock(&r->mu);
    if (r->role != OAR_LEADER || p == r->self_idx) { pthread_mutex_unlock(&r->mu); return; }
    long long myterm = r->term;
    long long next = r->next_index[p] < 1 ? 1 : r->next_index[p];
    long long last = last_index_locked(r);
    if (next > last + 1) next = last + 1;
    long long prev = next - 1;
    long long prevterm = prev > 0 ? term_at_locked(r, prev) : 0;
    if (prev > 0 && prevterm < 0) { r->next_index[p] = last + 1; pthread_mutex_unlock(&r->mu); return; }
    sb req; sb_init(&req);
    sb_printf(&req, "{\"op\":\"ae\",\"term\":%lld,\"leader\":%d,\"pidx\":%lld,\"pterm\":%lld,\"commit\":%lld,\"e\":[",
              myterm, r->self_id, prev, prevterm, r->commit_index);
    int cnt = 0;
    for (long long i = next; i <= last && cnt < 128; i++, cnt++) {
        struct log_ent *e = &r->log[i - r->log_base];
        char *b64 = base64_encode((unsigned char *)e->data, (size_t)e->len);
        if (cnt) sb_putc(&req, ',');
        sb_printf(&req, "{\"i\":%lld,\"t\":%lld,\"d\":\"%s\"}", i, e->term, b64);
        free(b64);
    }
    sb_printf(&req, "],\"secret\":");
    sb_json_str(&req, r->secret ? r->secret : "", strlen(r->secret ? r->secret : ""));
    sb_putc(&req, '}');
    pthread_mutex_unlock(&r->mu);

    jval *resp = rpc_call(r, p, &req);
    sb_free(&req);
    if (!resp) return;
    long long rt = j_int(j_get(resp, "term"), 0);
    int ok = j_bool(j_get(resp, "success"), 0);
    long long match = j_int(j_get(resp, "match"), prev);
    long long conflict = j_int(j_get(resp, "conflict"), 0);
    pthread_mutex_lock(&r->mu);
    if (rt > r->term) { step_down_locked(r, rt, 1); pthread_mutex_unlock(&r->mu); json_free(resp); return; }
    if (r->role != OAR_LEADER || r->term != myterm) { pthread_mutex_unlock(&r->mu); json_free(resp); return; }
    if (ok) {
        if (match > r->match_index[p]) r->match_index[p] = match;
        if (r->match_index[p] > last_index_locked(r)) r->match_index[p] = last_index_locked(r);
        r->next_index[p] = r->match_index[p] + 1;
        advance_commit_locked(r);
    } else {
        long long nn = r->next_index[p] - 1;
        if (conflict > 0 && conflict < nn) nn = conflict;
        if (nn < 1) nn = 1;
        r->next_index[p] = nn;
    }
    pthread_mutex_unlock(&r->mu);
    json_free(resp);
}

static void wait_until_locked(oar *r, long long deadline_mono) {
    struct timespec ts; clock_gettime(CLOCK_REALTIME, &ts);
    long long delta = deadline_mono - now_mono_ms();
    if (delta < 0) delta = 0;
    ts.tv_sec += delta / 1000;
    ts.tv_nsec += (long)((delta % 1000) * 1000000L);
    if (ts.tv_nsec >= 1000000000L) { ts.tv_sec++; ts.tv_nsec -= 1000000000L; }
    pthread_cond_timedwait(&r->cv, &r->mu, &ts);
}

static void *raft_thread(void *arg) {
    oar *r = arg;
    pthread_mutex_lock(&r->mu);
    while (!r->stop) {
        long long now = now_mono_ms();
        if (r->role == OAR_LEADER) {
            if (now >= r->heartbeat_due) {
                r->heartbeat_due = now + 150;
                int n = r->n_nodes;
                pthread_mutex_unlock(&r->mu);
                for (int p = 0; p < n; p++) {
                    if (r->stop) break;
                    if (p != r->self_idx) replicate_peer(r, p);
                }
                pthread_mutex_lock(&r->mu);
                continue;
            }
        } else if (now >= r->election_deadline) {
            pthread_mutex_unlock(&r->mu);
            start_election(r);
            pthread_mutex_lock(&r->mu);
            continue;
        }
        long long dl = (r->role == OAR_LEADER) ? r->heartbeat_due : r->election_deadline;
        long long cap = now_mono_ms() + 25;
        if (dl > cap) dl = cap;
        wait_until_locked(r, dl);
    }
    pthread_mutex_unlock(&r->mu);
    return NULL;
}

/* ---------- public API ---------- */
oar *oar_new(int self_id, const oar_node *nodes, int n_nodes, oar_store *store, const char *secret) {
    if (!store || n_nodes <= 0) return NULL;
    oar *r = xcalloc(1, sizeof(*r));
    r->self_id = self_id; r->self_idx = -1; r->n_nodes = n_nodes;
    r->nodes = xcalloc((size_t)n_nodes, sizeof(oar_node));
    for (int i = 0; i < n_nodes; i++) {
        r->nodes[i].id = nodes[i].id;
        r->nodes[i].raft_addr = xstrdup(nodes[i].raft_addr ? nodes[i].raft_addr : "");
        r->nodes[i].http_addr = nodes[i].http_addr ? xstrdup(nodes[i].http_addr) : NULL;
        if (nodes[i].id == self_id) r->self_idx = i;
    }
    if (r->self_idx < 0) { oar_free(r); return NULL; }
    r->secret = xstrdup(secret ? secret : "");
    r->store = store;
    r->log_base = 1;
    pthread_mutex_init(&r->mu, NULL);
    pthread_cond_init(&r->cv, NULL);
    r->role = OAR_FOLLOWER;
    r->leader_id = -1;
    r->rng = (uint64_t)now_mono_ms() * 6364136223846793005ULL ^ ((uint64_t)getpid() << 32) ^ (uint64_t)self_id;
    r->next_index = xcalloc((size_t)n_nodes, sizeof(long long));
    r->match_index = xcalloc((size_t)n_nodes, sizeof(long long));
    r->listen_fd = -1;

    /* load metadata */
    void *raw = NULL; size_t rawlen = 0;
    int grc = oar_store_get(store, "meta", &raw, &rawlen);
    if (grc < 0) { fprintf(stderr, "[oar] load meta failed\n"); oar_free(r); return NULL; }
    if (grc == 1) {
        jval *m = json_parse((const char *)raw);
        free(raw);
        if (!m) { fprintf(stderr, "[oar] corrupt meta\n"); oar_free(r); return NULL; }
        r->term = j_int(j_get(m, "term"), 0);
        r->voted_for = (int)j_int(j_get(m, "vote"), 0);
        r->commit_index = j_int(j_get(m, "commit"), 0);
        json_free(m);
    }
    /* load log sequentially starting at index 1 */
    for (long long i = 1;; i++) {
        char key[64]; log_key(i, key, sizeof(key));
        void *buf = NULL; size_t blen = 0;
        int rc = oar_store_get(store, key, &buf, &blen);
        if (rc == 0) break;
        if (rc < 0 || blen < 12) { fprintf(stderr, "[oar] load log %lld failed\n", i); free(buf); oar_free(r); return NULL; }
        uint64_t t = 0; uint32_t dl = 0;
        for (int k = 0; k < 8; k++) t |= ((uint64_t)((unsigned char *)buf)[k]) << (8 * k);
        for (int k = 0; k < 4; k++) dl |= ((uint32_t)((unsigned char *)buf)[8 + k]) << (8 * k);
        if (blen != 12 + (size_t)dl) { fprintf(stderr, "[oar] corrupt log %lld\n", i); free(buf); oar_free(r); return NULL; }
        if (r->log_len == r->log_cap) {
            r->log_cap = r->log_cap ? r->log_cap * 2 : 64;
            r->log = xrealloc(r->log, sizeof(struct log_ent) * (size_t)r->log_cap);
        }
        struct log_ent *e = &r->log[r->log_len++];
        e->term = (long long)t;
        e->data = xmalloc((size_t)dl + 1);
        memcpy(e->data, (char *)buf + 12, dl);
        e->data[dl] = 0;
        e->len = (int)dl;
        free(buf);
    }
    if (r->commit_index > last_index_locked(r)) r->commit_index = last_index_locked(r);
    reset_election_deadline_locked(r);
    return r;
}

void oar_set_apply(oar *r, oar_apply_fn cb, void *arg) {
    pthread_mutex_lock(&r->mu);
    r->apply_cb = cb; r->apply_arg = arg;
    pthread_mutex_unlock(&r->mu);
}

int oar_start(oar *r) {
    pthread_mutex_lock(&r->mu);
    if (r->started) { pthread_mutex_unlock(&r->mu); return 0; }
    /* replay committed entries before serving */
    apply_committed_locked(r);
    pthread_mutex_unlock(&r->mu);

    char host[256]; int port = 0;
    if (split_hostport(r->nodes[r->self_idx].raft_addr, host, sizeof(host), &port) != 0) return -1;
    int s = socket(AF_INET, SOCK_STREAM, 0);
    if (s < 0) return -1;
    int one = 1; setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));
    struct sockaddr_in a; memset(&a, 0, sizeof(a));
    a.sin_family = AF_INET; a.sin_addr.s_addr = htonl(INADDR_ANY); a.sin_port = htons((uint16_t)port);
    if (bind(s, (struct sockaddr *)&a, sizeof(a)) != 0) { fprintf(stderr, "[oar] bind :%d failed: %s\n", port, strerror(errno)); close(s); return -1; }
    if (listen(s, 64) != 0) { close(s); return -1; }
    pthread_mutex_lock(&r->mu);
    r->listen_fd = s;
    r->started = 1;
    r->stop = 0;
    pthread_mutex_unlock(&r->mu);
    if (pthread_create(&r->accept_tid, NULL, accept_thread, r) != 0) return -1;
    if (pthread_create(&r->raft_tid, NULL, raft_thread, r) != 0) return -1;
    return 0;
}

void oar_stop(oar *r) {
    if (!r) return;
    pthread_mutex_lock(&r->mu);
    if (!r->started) { pthread_mutex_unlock(&r->mu); return; }
    r->stop = 1;
    int fd = r->listen_fd;
    pthread_cond_broadcast(&r->cv);
    pthread_mutex_unlock(&r->mu);
    if (fd >= 0) shutdown(fd, SHUT_RDWR);
    pthread_join(r->raft_tid, NULL);
    pthread_join(r->accept_tid, NULL);
    pthread_mutex_lock(&r->mu);
    long long deadline = now_mono_ms() + 3000;
    while (r->active_conns > 0 && now_mono_ms() < deadline) wait_until_locked(r, deadline);
    pthread_mutex_unlock(&r->mu);
    pthread_mutex_lock(&r->mu);
    if (r->listen_fd >= 0) { close(r->listen_fd); r->listen_fd = -1; }
    r->started = 0;
    pthread_mutex_unlock(&r->mu);
}

void oar_free(oar *r) {
    if (!r) return;
    for (long long i = 0; i < r->log_len; i++) free(r->log[i].data);
    free(r->log);
    for (int i = 0; i < r->n_nodes; i++) { free((char *)r->nodes[i].raft_addr); free((char *)r->nodes[i].http_addr); }
    free(r->nodes);
    free(r->secret);
    free(r->next_index); free(r->match_index);
    pthread_mutex_destroy(&r->mu);
    pthread_cond_destroy(&r->cv);
    free(r);
}

long long oar_propose(oar *r, const char *data, int len, int timeout_ms) {
    pthread_mutex_lock(&r->mu);
    if (r->role != OAR_LEADER) { pthread_mutex_unlock(&r->mu); return -1; }
    long long myterm = r->term;
    long long idx = log_append_locked(r, myterm, data, len);
    if (idx < 0) { pthread_mutex_unlock(&r->mu); return -2; }
    r->heartbeat_due = 0;
    pthread_cond_broadcast(&r->cv);
    long long deadline = now_mono_ms() + timeout_ms;
    int result = 0;
    while (r->last_applied < idx) {
        if (r->term != myterm || r->role != OAR_LEADER) { result = -3; break; }
        long long now = now_mono_ms();
        if (now >= deadline) { result = -4; break; }
        wait_until_locked(r, now + 25 < deadline ? now + 25 : deadline);
    }
    pthread_mutex_unlock(&r->mu);
    return result == 0 ? idx : result;
}

oar_role oar_role_of(oar *r) { pthread_mutex_lock(&r->mu); oar_role v = r->role; pthread_mutex_unlock(&r->mu); return v; }
int oar_is_leader(oar *r) { return oar_role_of(r) == OAR_LEADER; }
int oar_leader_id(oar *r) { pthread_mutex_lock(&r->mu); int v = r->leader_id; pthread_mutex_unlock(&r->mu); return v; }
long long oar_term(oar *r) { pthread_mutex_lock(&r->mu); long long v = r->term; pthread_mutex_unlock(&r->mu); return v; }
long long oar_commit_index(oar *r) { pthread_mutex_lock(&r->mu); long long v = r->commit_index; pthread_mutex_unlock(&r->mu); return v; }
long long oar_last_index(oar *r) { pthread_mutex_lock(&r->mu); long long v = last_index_locked(r); pthread_mutex_unlock(&r->mu); return v; }
const char *oar_leader_http(oar *r) {
    pthread_mutex_lock(&r->mu);
    int lid = r->leader_id;
    const char *res = "";
    for (int i = 0; i < r->n_nodes; i++) if (r->nodes[i].id == lid && r->nodes[i].http_addr) res = r->nodes[i].http_addr;
    pthread_mutex_unlock(&r->mu);
    return res;
}
const char *oar_self_http(oar *r) {
    return r->nodes[r->self_idx].http_addr ? r->nodes[r->self_idx].http_addr : "";
}
int oar_wait_leader(oar *r, int timeout_ms) {
    pthread_mutex_lock(&r->mu);
    long long deadline = now_mono_ms() + timeout_ms;
    while (r->leader_id <= 0 && !r->stop) {
        long long now = now_mono_ms();
        if (now >= deadline) break;
        wait_until_locked(r, now + 50 < deadline ? now + 50 : deadline);
    }
    int ok = r->leader_id > 0;
    pthread_mutex_unlock(&r->mu);
    return ok;
}
