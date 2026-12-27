/* Production raft runtime: threads + mTLS TCP transport + object store.
 * The consensus algorithm lives in raft_core.c; this file only moves bytes,
 * drives ticks and persists objects. */
#define _GNU_SOURCE
#include "raft.h"
#include "raft_internal.h"
#include "tls.h"
#include "util.h"
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <errno.h>
#include <time.h>
#include <signal.h>
#include <fcntl.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <arpa/inet.h>

#define RT_MAX_NODES 64
#define RT_MAX_FRAME (256u * 1024u * 1024u)

typedef struct out_frame { int to_id; size_t len; unsigned char *data; struct out_frame *next; } out_frame;
typedef struct rt_conn_arg { raft_runtime *rt; int fd; } rt_conn_arg;

struct raft_runtime {
    raft *core;
    raft_rt_config cfg;
    char **node_raft_addrs;
    char **node_http_addrs;
    rstore *store;
    tls_ctx *srv_ctx, *cli_ctx;
    pthread_mutex_t mu;
    pthread_cond_t cv;
    int stop;
    int listen_fd;
    pthread_t accept_tid, tick_tid, io_tid;
    int threads_started;
    int active_conns;
    tls_conn *active[128];
    pthread_mutex_t qmu;
    pthread_cond_t qcv;
    out_frame *out_head, *out_tail;
    tls_conn *peer_conns[RT_MAX_NODES];
    tls_conn *reply_conn; /* protected by mu: non-NULL while handling an inbound request */
    void (*app_apply)(void *ctx, long long, long long, const void *, size_t);
    int (*app_snapshot)(void *ctx, void **, size_t *);
    int (*app_restore)(void *ctx, const void *, size_t);
    void *app_ctx;
};

static char **split_addr(const char *addr, int *port) {
    const char *c = strrchr(addr, ':');
    if (!c) return NULL;
    *port = atoi(c + 1);
    char **host = xmalloc(sizeof(char *));
    *host = xstrndup(addr, (size_t)(c - addr));
    return host;
}
static int rt_peer_idx(raft_runtime *rt, int id) {
    for (int i = 0; i < rt->cfg.n_nodes; i++) if (rt->cfg.nodes[i].id == id) return i;
    return -1;
}
static int parse_node_cn(const char *cn, int *out_id) {
    if (!cn || strncmp(cn, "node-", 5) != 0) return 0;
    const char *p = cn + 5;
    if (*p < '1' || *p > '9') return 0;
    long v = 0;
    for (; *p; p++) {
        if (*p < '0' || *p > '9') return 0;
        v = v * 10 + (*p - '0');
        if (v > 1000000) return 0;
    }
    *out_id = (int)v;
    return 1;
}
static int tls_read_exact(tls_conn *c, void *buf, size_t n) {
    unsigned char *p = buf;
    while (n > 0) {
        ssize_t r = tls_read(c, p, n);
        if (r <= 0) return -1;
        p += r; n -= (size_t)r;
    }
    return 0;
}
/* framed I/O: [u32 len LE][payload] */
static int tls_write_frame(tls_conn *c, const void *payload, size_t len) {
    if (len > RT_MAX_FRAME) return -1;
    unsigned char h[4] = { (unsigned char)len, (unsigned char)(len >> 8), (unsigned char)(len >> 16), (unsigned char)(len >> 24) };
    if (tls_write_all(c, h, 4) != 0) return -1;
    return tls_write_all(c, payload, len);
}
static unsigned char *tls_read_frame(tls_conn *c, size_t *len_out) {
    unsigned char h[4];
    if (tls_read_exact(c, h, 4) != 0) return NULL;
    size_t len = (size_t)h[0] | ((size_t)h[1] << 8) | ((size_t)h[2] << 16) | ((size_t)h[3] << 24);
    if (len == 0 || len > RT_MAX_FRAME) return NULL;
    unsigned char *buf = xmalloc(len);
    if (tls_read_exact(c, buf, len) != 0) { free(buf); return NULL; }
    *len_out = len;
    return buf;
}

/* ---------- raft ops (called under rt->mu) ---------- */
static void rt_send(void *ctx, int to_id, const void *frame, size_t len) {
    raft_runtime *rt = ctx;
    if (rt->reply_conn) {
        tls_set_timeout(rt->reply_conn, 2000);
        tls_write_frame(rt->reply_conn, frame, len);
        return;
    }
    out_frame *f = xmalloc(sizeof(*f));
    f->to_id = to_id; f->len = len; f->data = xmalloc(len); f->next = NULL;
    memcpy(f->data, frame, len);
    pthread_mutex_lock(&rt->qmu);
    if (rt->stop) { pthread_mutex_unlock(&rt->qmu); free(f->data); free(f); return; }
    if (rt->out_tail) rt->out_tail->next = f; else rt->out_head = f;
    rt->out_tail = f;
    pthread_cond_signal(&rt->qcv);
    pthread_mutex_unlock(&rt->qmu);
}
static int rt_store_put(void *ctx, const char *key, const void *data, size_t len) {
    raft_runtime *rt = ctx; return rstore_put(rt->store, key, data, len);
}
static int rt_store_get(void *ctx, const char *key, void **out, size_t *out_len) {
    raft_runtime *rt = ctx; return rstore_get(rt->store, key, out, out_len);
}
static int rt_store_del(void *ctx, const char *key) {
    raft_runtime *rt = ctx; return rstore_del(rt->store, key);
}
static void rt_apply(void *ctx, long long index, long long term, const void *data, size_t len) {
    raft_runtime *rt = ctx;
    if (rt->app_apply) rt->app_apply(rt->app_ctx, index, term, data, len);
    pthread_cond_broadcast(&rt->cv);
}
static int rt_snapshot(void *ctx, void **out, size_t *len) {
    raft_runtime *rt = ctx;
    return rt->app_snapshot ? rt->app_snapshot(rt->app_ctx, out, len) : 1;
}
static int rt_restore(void *ctx, const void *data, size_t len) {
    raft_runtime *rt = ctx;
    return rt->app_restore ? rt->app_restore(rt->app_ctx, data, len) : 0;
}

/* ---------- accept + inbound connections ---------- */
static void active_add(raft_runtime *rt, tls_conn *c) {
    pthread_mutex_lock(&rt->mu);
    for (int i = 0; i < 128; i++) if (!rt->active[i]) { rt->active[i] = c; break; }
    rt->active_conns++;
    pthread_mutex_unlock(&rt->mu);
}
static void active_remove(raft_runtime *rt, tls_conn *c) {
    pthread_mutex_lock(&rt->mu);
    for (int i = 0; i < 128; i++) if (rt->active[i] == c) { rt->active[i] = NULL; break; }
    rt->active_conns--;
    pthread_mutex_unlock(&rt->mu);
}
static void *rt_conn_thread(void *arg) {
    rt_conn_arg *ca = arg;
    raft_runtime *rt = ca->rt; int fd = ca->fd; free(ca);
    char cn[128] = {0};
    tls_conn *conn = tls_accept(rt->srv_ctx, fd, cn, sizeof(cn), 3000);
    if (!conn) { close(fd); return NULL; }
    int from_id = 0;
    if (!parse_node_cn(cn, &from_id) || from_id == rt->cfg.self_id || rt_peer_idx(rt, from_id) < 0) {
        tls_close(conn);
        return NULL;
    }
    active_add(rt, conn);
    tls_set_timeout(conn, 120000);
    for (;;) {
        size_t len = 0;
        unsigned char *frame = tls_read_frame(conn, &len);
        if (!frame) break;
        pthread_mutex_lock(&rt->mu);
        if (!rt->stop) {
            rt->reply_conn = conn;
            raft_recv(rt->core, from_id, frame, len, (uint64_t)now_mono_ms());
            rt->reply_conn = NULL;
        }
        pthread_mutex_unlock(&rt->mu);
        free(frame);
    }
    active_remove(rt, conn);
    tls_close(conn);
    return NULL;
}
static void *rt_accept_thread(void *arg) {
    raft_runtime *rt = arg;
    for (;;) {
        int fd = accept(rt->listen_fd, NULL, NULL);
        if (fd < 0) { if (errno == EINTR) continue; break; }
        int one = 1; setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
        rt_conn_arg *ca = xmalloc(sizeof(*ca));
        ca->rt = rt; ca->fd = fd;
        pthread_t t;
        if (pthread_create(&t, NULL, rt_conn_thread, ca) != 0) { close(fd); free(ca); }
        else pthread_detach(t);
    }
    return NULL;
}

/* ---------- outbound io thread ---------- */
static tls_conn *peer_connect(raft_runtime *rt, int pi) {
    const char *addr = rt->cfg.nodes[pi].raft_addr;
    char **host = NULL; int port = 0;
    host = split_addr(addr, &port);
    if (!host) return NULL;
    char expect[64]; snprintf(expect, sizeof(expect), "node-%d", rt->cfg.nodes[pi].id);
    tls_conn *c = tls_connect(rt->cli_ctx, *host, port, expect, 500);
    free(*host); free(host);
    return c;
}
static void *rt_io_thread(void *arg) {
    raft_runtime *rt = arg;
    for (;;) {
        pthread_mutex_lock(&rt->qmu);
        while (!rt->stop && !rt->out_head) {
            struct timespec ts; clock_gettime(CLOCK_REALTIME, &ts);
            ts.tv_nsec += 100 * 1000000L;
            if (ts.tv_nsec >= 1000000000L) { ts.tv_sec++; ts.tv_nsec -= 1000000000L; }
            pthread_cond_timedwait(&rt->qcv, &rt->qmu, &ts);
        }
        if (rt->stop) { pthread_mutex_unlock(&rt->qmu); break; }
        out_frame *f = rt->out_head;
        rt->out_head = f->next;
        if (!rt->out_head) rt->out_tail = NULL;
        pthread_mutex_unlock(&rt->qmu);
        int pi = rt_peer_idx(rt, f->to_id);
        if (pi >= 0) {
            tls_conn *c = rt->peer_conns[pi];
            if (!c) { c = peer_connect(rt, pi); rt->peer_conns[pi] = c; }
            int ok = 0;
            if (c) {
                /* Snapshot frames carry the whole mailbox state (tens of MB);
                 * give large frames a longer write/read budget than heartbeats. */
                tls_set_timeout(c, f->len > (1u << 20) ? 120000 : 800);
                if (tls_write_frame(c, f->data, f->len) == 0) {
                    size_t rlen = 0;
                    unsigned char *resp = tls_read_frame(c, &rlen);
                    if (resp) {
                        pthread_mutex_lock(&rt->mu);
                        if (!rt->stop) {
                            rt->reply_conn = NULL;
                            raft_recv(rt->core, f->to_id, resp, rlen, (uint64_t)now_mono_ms());
                        }
                        pthread_mutex_unlock(&rt->mu);
                        free(resp);
                        ok = 1;
                    }
                }
            }
            if (!ok) { if (rt->peer_conns[pi]) { tls_close(rt->peer_conns[pi]); rt->peer_conns[pi] = NULL; } }
        }
        free(f->data); free(f);
    }
    return NULL;
}

/* ---------- tick thread ---------- */
static void *rt_tick_thread(void *arg) {
    raft_runtime *rt = arg;
    pthread_mutex_lock(&rt->mu);
    while (!rt->stop) {
        raft_tick(rt->core, (uint64_t)now_mono_ms());
        struct timespec ts; clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_nsec += 10 * 1000000L;
        if (ts.tv_nsec >= 1000000000L) { ts.tv_sec++; ts.tv_nsec -= 1000000000L; }
        pthread_cond_timedwait(&rt->cv, &rt->mu, &ts);
    }
    pthread_mutex_unlock(&rt->mu);
    return NULL;
}

/* ---------- public runtime API ---------- */
raft_runtime *raft_rt_start(const raft_rt_config *cfg) {
    if (!cfg || cfg->n_nodes <= 0 || cfg->n_nodes > RT_MAX_NODES) return NULL;
    signal(SIGPIPE, SIG_IGN);
    raft_runtime *rt = xcalloc(1, sizeof(*rt));
    rt->cfg = *cfg;
    pthread_mutex_init(&rt->mu, NULL);
    pthread_cond_init(&rt->cv, NULL);
    pthread_mutex_init(&rt->qmu, NULL);
    pthread_cond_init(&rt->qcv, NULL);
    rt->listen_fd = -1;
    rt->app_apply = cfg->app.apply; rt->app_snapshot = cfg->app.snapshot; rt->app_restore = cfg->app.restore; rt->app_ctx = cfg->app.ctx;

    rt->node_raft_addrs = xcalloc((size_t)cfg->n_nodes, sizeof(char *));
    rt->node_http_addrs = xcalloc((size_t)cfg->n_nodes, sizeof(char *));
    raft_node *nodes = xcalloc((size_t)cfg->n_nodes, sizeof(raft_node));
    for (int i = 0; i < cfg->n_nodes; i++) {
        rt->node_raft_addrs[i] = xstrdup(cfg->nodes[i].raft_addr ? cfg->nodes[i].raft_addr : "");
        rt->node_http_addrs[i] = xstrdup(cfg->nodes[i].http_addr ? cfg->nodes[i].http_addr : "");
        nodes[i].id = cfg->nodes[i].id;
        nodes[i].raft_addr = rt->node_raft_addrs[i];
        nodes[i].http_addr = rt->node_http_addrs[i];
    }
    if (!strcmp(cfg->store_kind ? cfg->store_kind : "file", "ostore"))
        rt->store = rstore_ostore(cfg->ostore_url, cfg->ostore_token, cfg->ostore_prefix);
    else rt->store = rstore_file(cfg->data_dir ? cfg->data_dir : "/var/lib/relay");

    if (!cfg->tls_ca || !cfg->tls_cert || !cfg->tls_key) { fprintf(stderr, "[raft-rt] mTLS certs required\n"); free(nodes); return NULL; }
    rt->srv_ctx = tls_ctx_server(cfg->tls_ca, cfg->tls_cert, cfg->tls_key);
    rt->cli_ctx = tls_ctx_client(cfg->tls_ca, cfg->tls_cert, cfg->tls_key);
    if (!rt->srv_ctx || !rt->cli_ctx) { fprintf(stderr, "[raft-rt] tls ctx failed\n"); free(nodes); return NULL; }

    raft_ops ops = { .ctx = rt, .send = rt_send, .store_put = rt_store_put, .store_get = rt_store_get,
                     .store_del = rt_store_del, .apply = rt_apply, .snapshot = rt_snapshot, .restore = rt_restore };
    raft_config rcfg = { .election_min_ms = 1800, .election_max_ms = 3600, .heartbeat_ms = 300, .rpc_timeout_ms = 1000,
                         .snapshot_entries = cfg->snapshot_entries, .seed = (uint64_t)now_mono_ms() ^ ((uint64_t)getpid() << 32) ^ (uint64_t)cfg->self_id,
                         .verbose = cfg->verbose };
    rt->core = raft_new(cfg->self_id, nodes, cfg->n_nodes, &ops, &rcfg);
    free(nodes);
    if (!rt->core) { fprintf(stderr, "[raft-rt] raft_new failed\n"); return NULL; }
    pthread_mutex_lock(&rt->mu);
    int lrc = raft_load(rt->core);
    pthread_mutex_unlock(&rt->mu);
    if (lrc != 0) { fprintf(stderr, "[raft-rt] raft_load failed\n"); return NULL; }

    /* listen socket */
    const char *addr = cfg->listen ? cfg->listen : "0.0.0.0:9790";
    const char *c = strrchr(addr, ':');
    int port = c ? atoi(c + 1) : 9790;
    int s = socket(AF_INET, SOCK_STREAM, 0);
    if (s < 0) return NULL;
    int one = 1; setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));
    struct sockaddr_in a; memset(&a, 0, sizeof(a));
    a.sin_family = AF_INET; a.sin_addr.s_addr = htonl(INADDR_ANY); a.sin_port = htons((uint16_t)port);
    if (c && c > addr) {
        char host[128]; size_t n = (size_t)(c - addr);
        if (n < sizeof(host)) {
            memcpy(host, addr, n); host[n] = 0;
            if (inet_pton(AF_INET, host, &a.sin_addr) != 1) a.sin_addr.s_addr = htonl(INADDR_ANY);
        }
    }
    if (bind(s, (struct sockaddr *)&a, sizeof(a)) != 0) { fprintf(stderr, "[raft-rt] bind :%d failed: %s\n", port, strerror(errno)); close(s); return NULL; }
    if (listen(s, 64) != 0) { close(s); return NULL; }
    rt->listen_fd = s;
    rt->stop = 0;
    if (pthread_create(&rt->accept_tid, NULL, rt_accept_thread, rt) != 0) return NULL;
    if (pthread_create(&rt->tick_tid, NULL, rt_tick_thread, rt) != 0) return NULL;
    if (pthread_create(&rt->io_tid, NULL, rt_io_thread, rt) != 0) return NULL;
    rt->threads_started = 1;
    return rt;
}

void raft_rt_stop(raft_runtime *rt) {
    if (!rt || !rt->threads_started) return;
    pthread_mutex_lock(&rt->mu);
    rt->stop = 1;
    for (int i = 0; i < 128; i++) if (rt->active[i]) tls_interrupt(rt->active[i]);
    pthread_cond_broadcast(&rt->cv);
    pthread_mutex_unlock(&rt->mu);
    pthread_mutex_lock(&rt->qmu);
    pthread_cond_broadcast(&rt->qcv);
    pthread_mutex_unlock(&rt->qmu);
    if (rt->listen_fd >= 0) shutdown(rt->listen_fd, SHUT_RDWR);
    pthread_join(rt->accept_tid, NULL);
    pthread_join(rt->tick_tid, NULL);
    pthread_join(rt->io_tid, NULL);
    /* wait for inbound conn threads to retire */
    long long deadline = now_mono_ms() + 2000;
    pthread_mutex_lock(&rt->mu);
    while (rt->active_conns > 0 && now_mono_ms() < deadline) {
        struct timespec ts; clock_gettime(CLOCK_REALTIME, &ts); ts.tv_nsec += 50 * 1000000L;
        if (ts.tv_nsec >= 1000000000L) { ts.tv_sec++; ts.tv_nsec -= 1000000000L; }
        pthread_cond_timedwait(&rt->cv, &rt->mu, &ts);
    }
    pthread_mutex_unlock(&rt->mu);
    if (rt->listen_fd >= 0) { close(rt->listen_fd); rt->listen_fd = -1; }
    for (int i = 0; i < RT_MAX_NODES; i++) if (rt->peer_conns[i]) { tls_close(rt->peer_conns[i]); rt->peer_conns[i] = NULL; }
    rt->threads_started = 0;
}

void raft_rt_free(raft_runtime *rt) {
    if (!rt) return;
    if (rt->core) raft_free(rt->core);
    rstore_free(rt->store);
    tls_ctx_free(rt->srv_ctx); tls_ctx_free(rt->cli_ctx);
    for (int i = 0; i < rt->cfg.n_nodes; i++) { free(rt->node_raft_addrs[i]); free(rt->node_http_addrs[i]); }
    free(rt->node_raft_addrs); free(rt->node_http_addrs);
    out_frame *f = rt->out_head;
    while (f) { out_frame *n = f->next; free(f->data); free(f); f = n; }
    pthread_mutex_destroy(&rt->mu); pthread_cond_destroy(&rt->cv);
    pthread_mutex_destroy(&rt->qmu); pthread_cond_destroy(&rt->qcv);
    free(rt);
}

long long raft_rt_propose(raft_runtime *rt, const void *data, size_t len, int timeout_ms) {
    pthread_mutex_lock(&rt->mu);
    long long rc = raft_propose(rt->core, data, len, (uint64_t)now_mono_ms());
    if (rc > 0) {
        long long deadline = now_mono_ms() + timeout_ms;
        while (raft_last_applied(rt->core) < rc) {
            if (rt->stop) { rc = -3; break; }
            if (!raft_is_leader(rt->core)) { rc = -3; break; }
            long long now = now_mono_ms();
            if (now >= deadline) { rc = -4; break; }
            long long wait = deadline - now < 25 ? deadline - now : 25;
            struct timespec ts; clock_gettime(CLOCK_REALTIME, &ts);
            ts.tv_nsec += (long)(wait * 1000000L);
            if (ts.tv_nsec >= 1000000000L) { ts.tv_sec += ts.tv_nsec / 1000000000L; ts.tv_nsec %= 1000000000L; }
            pthread_cond_timedwait(&rt->cv, &rt->mu, &ts);
        }
        if (rc > 0 && raft_last_applied(rt->core) < rc) rc = -4;
    }
    pthread_mutex_unlock(&rt->mu);
    return rc;
}
int raft_rt_read_index(raft_runtime *rt, int timeout_ms) {
    long long deadline = now_mono_ms() + timeout_ms;
    for (;;) {
        pthread_mutex_lock(&rt->mu);
        long long idx = 0;
        int rc = raft_read_index(rt->core, (uint64_t)now_mono_ms(), &idx);
        pthread_mutex_unlock(&rt->mu);
        if (rc == 1) return 0;
        if (rc < 0) return -1;
        if (now_mono_ms() >= deadline) return -2;
        usleep(2000);
    }
}
int raft_rt_wait_leader(raft_runtime *rt, int timeout_ms) {
    long long deadline = now_mono_ms() + timeout_ms;
    for (;;) {
        pthread_mutex_lock(&rt->mu);
        int lid = raft_leader_id(rt->core);
        pthread_mutex_unlock(&rt->mu);
        if (lid > 0) return 1;
        if (now_mono_ms() >= deadline) return 0;
        usleep(10000);
    }
}
int raft_rt_is_leader(raft_runtime *rt) { pthread_mutex_lock(&rt->mu); int v = raft_is_leader(rt->core); pthread_mutex_unlock(&rt->mu); return v; }
int raft_rt_role(raft_runtime *rt) { pthread_mutex_lock(&rt->mu); int v = raft_role_of(rt->core); pthread_mutex_unlock(&rt->mu); return v; }
int raft_rt_leader_id(raft_runtime *rt) { pthread_mutex_lock(&rt->mu); int v = raft_leader_id(rt->core); pthread_mutex_unlock(&rt->mu); return v; }
long long raft_rt_term(raft_runtime *rt) { pthread_mutex_lock(&rt->mu); long long v = raft_term(rt->core); pthread_mutex_unlock(&rt->mu); return v; }
long long raft_rt_commit(raft_runtime *rt) { pthread_mutex_lock(&rt->mu); long long v = raft_commit(rt->core); pthread_mutex_unlock(&rt->mu); return v; }
long long raft_rt_last_index(raft_runtime *rt) { pthread_mutex_lock(&rt->mu); long long v = raft_last_index(rt->core); pthread_mutex_unlock(&rt->mu); return v; }
long long raft_rt_last_applied(raft_runtime *rt) { pthread_mutex_lock(&rt->mu); long long v = raft_last_applied(rt->core); pthread_mutex_unlock(&rt->mu); return v; }
long long raft_rt_snapshot_index(raft_runtime *rt) { pthread_mutex_lock(&rt->mu); long long v = raft_snapshot_index(rt->core); pthread_mutex_unlock(&rt->mu); return v; }
int raft_rt_has_node(raft_runtime *rt, int node_id) {
    if (!rt) return 0;
    return rt_peer_idx(rt, node_id) >= 0;
}
const char *raft_rt_leader_http(raft_runtime *rt) {
    pthread_mutex_lock(&rt->mu);
    int lid = raft_leader_id(rt->core);
    const char *res = "";
    for (int i = 0; i < rt->cfg.n_nodes; i++) if (rt->cfg.nodes[i].id == lid && rt->node_http_addrs[i][0]) res = rt->node_http_addrs[i];
    pthread_mutex_unlock(&rt->mu);
    return res;
}
const char *raft_rt_self_http(raft_runtime *rt) {
    for (int i = 0; i < rt->cfg.n_nodes; i++) if (rt->cfg.nodes[i].id == rt->cfg.self_id) return rt->node_http_addrs[i];
    return "";
}
