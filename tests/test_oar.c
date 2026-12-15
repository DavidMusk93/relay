#define _GNU_SOURCE
#include "oar.h"
#include "util.h"
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/stat.h>

typedef struct { long long n; char last[128]; pthread_mutex_t mu; } applied_t;

static void on_apply(void *arg, long long idx, long long term, const char *data, int len) {
    (void)term;
    applied_t *a = arg;
    if (len >= 13 && !memcmp(data, "{\"op\":\"noop\"}", 13)) return;
    pthread_mutex_lock(&a->mu);
    a->n++;
    snprintf(a->last, sizeof(a->last), "%.*s", len < 127 ? len : 127, data);
    pthread_mutex_unlock(&a->mu);
    (void)idx;
}

static long long applied_count(applied_t *a) {
    pthread_mutex_lock(&a->mu); long long n = a->n; pthread_mutex_unlock(&a->mu); return n;
}

int main(void) {
    const char *base = "/root/crew/.tmp/oar-test";
    char cmd[512];
    snprintf(cmd, sizeof(cmd), "rm -rf %s && mkdir -p %s", base, base);
    if (system(cmd) != 0) return 1;
    oar_node nodes[3] = {
        { .id = 1, .raft_addr = "127.0.0.1:19791", .http_addr = "127.0.0.1:18791" },
        { .id = 2, .raft_addr = "127.0.0.1:19792", .http_addr = "127.0.0.1:18792" },
        { .id = 3, .raft_addr = "127.0.0.1:19793", .http_addr = "127.0.0.1:18793" },
    };
    oar_store *st[3]; oar *r[3]; applied_t ap[3];
    for (int i = 0; i < 3; i++) {
        char dir[256]; snprintf(dir, sizeof(dir), "%s/n%d", base, i + 1);
        const char *sk = getenv("OAR_TEST_STORE");
        if (sk && !strcmp(sk, "ostore")) {
            char pfx[256]; snprintf(pfx, sizeof(pfx), "%s/n%d", getenv("OAR_TEST_PREFIX"), i + 1);
            st[i] = oar_store_ostore(getenv("OAR_TEST_OSTORE_URL"), getenv("OAR_TEST_OSTORE_TOKEN"), pfx);
        } else {
            st[i] = oar_store_file(dir);
        }
        memset(&ap[i], 0, sizeof(ap[i]));
        pthread_mutex_init(&ap[i].mu, NULL);
        r[i] = oar_new(i + 1, nodes, 3, st[i], "s3cret");
        if (!r[i]) { fprintf(stderr, "oar_new %d failed\n", i + 1); return 1; }
        oar_set_apply(r[i], on_apply, &ap[i]);
        if (oar_start(r[i]) != 0) { fprintf(stderr, "oar_start %d failed\n", i + 1); return 1; }
    }
    /* wait for a leader */
    int leader = -1;
    for (int t = 0; t < 100 && leader < 0; t++) {
        usleep(100000);
        for (int i = 0; i < 3; i++) if (oar_is_leader(r[i])) { leader = i; break; }
    }
    if (leader < 0) { fprintf(stderr, "FAIL: no leader elected in 10s\n"); return 1; }
    printf("leader elected: node %d term=%lld\n", leader + 1, oar_term(r[leader]));

    /* propose 20 entries */
    for (int k = 1; k <= 20; k++) {
        char c[128]; snprintf(c, sizeof(c), "{\"op\":\"test\",\"n\":%d,\"pad\":\"xxxxxxxxxxxxxxxx\"}", k);
        long long idx = oar_propose(r[leader], c, (int)strlen(c), 5000);
        if (idx <= 0) { fprintf(stderr, "FAIL: propose %d returned %lld\n", k, idx); return 1; }
    }
    usleep(400000);
    long long ci = oar_commit_index(r[leader]);
    for (int i = 0; i < 3; i++) {
        long long n = applied_count(&ap[i]);
        printf("node %d applied=%lld commit=%lld leader_id=%d\n", i + 1, n, oar_commit_index(r[i]), oar_leader_id(r[i]));
        if (n != 20) { fprintf(stderr, "FAIL: node %d applied %lld != 20\n", i + 1, n); return 1; }
        if (oar_commit_index(r[i]) != ci) { fprintf(stderr, "FAIL: node %d commit index mismatch\n", i + 1); return 1; }
    }
    /* kill leader, expect a new leader and further proposals */
    int old = leader;
    printf("stopping leader node %d\n", old + 1);
    oar_stop(r[old]);
    int leader2 = -1;
    for (int t = 0; t < 80 && leader2 < 0; t++) {
        usleep(100000);
        for (int i = 0; i < 3; i++) if (i != old && oar_is_leader(r[i])) { leader2 = i; break; }
    }
    if (leader2 < 0) { fprintf(stderr, "FAIL: no new leader after failover\n"); return 1; }
    printf("new leader: node %d term=%lld\n", leader2 + 1, oar_term(r[leader2]));
    for (int k = 21; k <= 25; k++) {
        char c[128]; snprintf(c, sizeof(c), "{\"op\":\"test\",\"n\":%d,\"pad\":\"xxxxxxxxxxxxxxxx\"}", k);
        long long idx = oar_propose(r[leader2], c, (int)strlen(c), 5000);
        if (idx <= 0) { fprintf(stderr, "FAIL: propose %d after failover returned %lld\n", k, idx); return 1; }
    }
    usleep(400000);
    for (int i = 0; i < 3; i++) {
        if (i == old) continue;
        if (applied_count(&ap[i]) != 25) { fprintf(stderr, "FAIL: node %d applied %lld != 25 after failover\n", i + 1, applied_count(&ap[i])); return 1; }
    }
    /* restart old leader and verify replay catches up to 25 */
    oar_free(r[old]);
    applied_t ap3; memset(&ap3, 0, sizeof(ap3)); pthread_mutex_init(&ap3.mu, NULL);
    r[old] = oar_new(old + 1, nodes, 3, st[old], "s3cret");
    oar_set_apply(r[old], on_apply, &ap3);
    if (oar_start(r[old]) != 0) { fprintf(stderr, "FAIL: restart old node\n"); return 1; }
    usleep(800000);
    printf("restarted node %d replayed=%lld commit=%lld\n", old + 1, applied_count(&ap3), oar_commit_index(r[old]));
    if (applied_count(&ap3) != 25) { fprintf(stderr, "FAIL: restarted node replayed %lld != 25\n", applied_count(&ap3)); return 1; }

    /* wrong secret must be rejected (no crash): just check healthy */
    for (int i = 0; i < 3; i++) { oar_stop(r[i]); oar_free(r[i]); oar_store_free(st[i]); }
    printf("OK: oar 3-node election, replication, failover, restart-replay passed\n");
    return 0;
}
