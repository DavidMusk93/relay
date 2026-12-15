#define _GNU_SOURCE
#include "mproto.h"
#include "util.h"
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int fails = 0;
#define CHECK(cond, ...) do { if (!(cond)) { fprintf(stderr, "FAIL: "); fprintf(stderr, __VA_ARGS__); fprintf(stderr, "\n"); fails++; } } while (0)

static mp_client *C[3];
static const char *URLS[3] = { "http://127.0.0.1:18791/team", "http://127.0.0.1:18792/team", "http://127.0.0.1:18793/team" };

static int poll_one(mp_client *c, const char *agent, int wait_ms, mp_msg **out, int *n) {
    return mp_poll(c, agent, wait_ms, 10, out, n);
}

typedef struct { mp_client *c; const char *agent; int wait_ms; int rc; int n; mp_msg *msgs; long long took_ms; } poll_arg;
static void *poll_thread(void *v) {
    poll_arg *a = v;
    long long t0 = now_mono_ms();
    a->rc = mp_poll(a->c, a->agent, a->wait_ms, 10, &a->msgs, &a->n);
    a->took_ms = now_mono_ms() - t0;
    return NULL;
}

int main(void) {
    for (int i = 0; i < 3; i++) C[i] = mp_new(URLS[i], "testtoken");
    int leader_idx = -1;
    for (int t = 0; t < 100 && leader_idx < 0; t++) {
        for (int i = 0; i < 3; i++) {
            char role[32] = {0}; int node = 0, leader = 0; long long term = 0, commit = 0;
            if (mp_health(C[i], &node, &leader, role, sizeof(role), &term, &commit) == 0 && !strcmp(role, "leader"))
                leader_idx = i;
        }
        if (leader_idx < 0) usleep(100000);
    }
    CHECK(leader_idx >= 0, "no leader among 3 crewd nodes");
    if (leader_idx < 0) return 1;
    int follower_idx = (leader_idx + 1) % 3;
    printf("leader port index=%d, follower index=%d\n", leader_idx, follower_idx);
    mp_client *L = C[leader_idx];
    mp_client *F = C[follower_idx];

    CHECK(mp_register(L, "alice", "backend", "chatroom", "ops") == 0, "register alice: %s", mp_last_error(L));
    CHECK(mp_register(L, "bob", "frontend", "chatroom", "") == 0, "register bob: %s", mp_last_error(L));
    CHECK(mp_register(L, "carol", "review", "chatroom", "ops") == 0, "register carol: %s", mp_last_error(L));
    CHECK(mp_group_create(L, "chatroom", "alice,bob,carol") == 0, "create group: %s", mp_last_error(L));

    /* group fan-out via follower (forwarding test) */
    long long id1 = mp_send(F, "lead", "#chatroom", "hello team", "task", 0);
    CHECK(id1 > 0, "send to #chatroom through follower: %s", mp_last_error(F));

    for (int i = 0; i < 3; i++) {
        const char *name = (const char *[]){ "alice", "bob", "carol" }[i];
        mp_msg *msgs = NULL; int n = 0;
        CHECK(poll_one(F, name, 1000, &msgs, &n) == 0, "poll %s", name);
        CHECK(n == 1 && msgs[0].id == id1 && !strcmp(msgs[0].body, "hello team") && !strcmp(msgs[0].from, "lead"),
              "%s got wrong group message n=%d", name, n);
        long long ids[1] = { id1 };
        CHECK(mp_ack(L, name, ids, 1) == 0, "ack %s", name);
        mp_msgs_free(msgs, n);
        msgs = NULL; n = 0;
        CHECK(poll_one(F, name, 0, &msgs, &n) == 0 && n == 0, "%s queue not empty after ack (n=%d)", name, n);
        mp_msgs_free(msgs, n);
    }

    /* direct + topic routing */
    long long id2 = mp_send(L, "alice", "@bob", "direct to bob", "msg", id1);
    CHECK(id2 > id1, "direct send id=%lld", id2);
    long long id3 = mp_send(L, "lead", "topic:ops", "topic ops msg", "msg", 0);
    CHECK(id3 > id2, "topic send id=%lld", id3);

    mp_msg *msgs = NULL; int n = 0;
    poll_one(L, "bob", 0, &msgs, &n);
    CHECK(n == 1 && msgs[0].id == id2 && msgs[0].reply_to == id1, "bob direct msg wrong n=%d", n);
    mp_msgs_free(msgs, n); msgs = NULL; n = 0;
    { long long ids[1] = { id2 }; CHECK(mp_ack(L, "bob", ids, 1) == 0, "ack bob direct"); }
    poll_one(L, "alice", 0, &msgs, &n);
    CHECK(n == 1 && msgs[0].id == id3, "alice topic msg wrong n=%d", n);
    mp_msgs_free(msgs, n); msgs = NULL; n = 0;
    { long long ids[1] = { id3 }; CHECK(mp_ack(L, "alice", ids, 1) == 0, "ack alice topic"); }
    poll_one(L, "carol", 0, &msgs, &n);
    CHECK(n == 1 && msgs[0].id == id3, "carol topic msg wrong n=%d", n);
    mp_msgs_free(msgs, n); msgs = NULL; n = 0;
    { long long ids[1] = { id3 }; CHECK(mp_ack(L, "carol", ids, 1) == 0, "ack carol topic"); }

    /* long-poll wakes on new message */
    poll_arg pa = { .c = L, .agent = "bob", .wait_ms = 3000 };
    pthread_t th; pthread_create(&th, NULL, poll_thread, &pa);
    usleep(200000);
    long long id4 = mp_send(L, "lead", "bob", "wake up", "msg", 0);
    CHECK(id4 > 0, "send wakeup");
    pthread_join(th, NULL);
    CHECK(pa.rc == 0 && pa.n == 1 && pa.msgs[0].id == id4, "long poll got n=%d rc=%d", pa.n, pa.rc);
    CHECK(pa.took_ms < 2500, "long poll took %lldms (should wake early)", pa.took_ms);
    mp_msgs_free(pa.msgs, pa.n);

    /* direct to unregistered agent then register */
    long long id5 = mp_send(L, "lead", "@dave", "pre-registered message", "msg", 0);
    CHECK(id5 > 0, "send to unregistered dave");
    CHECK(mp_register(L, "dave", "", "chatroom", "") == 0, "register dave");
    msgs = NULL; n = 0;
    poll_one(F, "dave", 0, &msgs, &n);
    CHECK(n == 1 && msgs[0].id == id5, "dave should get queued direct message, n=%d", n);
    mp_msgs_free(msgs, n); msgs = NULL; n = 0;
    { long long ids[1] = { id5 }; CHECK(mp_ack(L, "dave", ids, 1) == 0, "ack dave"); }

    /* auth: wrong token rejected */
    mp_client *bad = mp_new(URLS[0], "wrong");
    int brc = mp_register(bad, "mallory", "", "", "");
    CHECK(brc != 0, "wrong token should be rejected");
    mp_free(bad);

    /* state + log */
    char *state = mp_state(L);
    CHECK(state && strstr(state, "\"alice\"") && strstr(state, "\"chatroom\""), "state missing data");
    free(state);

    /* unknown recipient / group must not break server */
    long long id6 = mp_send(L, "lead", "#nosuchgroup", "void", "msg", 0);
    CHECK(id6 > 0, "send to unknown group still commits");

    mp_msgs_free(msgs, n);
    for (int i = 0; i < 3; i++) mp_free(C[i]);
    if (fails) { fprintf(stderr, "%d checks failed\n", fails); return 1; }
    printf("OK: mbox HTTP API (group fanout, direct, topic, long-poll, forward, auth, state) passed\n");
    return 0;
}
