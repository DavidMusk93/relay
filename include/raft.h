/* raft — consensus core + production runtime for lightweight metadata.
 *
 * Deterministic core (`raft_*`): pure event-driven state machine with no
 * threads, sockets, clocks or syscalls. All effects go through raft_ops:
 * send(), store_put/get/del(), apply(), snapshot(), restore(). The same core
 * runs in production (raft_runtime), in deterministic simulation tests
 * (tests/dst_raft.c) and under Fil-C.
 *
 * Algorithms: PreVote, RequestVote, AppendEntries with batched entries and
 * fast conflict backtracking, CheckQuorum, leader ReadIndex barrier, log
 * compaction via snapshots + InstallSnapshot. Wire format is a compact
 * little-endian binary frame (magic RFT1).
 */
#ifndef RAFT_H
#define RAFT_H

#include <stddef.h>
#include <stdint.h>

typedef struct raft raft;
typedef struct raft_runtime raft_runtime;

typedef struct raft_node {
    int id;
    const char *raft_addr; /* advertised host:port */
    const char *http_addr; /* advertised host:port (runtime forwarding) */
} raft_node;

typedef struct raft_ops {
    void *ctx;
    void (*send)(void *ctx, int to_id, const void *frame, size_t len);
    int (*store_put)(void *ctx, const char *key, const void *data, size_t len);
    int (*store_get)(void *ctx, const char *key, void **out, size_t *out_len); /* 1 found, 0 missing, -1 error */
    int (*store_del)(void *ctx, const char *key);
    void (*apply)(void *ctx, long long index, long long term, const void *data, size_t len);
    int (*snapshot)(void *ctx, void **out, size_t *out_len); /* 0 ok, 1 no snapshot; malloc'd blob */
    int (*restore)(void *ctx, const void *data, size_t len); /* 0 ok */
} raft_ops;

typedef struct raft_config {
    long long election_min_ms;  /* default 800 */
    long long election_max_ms;  /* default 1600 */
    long long heartbeat_ms;     /* default 150 */
    long long rpc_timeout_ms;   /* default 500 */
    long long snapshot_entries; /* compact when applied-snapshot >= N; 0 disables */
    uint64_t seed;              /* deterministic PRNG seed */
    int verbose;
} raft_config;

typedef enum { RAFT_FOLLOWER = 0, RAFT_CANDIDATE = 1, RAFT_LEADER = 2 } raft_role;

/* ---- deterministic core ---- */
raft *raft_new(int self_id, const raft_node *nodes, int n_nodes, const raft_ops *ops, const raft_config *cfg);
void raft_free(raft *r);
/* Load meta/snapshot/log and replay committed entries through ops->apply. */
int raft_load(raft *r);
void raft_tick(raft *r, uint64_t now_ms);
void raft_recv(raft *r, int from_id, const uint8_t *frame, size_t len, uint64_t now_ms);
/* Append to leader log. >0 index on success, -1 not leader, -2 store error. */
long long raft_propose(raft *r, const void *data, size_t len, uint64_t now_ms);
/* ReadIndex barrier: 1 ready (*out_index set), 0 pending (call again), -1 not leader. */
int raft_read_index(raft *r, uint64_t now_ms, long long *out_index);
void raft_kick(raft *r, uint64_t now_ms);

int raft_id_of(raft *r);
int raft_role_of(raft *r);
int raft_is_leader(raft *r);
int raft_leader_id(raft *r);
long long raft_term(raft *r);
long long raft_commit(raft *r);
long long raft_last_index(raft *r);
long long raft_last_applied(raft *r);
long long raft_snapshot_index(raft *r);
long long raft_last_index_of(raft *r, int peer_id);
long long raft_match_index_of(raft *r, int peer_id);
const char *raft_node_http(raft *r, int id);
const char *raft_role_name(int role);
/* Optional hook invoked after each applied entry (outside anything else). */
void raft_set_apply_hook(raft *r, void (*hook)(void *arg, long long index), void *arg);

/* ---- production runtime (threads, mTLS TCP, file/ostore store) ---- */
typedef struct raft_rt_config {
    int self_id;
    const raft_node *nodes;
    int n_nodes;
    const char *store_kind;  /* "file" | "ostore" */
    const char *data_dir;
    const char *ostore_url;
    const char *ostore_token;
    const char *ostore_prefix;
    const char *listen;      /* 0.0.0.0:9790 */
    const char *tls_ca;      /* CA PEM; relay requires peer CN node-<id> */
    const char *tls_cert;    /* node certificate PEM */
    const char *tls_key;     /* node private key PEM */
    long long snapshot_entries;
    int verbose;
    /* application state machine */
    raft_ops app;            /* uses ctx + apply + snapshot + restore */
} raft_rt_config;

raft_runtime *raft_rt_start(const raft_rt_config *cfg);
void raft_rt_stop(raft_runtime *rt);
void raft_rt_free(raft_runtime *rt);
long long raft_rt_propose(raft_runtime *rt, const void *data, size_t len, int timeout_ms);
int raft_rt_read_index(raft_runtime *rt, int timeout_ms); /* 0 ok, -1 not leader, -2 timeout */
int raft_rt_wait_leader(raft_runtime *rt, int timeout_ms);
int raft_rt_is_leader(raft_runtime *rt);
int raft_rt_role(raft_runtime *rt);
int raft_rt_leader_id(raft_runtime *rt);
long long raft_rt_term(raft_runtime *rt);
long long raft_rt_commit(raft_runtime *rt);
long long raft_rt_last_index(raft_runtime *rt);
long long raft_rt_last_applied(raft_runtime *rt);
long long raft_rt_snapshot_index(raft_runtime *rt);
int raft_rt_has_node(raft_runtime *rt, int node_id);
const char *raft_rt_leader_http(raft_runtime *rt);
const char *raft_rt_self_http(raft_runtime *rt);

#endif
