/* oar — a small C Raft library with pluggable object storage (file / ostore).
 *
 * Scope: lightweight metadata consensus (small JSON commands). The log is the
 * source of truth; committed entries are applied in order via a callback.
 *
 * Guarantees: leader election, log replication, majority commit, persistence
 * through the oar_store interface. Boundary: no log compaction/snapshots in
 * v1, static membership, no PreVote (standard Raft election safety).
 */
#ifndef OAR_H
#define OAR_H

#include <stddef.h>

typedef struct oar oar;
typedef struct oar_store oar_store;

/* Pluggable persistence for small objects. All methods return 0 on success
 * (get: 1 found / 0 missing / -1 error; *out must be malloc'd). */
typedef struct oar_store_ops {
    int (*put)(void *ctx, const char *key, const void *data, size_t len);
    int (*get)(void *ctx, const char *key, void **out, size_t *out_len);
    int (*del)(void *ctx, const char *key);
    void (*destroy)(void *ctx);
} oar_store_ops;

oar_store *oar_store_new(const oar_store_ops *ops, void *ctx);
oar_store *oar_store_file(const char *dir);
oar_store *oar_store_ostore(const char *base_url, const char *token, const char *prefix);
void oar_store_free(oar_store *s);

typedef struct oar_node {
    int id;
    const char *raft_addr; /* advertised host:port for Raft RPC */
    const char *http_addr; /* advertised host:port for client forwarding (may be NULL) */
} oar_node;

typedef enum { OAR_FOLLOWER = 0, OAR_CANDIDATE = 1, OAR_LEADER = 2 } oar_role;

/* Commands applied in commit order. Called with the Raft mutex held; must be
 * fast and must not call back into oar_propose. */
typedef void (*oar_apply_fn)(void *arg, long long index, long long term, const char *data, int len);

/* create with static node list (1-based ids). store ownership stays with caller
 * but must outlive the oar instance. */
oar *oar_new(int self_id, const oar_node *nodes, int n_nodes, oar_store *store, const char *secret);
void oar_set_apply(oar *r, oar_apply_fn cb, void *arg);
/* Binds RPC listener, replays committed log through the apply callback, then
 * starts election/replication threads. */
int oar_start(oar *r);
void oar_stop(oar *r);
void oar_free(oar *r);

/* Propose a command to the log. Returns committed index (>0) on success,
 * -1 not leader, -2 store error, -3 leadership lost, -4 timeout. */
long long oar_propose(oar *r, const char *data, int len, int timeout_ms);

oar_role oar_role_of(oar *r);
int oar_is_leader(oar *r);
int oar_leader_id(oar *r);
long long oar_term(oar *r);
long long oar_commit_index(oar *r);
long long oar_last_index(oar *r);
const char *oar_leader_http(oar *r);
const char *oar_self_http(oar *r);
/* Wait until a leader is known. Returns 1 if known, 0 on timeout. */
int oar_wait_leader(oar *r, int timeout_ms);

const char *oar_role_name(oar_role role);

#endif
