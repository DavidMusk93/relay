/* mbproto — mTLS client protocol library for the Relay mailbox. */
#ifndef MBPROTO_H
#define MBPROTO_H
#include <stddef.h>

typedef struct mbp_client mbp_client;

typedef struct mbp_msg {
    long long id;
    char *from;
    char *kind;
    char *body;
    long long ts;
    long long reply_to;
    char *recipients;
} mbp_msg;

/* base_url: https://host:port/team ; cert/key = agent client certificate (CN = agent name). */
mbp_client *mbp_new(const char *base_url, const char *ca_file, const char *cert_file, const char *key_file, const char *server_cn);
void mbp_free(mbp_client *c);
int mbp_register(mbp_client *c, const char *name, const char *harness, const char *caps_csv, const char *groups_csv, const char *topics_csv);
int mbp_group_create(mbp_client *c, const char *name, const char *members_csv);
long long mbp_send(mbp_client *c, const char *from, const char *to_csv, const char *body, const char *kind, long long reply_to);
/* returns 0 ok, -1 error, -2 agent closed (HTTP 410) */
int mbp_poll(mbp_client *c, const char *agent, int wait_ms, int max, mbp_msg **out_msgs, int *out_n);
int mbp_ack(mbp_client *c, const char *agent, const long long *ids, int n);
long long mbp_feedback(mbp_client *c, const char *from, const char *category, const char *severity, const char *title, const char *body);
void mbp_msgs_free(mbp_msg *msgs, int n);
const char *mbp_last_error(mbp_client *c);
#endif
