/* mproto — C client protocol library for the crew mailbox (HTTP + JSON). */
#ifndef MPROTO_H
#define MPROTO_H

#include <stddef.h>

typedef struct mp_client mp_client;

typedef struct mp_msg {
    long long id;
    char *from;
    char *kind;
    char *body;
    long long ts;
    long long reply_to;
    char *recipients; /* comma-separated resolved recipients */
} mp_msg;

/* base_url like "http://127.0.0.1:8790/team"; token may be NULL/"" if server is open. */
mp_client *mp_new(const char *base_url, const char *token);
void mp_free(mp_client *c);

int mp_register(mp_client *c, const char *name, const char *caps_csv, const char *groups_csv, const char *topics_csv);
int mp_group_create(mp_client *c, const char *name, const char *members_csv);
/* to_csv: comma-separated targets, e.g. "#chatroom" or "@bob,topic:ops". Returns message id (>0) or -1. */
long long mp_send(mp_client *c, const char *from, const char *to_csv, const char *body, const char *kind, long long reply_to);
/* Long-polls up to wait_ms. Returns 0 on success (msgs may be empty: *n == 0), -1 on error. */
int mp_poll(mp_client *c, const char *agent, int wait_ms, int max, mp_msg **out_msgs, int *out_n);
int mp_ack(mp_client *c, const char *agent, const long long *ids, int n);
int mp_health(mp_client *c, int *node, int *leader, char *role, size_t role_len, long long *term, long long *commit);
char *mp_state(mp_client *c); /* malloc'd JSON, caller free()s */
void mp_msgs_free(mp_msg *msgs, int n);
const char *mp_last_error(mp_client *c);

#endif
