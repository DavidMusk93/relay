#define _GNU_SOURCE
#include "mbproto.h"
#include "httpc.h"
#include "util.h"
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int fails = 0;
#define CHECK(cond, ...) do { if (!(cond)) { fprintf(stderr, "FAIL: "); fprintf(stderr, __VA_ARGS__); fprintf(stderr, "\n"); fails++; } } while (0)

static char certdir[512];
static char *cert_path(const char *name, const char *ext) {
    static char buf[8][768]; static int idx = 0;
    char *p = buf[idx++ % 8];
    snprintf(p, 768, "%s/%s.%s", certdir, name, ext);
    return p;
}
static mbp_client *client(const char *url, const char *agent) {
    return mbp_new(url, cert_path("ca", "crt"), cert_path(agent, "crt"), cert_path(agent, "key"), "mailbox");
}
typedef struct { mbp_client *c; const char *agent; int rc; int n; mbp_msg *msgs; long long took_ms; } poll_arg;
static void *poll_thread(void *v) {
    poll_arg *a = v; long long t0 = now_mono_ms();
    a->rc = mbp_poll(a->c, a->agent, 3000, 10, &a->msgs, &a->n);
    a->took_ms = now_mono_ms() - t0;
    return NULL;
}
int main(int argc, char **argv) {
    if (argc < 6) { fprintf(stderr, "usage: %s leader_idx url1 url2 url3 certdir\n", argv[0]); return 2; }
    int leader = atoi(argv[1]) - 1;
    const char *urls[3] = { argv[2], argv[3], argv[4] };
    snprintf(certdir, sizeof(certdir), "%s", argv[5]);
    mbp_client *alice = client(urls[leader], "alice");
    mbp_client *bob = client(urls[(leader + 1) % 3], "bob");
    mbp_client *carol = client(urls[(leader + 2) % 3], "carol");
    mbp_client *fol = client(urls[(leader + 1) % 3], "alice");

    CHECK(mbp_register(alice, "alice", "h-agy", "backend", "chatroom", "ops") == 0, "register alice: %s", mbp_last_error(alice));
    CHECK(mbp_register(bob, "bob", "h-pi", "frontend", "chatroom", "") == 0, "register bob: %s", mbp_last_error(bob));
    CHECK(mbp_register(carol, "carol", "h-od", "qa", "chatroom", "ops") == 0, "register carol: %s", mbp_last_error(carol));
    /* identity: bob's cert must not register as alice */
    CHECK(mbp_register(bob, "alice", "x", "", "", "") != 0, "bob registering as alice must fail");
    CHECK(mbp_group_create(alice, "chatroom", "alice,bob,carol") == 0, "create group: %s", mbp_last_error(alice));

    /* group fan-out via follower cert (alice on follower URL) */
    long long id1 = mbp_send(fol, "alice", "#chatroom", "hello team", "task", 0);
    CHECK(id1 > 0, "send #chatroom through follower: %s", mbp_last_error(fol));
    mbp_msg *msgs = NULL; int n = 0;
    CHECK(mbp_poll(bob, "bob", 1000, 10, &msgs, &n) == 0 && n == 1 && msgs[0].id == id1 && !strcmp(msgs[0].body, "hello team"), "bob group msg n=%d", n);
    mbp_msgs_free(msgs, n); msgs = NULL; n = 0;
    CHECK(mbp_poll(carol, "carol", 1000, 10, &msgs, &n) == 0 && n == 1 && msgs[0].id == id1, "carol group msg n=%d", n);
    mbp_msgs_free(msgs, n); msgs = NULL; n = 0;
    CHECK(mbp_poll(alice, "alice", 0, 10, &msgs, &n) == 0 && n == 0, "sender alice must not get own group msg n=%d", n);
    mbp_msgs_free(msgs, n); msgs = NULL; n = 0;
    /* lifecycle: bob claims the group task, carol loses the race, bob finishes it */
    CHECK(mbp_claim(bob, "bob", id1, 60000) == 1, "bob must win the claim");
    CHECK(mbp_claim(carol, "carol", id1, 60000) == 0, "carol must lose the claim");
    CHECK(mbp_finish(bob, "bob", id1, 1) == 0, "bob finish");
    CHECK(mbp_poll(carol, "carol", 0, 10, &msgs, &n) == 0 && n == 0, "a finished task must not be redelivered (n=%d)", n);
    mbp_msgs_free(msgs, n); msgs = NULL; n = 0;

    /* topic routing excludes sender (alice has topic ops) */
    long long id2 = mbp_send(alice, "alice", "topic:ops", "ops msg", "msg", 0);
    CHECK(id2 > id1, "topic send id=%lld", id2);
    CHECK(mbp_poll(carol, "carol", 500, 10, &msgs, &n) == 0 && n == 1 && msgs[0].id == id2, "carol topic n=%d", n);
    mbp_msgs_free(msgs, n); msgs = NULL; n = 0;
    CHECK(mbp_poll(alice, "alice", 0, 10, &msgs, &n) == 0 && n == 0, "alice sender excluded from topic n=%d", n);
    mbp_msgs_free(msgs, n); msgs = NULL; n = 0;
    { CHECK(mbp_claim(carol, "carol", id2, 60000) == 1, "carol claims the topic task"); CHECK(mbp_finish(carol, "carol", id2, 1) == 0, "carol finishes it"); }

    /* cross-agent permission: bob cannot poll alice */
    CHECK(mbp_poll(bob, "alice", 0, 10, &msgs, &n) != 0, "bob polling alice must fail");
    mbp_msgs_free(msgs, n); msgs = NULL; n = 0;

    /* long poll wakes early */
    poll_arg pa = { .c = bob, .agent = "bob" };
    pthread_t th; pthread_create(&th, NULL, poll_thread, &pa);
    usleep(200000);
    long long id3 = mbp_send(alice, "alice", "@bob", "wake up", "msg", 0);
    CHECK(id3 > 0, "direct send");
    pthread_join(th, NULL);
    CHECK(pa.rc == 0 && pa.n == 1 && pa.msgs[0].id == id3, "long poll n=%d rc=%d", pa.n, pa.rc);
    CHECK(pa.took_ms < 2500, "long poll took %lldms", pa.took_ms);
    mbp_msgs_free(pa.msgs, pa.n);
    { CHECK(mbp_claim(bob, "bob", id3, 60000) == 1, "bob claims the wakeup"); CHECK(mbp_finish(bob, "bob", id3, 1) == 0, "bob finishes it"); }

    /* input validation and method handling (raw HTTPS + mTLS) */
    {
        httpc_opts o = { .ca_file = cert_path("ca", "crt"), .cert_file = cert_path("alice", "crt"), .key_file = cert_path("alice", "key"), .server_cn = "mailbox", .timeout_ms = 4000 };
        char url[512]; snprintf(url, sizeof(url), "%s%%s", urls[leader]);
        int status = 0; char *body = NULL; size_t bl = 0;
        char u[1024];
        snprintf(u, sizeof(u), url, "/v1/agents");
        /* GET /v1/agents is valid; POST with malformed JSON is 400 */
        CHECK(httpc_request(&o, "POST", u, "application/json", "{bad", 4, NULL, &status, &body, &bl) == 0 && status == 400, "malformed JSON expected 400 got %d", status);
        free(body); body = NULL;
        CHECK(httpc_request(&o, "POST", u, "application/json", "{\"name\":\"bad name!\"}", 22, NULL, &status, &body, &bl) == 0 && status == 400, "invalid name expected 400 got %d", status);
        free(body); body = NULL;
        snprintf(u, sizeof(u), url, "/v1/messages");
        CHECK(httpc_request(&o, "GET", u, NULL, NULL, 0, NULL, &status, &body, &bl) == 0 && status == 405, "GET /v1/messages expected 405 got %d", status);
        free(body); body = NULL;
        snprintf(u, sizeof(u), url, "/v1/nope");
        CHECK(httpc_request(&o, "GET", u, NULL, NULL, 0, NULL, &status, &body, &bl) == 0 && status == 404, "unknown route expected 404 got %d", status);
        free(body); body = NULL;
    }
    /* client-side limits: oversized body, bad target, bad kind, empty ack */
    {
        char *big = xmalloc(262200); memset(big, 'x', 262199); big[262199] = 0;
        CHECK(mbp_send(alice, "alice", "@bob", big, "msg", 0) < 0 && strstr(mbp_last_error(alice), "400") != NULL, "oversized body must be rejected 400 (%s)", mbp_last_error(alice));
        free(big);
        CHECK(mbp_send(alice, "alice", "not a target!", "hi", "msg", 0) < 0, "invalid target must be rejected");
        CHECK(mbp_send(alice, "alice", "@bob", "hi", "Bad Kind", 0) < 0, "invalid kind must be rejected");
        CHECK(mbp_claim(alice, "alice", 0, 60000) < 0, "claim without an id must be rejected");
        CHECK(mbp_claim(alice, "alice", 1, 10) < 0, "a sub-second lease must be rejected");
        CHECK(mbp_claim(carol, "carol", id1, 60000) == 0, "a terminal task cannot be claimed again");
    }
    /* mTLS: no client cert must fail handshake */
    {
        httpc_opts opts = { .ca_file = cert_path("ca", "crt"), .cert_file = NULL, .key_file = NULL, .server_cn = "mailbox", .timeout_ms = 3000 };
        int status = 0; char *body = NULL; size_t bl = 0;
        int rc = httpc_request(&opts, "GET", urls[leader], NULL, 0, 0, NULL, &status, &body, &bl);
        CHECK(rc != 0, "mTLS server accepted client without certificate (status=%d)", status);
        free(body);
    }
    /**/
    mbp_free(alice); mbp_free(bob); mbp_free(carol); mbp_free(fol);
    if (fails) { fprintf(stderr, "%d checks failed\n", fails); return 1; }
    printf("OK: mailbox mTLS API (register, identity binding, group/direct/topic, long-poll, forwarding, no-cert reject) passed\n");
    return 0;
}
