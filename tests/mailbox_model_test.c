/* Deterministic mailbox state-machine test: apply commands, verify routing /
 * identity / close semantics, snapshot + restore round-trip, replay equality.
 * Runs natively and under Fil-C (no TLS transport involved). */
#include "mailbox.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int fails = 0;
#define CHECK(c, ...) do { if (!(c)) { fprintf(stderr, "FAIL: "); fprintf(stderr, __VA_ARGS__); fprintf(stderr, "\n"); fails++; } } while (0)

static void apply(mailbox *m, long long idx, const char *cmd) { mb_apply_cb(m, idx, 1, cmd, strlen(cmd)); }
static char *stmt_snapshot(mailbox *m) {
    void *out = NULL; size_t len = 0;
    if (mb_snapshot_cb(m, &out, &len) != 0) return NULL;
    return (char *)out;
}
int main(void) {
    mailbox_config cfg; memset(&cfg, 0, sizeof(cfg));
    cfg.node_id = 1; cfg.base_path = "/team";
    mailbox *a = mailbox_new(&cfg);
    mailbox *b = mailbox_new(&cfg);
    mailbox *c = mailbox_new(&cfg);
    char ext1[256], ext2[256], ext3[256];
    const char *cmds[] = {
        "{\"op\":\"agent\",\"name\":\"alice\",\"harness\":\"agy\",\"caps\":[\"backend\"],\"groups\":[\"chatroom\"],\"topics\":[\"ops\"],\"slots\":3}",
        "{\"op\":\"agent\",\"name\":\"bob\",\"harness\":\"pi\",\"caps\":[\"frontend\"],\"groups\":[\"chatroom\"],\"topics\":[]}",
        "{\"op\":\"group\",\"name\":\"chatroom\",\"members\":[\"alice\",\"bob\"]}",
        "{\"op\":\"send\",\"from\":\"alice\",\"to\":[\"#chatroom\"],\"kind\":\"task\",\"body\":\"hello\",\"ts\":1}",
        "{\"op\":\"send\",\"from\":\"alice\",\"to\":[\"topic:ops\"],\"kind\":\"msg\",\"body\":\"self topic\",\"ts\":2}",
        "{\"op\":\"agent\",\"name\":\"carol\",\"harness\":\"od\",\"caps\":[\"qa\"],\"groups\":[\"chatroom\"],\"topics\":[\"ops\"]}",
        "{\"op\":\"send\",\"from\":\"lead\",\"to\":[\"topic:ops\"],\"kind\":\"msg\",\"body\":\"topic ops\",\"ts\":3}",
        "{\"op\":\"send\",\"from\":\"alice\",\"to\":[\"@bob\"],\"kind\":\"msg\",\"body\":\"direct\",\"ts\":4}",
        "{\"op\":\"send\",\"from\":\"carol\",\"to\":[\"@alice\"],\"kind\":\"task\",\"body\":\"handoff\",\"ts\":9,\"depth\":1,\"chain\":[\"carol\"]}",
        /* lifecycle: carol claims the handoff (id 9); bob tries the same task and loses */
        "{\"op\":\"claim\",\"id\":9,\"agent\":\"alice\",\"now\":1000,\"lease_until\":61000}",
        "{\"op\":\"claim\",\"id\":9,\"agent\":\"carol\",\"now\":1000,\"lease_until\":61000}",
        "{\"op\":\"finish\",\"id\":9,\"agent\":\"alice\",\"ok\":1}",
        /* records are terminal at birth; an abandoned task is terminal too */
        "{\"op\":\"send\",\"from\":\"alice\",\"to\":[\"#chatroom\"],\"kind\":\"progress\",\"body\":\"#3 · 1s\",\"ts\":11,\"reply_to\":3}",
        "{\"op\":\"send\",\"from\":\"bob\",\"to\":[\"#chatroom\"],\"kind\":\"task\",\"body\":\"stale\",\"ts\":12}",
        "{\"op\":\"abandon\",\"id\":14}",
        "{\"op\":\"close\",\"name\":\"bob\",\"ts\":5}",
        "{\"op\":\"send\",\"from\":\"lead\",\"to\":[\"@bob\"],\"kind\":\"msg\",\"body\":\"dropped after close\",\"ts\":6}",
        "{\"op\":\"feedback\",\"from\":\"alice\",\"category\":\"perf\",\"severity\":\"high\",\"title\":\"poll latency\",\"body\":\"batch state diffs\",\"ts\":7}",
        "{\"op\":\"feedback_status\",\"id\":18,\"status\":\"accepted\",\"note\":\"scheduled for v2.3\",\"ts\":8}",
        /* a broadcast that names an agent belongs to that agent only */
        "{\"op\":\"send\",\"from\":\"lead\",\"to\":[\"#chatroom\"],\"kind\":\"task\",\"body\":\"@alice take this\",\"ts\":20}",
        /* an unknown handle leaves the broadcast alone */
        "{\"op\":\"send\",\"from\":\"lead\",\"to\":[\"#chatroom\"],\"kind\":\"task\",\"body\":\"@ghost still everyone\",\"ts\":21}",
        /* @all keeps every recipient */
        "{\"op\":\"send\",\"from\":\"lead\",\"to\":[\"#chatroom\"],\"kind\":\"task\",\"body\":\"@all everybody\",\"ts\":22}",
        /* naming a known agent that is not in this channel reaches nobody */
        "{\"op\":\"send\",\"from\":\"lead\",\"to\":[\"#chatroom\"],\"kind\":\"task\",\"body\":\"@carol please look\",\"ts\":23}",
        /* human identities are not runnable agents: no queue and no agent stub */
        "{\"op\":\"send\",\"from\":\"alice\",\"to\":[\"@lead\"],\"kind\":\"task\",\"body\":\"@lead notify\",\"ts\":30}",
        "{\"op\":\"send\",\"from\":\"lead\",\"to\":[\"#chatroom\"],\"kind\":\"task\",\"body\":\"@alice @lead check\",\"ts\":31}",
        "{\"op\":\"send\",\"from\":\"alice\",\"to\":[\"#chatroom\"],\"kind\":\"report\",\"body\":\"{\\\"v\\\":1,\\\"status\\\":\\\"ok\\\",\\\"narrative\\\":\\\"kache sharded index shipped\\\"}\",\"ts\":32,\"reply_to\":9}",
        "{\"op\":\"events_ack\",\"seq\":26}",
        "{\"op\":\"events_ack\",\"seq\":10}",
        /* content-addressed evidence receipt; the second duplicate must be ignored */
        "{\"op\":\"evidence\",\"digest\":\"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd\",\"receipt_type\":\"test\",\"schema_version\":1,\"source_commit\":\"cccccccccccccccccccccccccccccccccccccccc\",\"criteria_sha256\":\"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\",\"artifact_digest\":\"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd\",\"verification_level\":\"independently_read\",\"producer_principal\":\"alice\",\"verifier_principal\":\"bob\",\"verdict\":\"pass\",\"scope\":\"unit\",\"window\":\"1h\",\"attestation\":\"readback\",\"checks\":{\"ok\":true},\"artifact\":\"evidence-bytes\",\"created_ts\":123,\"expires_ts\":0}",
        "{\"op\":\"evidence\",\"digest\":\"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd\",\"receipt_type\":\"test\",\"schema_version\":1,\"source_commit\":\"cccccccccccccccccccccccccccccccccccccccc\",\"criteria_sha256\":\"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\",\"artifact_digest\":\"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd\",\"verification_level\":\"producer_reported\",\"producer_principal\":\"alice\",\"verifier_principal\":\"\",\"verdict\":\"fail\",\"scope\":\"unit\",\"window\":\"1h\",\"attestation\":\"\",\"checks\":null,\"artifact\":\"evidence-bytes\",\"created_ts\":124,\"expires_ts\":0}",
        "{\"op\":\"evidence_revoke\",\"digest\":\"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd\",\"revoked_by\":\"bob\",\"revoked_ts\":456}",
        ext1, ext2, ext3,
    };
    int n = (int)(sizeof(cmds) / sizeof(cmds[0]));
    int nbase = n - 3;
    long long rev_id = nbase + 1;
    snprintf(ext1, sizeof(ext1), "{\"op\":\"send\",\"from\":\"lead\",\"to\":[\"@alice\"],\"kind\":\"review\",\"body\":\"review diff\",\"ts\":100000,\"reply_to\":9}");
    snprintf(ext2, sizeof(ext2), "{\"op\":\"review_escalate\",\"id\":%lld,\"ts\":700000}", rev_id);
    snprintf(ext3, sizeof(ext3), "{\"op\":\"review_escalate\",\"id\":%lld,\"ts\":701000}", rev_id);
    for (int i = 0; i < n; i++) apply(a, i + 1, cmds[i]);
    /* replay into a second mailbox */
    for (int i = 0; i < n; i++) apply(c, i + 1, cmds[i]);
    char *sa = stmt_snapshot(a);
    char *sc = stmt_snapshot(c);
    CHECK(sa && sc && !strcmp(sa, sc), "replay snapshots differ");
    /* verify routing results in snapshot JSON */
    CHECK(strstr(sa, "\"body\":\"hello\"") != NULL, "hello message missing");
    CHECK(strstr(sa, "\"recipients\":[\"bob\"]") != NULL, "alice group send should reach only bob");
    CHECK(strstr(sa, "\"body\":\"self topic\"") != NULL, "self topic message should exist in log");
    CHECK(strstr(sa, "\"recipients\":[]") != NULL, "self topic message must have empty recipients");
    CHECK(strstr(sa, "\"body\":\"topic ops\"") != NULL && strstr(sa, "\"recipients\":[\"alice\",\"carol\"]") != NULL, "topic ops should reach alice and carol");
    CHECK(strstr(sa, "\"body\":\"dropped after close\"") != NULL && strstr(sa, "\"recipients\":[]") != NULL, "closed bob should be skipped");
    CHECK(strstr(sa, "\"kind\":\"shutdown\"") != NULL, "close must queue shutdown message");
    CHECK(strstr(sa, "\"closed\":1") != NULL, "bob closed flag missing");
    CHECK(strstr(sa, "\"name\":\"bob\"") != NULL && strstr(sa, "\"q\":[16]") != NULL,
          "closing bob must drain stale queued messages and leave only shutdown id 16");
    CHECK(strstr(sa, "\"slots\":3") != NULL, "agent slots missing from snapshot");
    CHECK(strstr(sa, "\"depth\":1") != NULL && strstr(sa, "\"chain\":[\"carol\"]") != NULL, "handoff depth/chain missing from snapshot");
    /* exactly-once lifecycle: one owner, one terminal state, and the log is the
     * only authority (no ack involved) */
    CHECK(strstr(sa, "\"id\":9,\"from\":\"carol\"") != NULL, "handoff message present");
    CHECK(strstr(sa, "\"state\":\"done\"") != NULL, "claimed task must be terminal after finish");
    CHECK(strstr(sa, "\"owner\":\"alice\"") != NULL, "owner must be the lease holder");
    CHECK(strstr(sa, "\"attempts\":1") != NULL, "a lost claim must not bump attempts");
    CHECK(strstr(sa, "\"state\":\"queued\"") != NULL, "untouched messages stay queued");
    CHECK(strstr(sa, "\"body\":\"#3 · 1s\"") == NULL,
          "ephemeral progress must not enter snapshots");
    CHECK(strstr(sa, "\"body\":\"stale\"") != NULL && strstr(sa, "\"state\":\"failed\"") != NULL,
          "the abandoned task is terminal in the log");
    CHECK(strstr(sa, "\"body\":\"@alice take this\"") != NULL
          && strstr(sa, "\"recipients\":[\"alice\"]") != NULL, "mention routing narrows recipients");
    CHECK(strstr(sa, "\"body\":\"@ghost still everyone\",\"chain\":[]") != NULL
          && strstr(sa, "\"recipients\":[\"alice\"]") != NULL, "unknown mention keeps the broadcast");
    CHECK(strstr(sa, "\"body\":\"@all everybody\",\"chain\":[]") != NULL
          && strstr(sa, "\"recipients\":[\"alice\"]") != NULL, "@all keeps the broadcast");
    CHECK(strstr(sa, "\"body\":\"@carol please look\",\"chain\":[]") != NULL
          && strstr(sa, "\"recipients\":[]") != NULL, "a named agent outside the channel is nobody, not everybody");
    CHECK(strstr(sa, "\"name\":\"lead\"") == NULL, "lead must not be materialized as an agent stub");
    CHECK(strstr(sa, "\"recipients\":[\"lead\"") == NULL, "lead must never appear as a work recipient");
    CHECK(strstr(sa, "\"body\":\"@lead notify\"") != NULL
          && strstr(sa, "\"body\":\"@lead notify\",\"chain\":[]") != NULL,
          "direct @lead task must still be recorded");
    CHECK(strstr(sa, "\"body\":\"@alice @lead check\",\"chain\":[]") != NULL
          && strstr(sa, "\"recipients\":[\"alice\"]") != NULL,
          "@lead must not narrow or receive a broadcast; only @alice is addressed");
    int esc_count = 0;
    for (const char *q = sa; (q = strstr(q, "\"kind\":\"review_escalation\",\"to\":[]")) != NULL; q++) esc_count++;
    CHECK(esc_count == 1, "review escalation must be recorded exactly once (dedupe by reply_to), got %d", esc_count);
    CHECK(strstr(sa, "exceeded the 10m SLA") != NULL, "review escalation body missing");
    CHECK(strstr(sa, "\"title\":\"poll latency\"") != NULL && strstr(sa, "\"status\":\"accepted\"") != NULL && strstr(sa, "\"note\":\"scheduled for v2.3\"") != NULL, "feedback and triage status missing in snapshot");
    CHECK(strstr(sa, "\"completion_events\":[") != NULL && strstr(sa, "kache sharded index shipped") != NULL,
          "report must emit Raft-backed completion event");
    CHECK(strstr(sa, "\"kind\":\"review_escalation\",\"status\":\"decision\"") != NULL,
          "review_escalation must emit a human-decision completion event");
    CHECK(strstr(sa, "\"event_ack_seq\":26") != NULL,
          "events_ack must advance monotonically and ignore stale ack seq 10");
    /* content-addressed evidence store: one record per digest, preserved in snapshot */
    int ev_count = 0;
    for (const char *q = sa; (q = strstr(q, "\"digest\":\"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd\"")) != NULL; q++) ev_count++;
    CHECK(ev_count == 1, "duplicate evidence digest must stay idempotent, got %d records", ev_count);
    CHECK(strstr(sa, "\"evidence\":[{") != NULL, "evidence array missing from snapshot");
    CHECK(strstr(sa, "\"artifact\":\"evidence-bytes\"") != NULL, "evidence artifact missing from snapshot");
    CHECK(strstr(sa, "\"checks\":{\"ok\":true}") != NULL, "evidence checks JSON missing from snapshot");
    CHECK(strstr(sa, "\"verification_level\":\"independently_read\"") != NULL
          && strstr(sa, "\"verification_level\":\"producer_reported\"") == NULL,
          "first content-addressed evidence write must win");
    CHECK(strstr(sa, "\"revoked\":true") != NULL && strstr(sa, "\"revoked_by\":\"bob\"") != NULL,
          "evidence revocation must persist in snapshots");
    /* restore snapshot into b then snapshot again: byte-identical */
    CHECK(mb_restore_cb(b, sa, strlen(sa)) == 0, "restore failed");
    char *sb = stmt_snapshot(b);
    CHECK(sb && !strcmp(sa, sb), "snapshot -> restore -> snapshot not identical");
    /* cleared mailbox accepts the replay after restore as well */
    mb_restore_cb(b, sa, strlen(sa));
    char *sb2 = stmt_snapshot(b);
    CHECK(sb2 && !strcmp(sa, sb2), "double restore differs");
    free(sa); free(sc); free(sb); free(sb2);
    mailbox_free(a); mailbox_free(b); mailbox_free(c);
    if (fails) { fprintf(stderr, "%d checks failed\n", fails); return 1; }
    printf("OK: mailbox model routing/identity/close + claim/finish lifecycle + snapshot round-trip + replay determinism\n");
    return 0;
}
