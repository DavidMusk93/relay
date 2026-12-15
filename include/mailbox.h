/* mailbox — Raft-backed agent team mailbox + HTTP(S) control plane.
 *
 * Two listeners share one model:
 *   web  (plain HTTP, 127.0.0.1) : /team/ UI + /team/api/... with TOTP login session
 *   api  (mTLS, 0.0.0.0)         : /team/v1/... with client-cert identity (CN = agent)
 * State changes are Raft commands; state is rebuilt by apply and compaction
 * uses the snapshot/restore callbacks wired into raft runtime.
 */
#ifndef MAILBOX_H
#define MAILBOX_H

#include "raft.h"
#include <stddef.h>

typedef struct mailbox mailbox;

typedef struct mailbox_config {
    int node_id;
    const char *base_path;       /* "/team" */
    const char *web_bind;        /* "127.0.0.1:8790" */
    const char *api_bind;        /* "0.0.0.0:8791" */
    const char *web_root;        /* directory containing index.html */
    const char *tls_ca;          /* relay CA (verifies agent/node certs) */
    const char *api_cert;        /* CN=mailbox (API listener cert) */
    const char *api_key;
    const char *node_cert;       /* CN=node-<id> (forwarding client cert) */
    const char *node_key;
    const char *totp_secret_file;/* 0600, base32 secret; empty/missing => OTP login disabled */
    const char *session_file;    /* optional persistence for web sessions */
    int cookie_secure;
} mailbox_config;

mailbox *mailbox_new(const mailbox_config *cfg);
void mailbox_free(mailbox *mb);
/* State machine callbacks passed to raft_rt_config.app */
void mb_apply_cb(void *ctx, long long index, long long term, const void *data, size_t len);
int mb_snapshot_cb(void *ctx, void **out, size_t *out_len);
int mb_restore_cb(void *ctx, const void *data, size_t len);
/* Attach raft runtime before mailbox_start (apply replay happens in raft_rt_start). */
void mailbox_set_raft(mailbox *mb, raft_runtime *rt);
int mailbox_start(mailbox *mb);
void mailbox_stop(mailbox *mb);
#endif
