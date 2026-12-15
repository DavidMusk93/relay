/* mbox — server-side mailbox: groups, per-agent/topic routing, HTTP API.
 *
 * State is derived from the oar (Raft) log: every mutation is proposed as a
 * JSON command and applied in commit order. Reads (state/log) and long-poll
 * are served from the leader; followers forward over HTTP to the leader.
 */
#ifndef MBOX_H
#define MBOX_H

#include "oar.h"

typedef struct mbox mbox;

mbox *mbox_new(void);
void mbox_free(mbox *m);
void mbox_set_node_id(mbox *m, int node_id);
void mbox_set_auth_token(mbox *m, const char *token); /* NULL/"" = open */
void mbox_set_web_root(mbox *m, const char *dir);
void mbox_set_base_path(mbox *m, const char *base); /* e.g. "/team", NULL = "/" */
/* Attach the Raft instance BEFORE oar_start(); committed entries replayed at
 * startup rebuild mailbox state through this callback. */
void mbox_attach(mbox *m, oar *raft);

int mbox_http_start(mbox *m, const char *listen_addr); /* host:port */
void mbox_http_stop(mbox *m);

#endif
