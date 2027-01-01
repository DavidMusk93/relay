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
static int api_call(const char *base, const char *agent, const char *method, const char *path,
                    const char *body, int *status, char **resp, size_t *resp_len) {
    httpc_opts o = { .ca_file = cert_path("ca", "crt"), .cert_file = cert_path(agent, "crt"),
                     .key_file = cert_path(agent, "key"), .server_cn = "mailbox", .timeout_ms = 4000 };
    char url[1024];
    snprintf(url, sizeof(url), "%s%s", base, path);
    if (status) *status = 0;
    if (resp) *resp = NULL;
    size_t bl = 0;
    int rc = httpc_request(&o, method, url, body ? "application/json" : NULL,
                           body, body ? strlen(body) : 0, NULL, status, resp, &bl);
    if (resp_len) *resp_len = bl;
    return rc;
}
static void evidence_body(char *buf, size_t n,
                          const char *artifact, const char *digest, const char *level,
                          const char *producer, const char *verifier, const char *verdict,
                          const char *attestation, int schema, const char *type, const char *commit) {
    const char *crit = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    snprintf(buf, n,
             "{\"receipt_type\":\"%s\",\"schema_version\":%d,\"source_commit\":\"%s\","
             "\"criteria_sha256\":\"%s\",\"artifact_digest\":\"%s\","
             "\"verification_level\":\"%s\",\"producer_principal\":\"%s\","
             "\"verifier_principal\":\"%s\",\"verdict\":\"%s\",\"scope\":\"baton-e2e+cf\","
             "\"window\":\"1h\",\"attestation\":\"%s\",\"checks\":{\"baton\":\"pass\"},"
             "\"artifact\":\"%s\"}",
             type, schema, commit, crit, digest, level, producer, verifier, verdict, attestation, artifact);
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
    /* /v1/evidence: content-addressed receipts, schema/digest/CN rejection, tier rules */
    {
        const char *api = urls[leader];
        const char *commit = "c26aa711dc52b4d5f3d9f2c1b7a6e5d4c3b2a190";
        char art_valid[128], art_fail[128], art_svc[128], art_indep[128], art_exp[128], art_direct[128];
        char dig_valid[65], dig_fail[65], dig_svc[65], dig_indep[65], dig_exp[65], dig_direct[65];
        snprintf(art_valid, sizeof(art_valid), "artifact-valid");
        snprintf(art_fail, sizeof(art_fail), "artifact-producer-fail");
        snprintf(art_svc, sizeof(art_svc), "artifact-service-attested");
        snprintf(art_indep, sizeof(art_indep), "artifact-independently-read");
        snprintf(art_exp, sizeof(art_exp), "artifact-expiring");
        snprintf(art_direct, sizeof(art_direct), "artifact-direct-attested");
        sha256_hex(art_valid, strlen(art_valid), dig_valid);
        sha256_hex(art_fail, strlen(art_fail), dig_fail);
        sha256_hex(art_svc, strlen(art_svc), dig_svc);
        sha256_hex(art_indep, strlen(art_indep), dig_indep);
        sha256_hex(art_exp, strlen(art_exp), dig_exp);
        sha256_hex(art_direct, strlen(art_direct), dig_direct);
        char body[2048], path[256];
        int st = 0; char *resp = NULL; size_t rlen = 0;

#define EV_POST(agent, payload, want, label) do { \
            int _st = 0; char *_r = NULL; size_t _l = 0; \
            CHECK(api_call(api, (agent), "POST", "/v1/evidence", (payload), &_st, &_r, &_l) == 0 && _st == (want), \
                  "%s expected %d got %d (%s)", (label), (want), _st, _r ? _r : ""); \
            free(_r); \
        } while (0)

        /* valid independently_read receipt: uploaded by verifier bob, producer alice */
        evidence_body(body, sizeof(body), art_valid, dig_valid, "independently_read",
                      "alice", "bob", "pass", "readback:cf#123", 1, "gate_dev", commit);
        CHECK(api_call(api, "bob", "POST", "/v1/evidence", body, &st, &resp, &rlen) == 0 && st == 200,
              "valid evidence upload expected 200 got %d (%s)", st, resp ? resp : "");
        CHECK(resp && strstr(resp, "\"ok\":true") && strstr(resp, "\"idempotent\":false"),
              "upload response missing ok: %s", resp ? resp : "");
        free(resp); resp = NULL;

        /* idempotent repeat returns 200 with idempotent:true */
        CHECK(api_call(api, "bob", "POST", "/v1/evidence", body, &st, &resp, &rlen) == 0 && st == 200,
              "idempotent upload expected 200 got %d", st);
        CHECK(resp && strstr(resp, "\"idempotent\":true"), "idempotent response: %s", resp ? resp : "");
        free(resp); resp = NULL;

        /* producer and verifier can fetch; unrelated carol cannot (digest is never bearer) */
        snprintf(path, sizeof(path), "/v1/evidence/%s", dig_valid);
        CHECK(api_call(api, "alice", "GET", path, NULL, &st, &resp, &rlen) == 0 && st == 200,
              "producer GET expected 200 got %d", st);
        CHECK(resp && strstr(resp, dig_valid) && strstr(resp, "\"state\":\"valid\"")
              && strstr(resp, "\"can_pass\":true")
              && strstr(resp, "\"producer_principal\":\"alice\"")
              && strstr(resp, "\"verifier_principal\":\"bob\"")
              && strstr(resp, "\"criteria_sha256\":\"")
              && strstr(resp, "\"checks\":{\"baton\":\"pass\"}"),
              "evidence GET body missing fields: %s", resp ? resp : "");
        free(resp); resp = NULL;
        CHECK(api_call(api, "bob", "GET", path, NULL, &st, &resp, &rlen) == 0 && st == 200,
              "verifier GET expected 200 got %d", st);
        free(resp); resp = NULL;
        CHECK(api_call(api, "carol", "GET", path, NULL, &st, &resp, &rlen) == 0 && st == 403,
              "unrelated principal GET must be 403 got %d", st);
        free(resp); resp = NULL;

        /* CN binding: producer uploads must match the producer CN; attested
         * receipts must be uploaded by the named independent verifier. */
        evidence_body(body, sizeof(body), art_indep, dig_indep, "producer_reported",
                      "bob", "", "fail", "", 1, "gate_dev", commit);
        EV_POST("alice", body, 403, "producer CN mismatch");
        evidence_body(body, sizeof(body), art_indep, dig_indep, "independently_read",
                      "alice", "bob", "pass", "readback:cf#9", 1, "gate_dev", commit);
        EV_POST("alice", body, 403, "producer self-attested pass");

        /* schema_version / receipt_type / source_commit validation */
        evidence_body(body, sizeof(body), art_indep, dig_indep, "independently_read",
                      "alice", "bob", "pass", "readback:cf#9", 2, "gate_dev", commit);
        EV_POST("bob", body, 400, "schema_version != 1");
        evidence_body(body, sizeof(body), art_indep, dig_indep, "independently_read",
                      "alice", "bob", "pass", "readback:cf#9", 1, "not_a_receipt", commit);
        EV_POST("bob", body, 400, "invalid receipt_type");
        evidence_body(body, sizeof(body), art_indep, dig_indep, "independently_read",
                      "alice", "bob", "pass", "readback:cf#9", 1, "gate_dev", "deadbeef");
        EV_POST("bob", body, 400, "invalid source_commit");

        /* artifact_digest must equal sha256(stored bytes) */
        evidence_body(body, sizeof(body), art_indep, dig_valid, "independently_read",
                      "alice", "bob", "pass", "readback:cf#9", 1, "gate_dev", commit);
        EV_POST("bob", body, 400, "artifact digest mismatch");

        /* tier rules: producer_reported cannot pass; attested requires independent verifier + attestation */
        evidence_body(body, sizeof(body), art_fail, dig_fail, "producer_reported",
                      "alice", "", "pass", "", 1, "gate_dev", commit);
        EV_POST("alice", body, 400, "producer_reported pass");
        evidence_body(body, sizeof(body), art_fail, dig_fail, "producer_reported",
                      "alice", "", "fail", "", 1, "gate_dev", commit);
        EV_POST("alice", body, 200, "producer_reported fail upload");
        snprintf(path, sizeof(path), "/v1/evidence/%s", dig_fail);
        CHECK(api_call(api, "alice", "GET", path, NULL, &st, &resp, &rlen) == 0 && st == 200,
              "producer_reported GET expected 200 got %d", st);
        CHECK(resp && strstr(resp, "\"can_pass\":false")
              && strstr(resp, "\"verification_level\":\"producer_reported\""),
              "producer_reported must never satisfy a pass gate: %s", resp ? resp : "");
        free(resp); resp = NULL;
        evidence_body(body, sizeof(body), art_svc, dig_svc, "service_attested",
                      "alice", "", "pass", "sig:abc", 1, "gate_dev", commit);
        EV_POST("alice", body, 400, "attested without verifier");
        evidence_body(body, sizeof(body), art_svc, dig_svc, "service_attested",
                      "alice", "alice", "pass", "sig:abc", 1, "gate_dev", commit);
        EV_POST("alice", body, 400, "attested verifier equals producer");
        evidence_body(body, sizeof(body), art_indep, dig_indep, "independently_read",
                      "alice", "bob", "pass", "", 1, "gate_dev", commit);
        EV_POST("bob", body, 400, "attested without readback attestation");
        evidence_body(body, sizeof(body), art_indep, dig_indep, "independently_read",
                      "alice", "bob", "pass", "   ", 1, "gate_dev", commit);
        EV_POST("bob", body, 400, "attested with whitespace-only attestation");
        evidence_body(body, sizeof(body), art_indep, dig_indep, "producer_reported",
                      "alice", "bob", "fail", "", 1, "gate_dev", commit);
        EV_POST("alice", body, 400, "producer_reported with verifier_principal");
        evidence_body(body, sizeof(body), art_direct, dig_direct, "service_attested",
                      "alice", "bob", "pass", "sig:abc", 1, "gate_dev", commit);
        EV_POST("bob", body, 409, "service_attested requires prior producer upload");

        /* monotonic tier advancement: producer upload -> verifier service attestation */
        evidence_body(body, sizeof(body), art_svc, dig_svc, "producer_reported",
                      "alice", "", "unknown", "", 1, "gate_dev", commit);
        EV_POST("alice", body, 200, "producer_reported upload before attestation");
        evidence_body(body, sizeof(body), art_svc, dig_svc, "service_attested",
                      "alice", "bob", "pass", "sig:abc", 1, "gate_dev", commit);
        CHECK(api_call(api, "bob", "POST", "/v1/evidence", body, &st, &resp, &rlen) == 0 && st == 200,
              "tier advancement expected 200 got %d (%s)", st, resp ? resp : "");
        CHECK(resp && strstr(resp, "\"advanced\":true"), "tier advancement response: %s", resp ? resp : "");
        free(resp); resp = NULL;
        snprintf(path, sizeof(path), "/v1/evidence/%s", dig_svc);
        CHECK(api_call(api, "alice", "GET", path, NULL, &st, &resp, &rlen) == 0 && st == 200,
              "advanced evidence GET expected 200 got %d", st);
        CHECK(resp && strstr(resp, "\"verification_level\":\"service_attested\"")
              && strstr(resp, "\"can_pass\":true") && strstr(resp, "\"state\":\"valid\""),
              "service_attested receipt must satisfy gate after advancement: %s", resp ? resp : "");
        free(resp); resp = NULL;
        evidence_body(body, sizeof(body), art_svc, dig_svc, "producer_reported",
                      "alice", "", "unknown", "", 1, "gate_dev", commit);
        EV_POST("alice", body, 409, "tier downgrade must be rejected");
        evidence_body(body, sizeof(body), art_svc, dig_svc, "service_attested",
                      "alice", "bob", "fail", "sig:other", 1, "gate_dev", commit);
        EV_POST("bob", body, 409, "conflicting same-tier receipt must be rejected");

        /* expired receipts never pass and reset to producer_reported on re-upload */
        evidence_body(body, sizeof(body), art_exp, dig_exp, "producer_reported",
                      "alice", "", "fail", "", 1, "gate_dev", commit);
        {
            char *close = strrchr(body, '}');
            if (close) snprintf(close, sizeof(body) - (size_t)(close - body), ",\"expires_ts\":1}");
        }
        EV_POST("alice", body, 200, "expiring producer_reported upload");
        snprintf(path, sizeof(path), "/v1/evidence/%s", dig_exp);
        CHECK(api_call(api, "alice", "GET", path, NULL, &st, &resp, &rlen) == 0 && st == 200,
              "expired evidence GET expected 200 got %d", st);
        CHECK(resp && strstr(resp, "\"state\":\"expired\"") && strstr(resp, "\"can_pass\":false"),
              "expired evidence must not pass: %s", resp ? resp : "");
        free(resp); resp = NULL;
        evidence_body(body, sizeof(body), art_exp, dig_exp, "producer_reported",
                      "alice", "", "fail", "", 1, "gate_dev", commit);
        CHECK(api_call(api, "alice", "POST", "/v1/evidence", body, &st, &resp, &rlen) == 0 && st == 200,
              "re-upload after expiry expected 200 got %d (%s)", st, resp ? resp : "");
        CHECK(resp && strstr(resp, "\"reset\":true"), "expiry reset response: %s", resp ? resp : "");
        free(resp); resp = NULL;
        CHECK(api_call(api, "alice", "GET", path, NULL, &st, &resp, &rlen) == 0 && st == 200,
              "reset evidence GET expected 200 got %d", st);
        CHECK(resp && strstr(resp, "\"state\":\"valid\""), "reset evidence must be active: %s", resp ? resp : "");
        free(resp); resp = NULL;

        /* revocation: authorized verifier revokes; revoked receipts never pass and reset on re-upload */
        snprintf(path, sizeof(path), "/v1/evidence/%s/revoke", dig_svc);
        CHECK(api_call(api, "carol", "POST", path, "{}", &st, &resp, &rlen) == 0 && st == 403,
              "unauthorized revoke must be 403 got %d", st);
        free(resp); resp = NULL;
        CHECK(api_call(api, "bob", "POST", path, "{}", &st, &resp, &rlen) == 0 && st == 200,
              "verifier revoke expected 200 got %d (%s)", st, resp ? resp : "");
        free(resp); resp = NULL;
        snprintf(path, sizeof(path), "/v1/evidence/%s", dig_svc);
        CHECK(api_call(api, "alice", "GET", path, NULL, &st, &resp, &rlen) == 0 && st == 200,
              "revoked evidence GET expected 200 got %d", st);
        CHECK(resp && strstr(resp, "\"state\":\"revoked\"") && strstr(resp, "\"can_pass\":false")
              && strstr(resp, "\"revoked_by\":\"bob\""),
              "revoked evidence must not pass: %s", resp ? resp : "");
        free(resp); resp = NULL;
        evidence_body(body, sizeof(body), art_svc, dig_svc, "producer_reported",
                      "alice", "", "unknown", "", 1, "gate_dev", commit);
        CHECK(api_call(api, "alice", "POST", "/v1/evidence", body, &st, &resp, &rlen) == 0 && st == 200,
              "re-upload after revoke expected 200 got %d (%s)", st, resp ? resp : "");
        CHECK(resp && strstr(resp, "\"reset\":true"), "revoke reset response: %s", resp ? resp : "");
        free(resp); resp = NULL;
        CHECK(api_call(api, "alice", "GET", path, NULL, &st, &resp, &rlen) == 0 && st == 200,
              "post-revoke reset GET expected 200 got %d", st);
        CHECK(resp && strstr(resp, "\"state\":\"valid\""), "post-revoke reset must be active: %s", resp ? resp : "");
        free(resp); resp = NULL;

        /* unknown / malformed digest lookups */
        CHECK(api_call(api, "alice", "GET", "/v1/evidence/not-hex", NULL, &st, &resp, &rlen) == 0 && st == 400,
              "malformed digest GET expected 400 got %d", st);
        free(resp); resp = NULL;
        snprintf(path, sizeof(path), "/v1/evidence/%s", "0000000000000000000000000000000000000000000000000000000000000000");
        CHECK(api_call(api, "alice", "GET", path, NULL, &st, &resp, &rlen) == 0 && st == 404,
              "unknown digest GET expected 404 got %d", st);
        free(resp); resp = NULL;
#undef EV_POST
    }
    /* client-side limits: oversized body, bad target, bad kind, empty ack */
    {
        char *big = xmalloc(8388700); memset(big, 'x', 8388699); big[8388699] = 0;
        CHECK(mbp_send(alice, "alice", "@bob", big, "msg", 0) < 0, "oversized body must be rejected (%s)", mbp_last_error(alice));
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
