/* mailbox: Raft-backed model + HTTP(S) web/API listeners + OTP sessions.
 *
 * Lock order: raft runtime mutex -> mailbox mutex (apply callback). HTTP
 * handlers therefore never call raft_rt_* while holding mailbox mutex.
 */
#define _GNU_SOURCE
#include "mailbox.h"
#include "raft.h"
#include "tls.h"
#include "httpc.h"
#include "otp.h"
#include "util.h"
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
#include <unistd.h>
#include <errno.h>
#include <signal.h>
#include <ctype.h>
#include <fcntl.h>
#include <time.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <arpa/inet.h>

#define MAX_BODY (8u * 1024 * 1024)
/* A task prompt is work, not a chat line: long descriptions with code and
 * logs are normal. The HTTP frame cap (MAX_BODY, 8 MiB) stays above this, and
 * /v1/state clamps bodies so a large prompt cannot bloat every poll. */
#define MAX_BODY_BYTES (8u * 1024 * 1024)
#define MAX_FEEDBACK_TITLE 160u
#define MAX_FEEDBACK_BODY 4096u
#define MAX_FEEDBACK_NOTE 512u
#define MAX_TARGETS 32
#define MAX_GROUP_MEMBERS 64
#define SESSION_TTL_MS (14LL * 24 * 3600 * 1000)
#define ONLINE_WINDOW_MS 45000
#define MAX_AGENT_SLOTS 16
#define MAX_DEPTH 16
#define REVIEW_SLA_MS (10LL * 60 * 1000)
#define REVIEW_SLA_SCAN_MS 5000
#define METRIC_SAMPLES 256
#define MAX_EVIDENCE_ARTIFACT (256u * 1024u)
#define MAX_EVIDENCE_CHECKS (64u * 1024u)
#define MAX_EVIDENCE_RECORDS 1024
#define MAX_EVIDENCE_TOTAL_BYTES (64u * 1024u * 1024u)

enum metric_id {
    M_STATE = 0, M_SEND, M_POLL, M_ACK, M_REGISTER, M_GROUP, M_FEEDBACK,
    M_PROPOSE, M_READ_INDEX, M_FORWARD, M_COUNT
};
static const char *metric_names[M_COUNT] = {
    "state", "send", "poll", "ack", "register", "group", "feedback",
    "raft_propose", "raft_read_index", "forward"
};

typedef struct {
    uint64_t count;
    uint64_t errors;
    uint64_t total_ms;
    uint32_t max_ms;
    uint32_t samples[METRIC_SAMPLES];
    int sample_n;
    int sample_idx;
} metric_slot;

typedef struct {
    long long id;
    char *from;
    char *category;
    char *severity;
    char *title;
    char *body;
    char *status;
    char *note;
    long long ts;
    long long updated_ts;
} feedback_t;

typedef struct { char **v; int n; } strlist;

typedef struct {
    char *name;
    char *harness;
    strlist caps, groups, topics;
    long long *q;
    int qn, qcap;
    long long reg_idx;
    int closed;
    int slots;              /* declared parallel workers, 1..MAX_AGENT_SLOTS */
    long long last_seen_ms;
} agent_t;

typedef struct { char *name; strlist members; long long idx; } group_t;

typedef struct {
    long long id;
    char *from;
    strlist to, recipients;
    char *kind, *body;
    long long ts, reply_to;
    int depth;              /* handoff depth: 0 = human/root task */
    strlist chain;          /* agents already involved, root first */
    /* Task lifecycle, replicated. Delivery (poll) is a view of this state, not
     * the permission to execute: a claim is serialized by the log, so the same
     * task can never run twice. */
    char *state;            /* queued | running | done | failed */
    char *owner;            /* agent holding the lease while running */
    long long lease_until_ms;
    int attempts;
} message_t;

typedef struct session { char token[65]; long long expires_ms; struct session *next; } session_t;

#define MAX_LIVE_PROG 128
#define MAX_COMPLETION_EVENTS 1024
typedef struct {
    long long seq;
    long long msg_id;
    long long reply_to;
    long long root_id;
    char *from;
    char *kind;
    char *status;
    char *summary;
    long long ts;
} completion_event_t;

/* Content-addressed evidence receipt. `artifact` holds the stored bytes whose
 * SHA-256 is `artifact_digest`; `digest` is the content address (same value). */
typedef struct {
    char digest[65];
    char *receipt_type;
    int schema_version;
    char *source_commit;
    char *target_sha;
    char *criteria_sha256;
    char *artifact_digest;
    char *verification_level;
    char *producer_principal;
    char *verifier_principal;
    char *verdict;
    char *scope;
    char *window;
    char *attestation;
    char *checks;          /* compact JSON text or NULL */
    char *artifact;
    size_t artifact_len;
    long long created_ts;
    long long expires_ts;
    int revoked;
    char *revoked_by;
    long long revoked_ts;
} evidence_t;

typedef struct {
    long long reports;
    long long updated_ms;
    uint32_t render_p95_ms;
    uint32_t poll_p95_ms;
    uint64_t notify_delivered;
    uint64_t notify_suppressed;
    uint64_t notify_blocked;
    uint64_t notify_errors;
    uint32_t long_tasks;
    uint32_t state_bytes;
} fe_metrics_t;

typedef struct {
    int used;
    long long task_id;
    long long ts;
    long long seq;
    char from[64];
    char *body;
    size_t body_len;
} live_prog_t;

struct mailbox {
    pthread_mutex_t mu;
    pthread_mutex_t evidence_mu; /* serializes evidence check-and-propose; lock before mu */
    pthread_cond_t cv;
    raft_runtime *rt;
    mailbox_config cfg;
    char *base_path;
    int node_id;
    long long started_ms;

    agent_t *agents; int n_agents;
    group_t *groups; int n_groups;
    message_t **msgs; int n_msgs, cap_msgs;
    feedback_t **feedbacks; int n_feedbacks, cap_feedbacks;
    completion_event_t **events; int n_events, cap_events;
    evidence_t **evidence; int n_evidence, cap_evidence;
    long long event_ack_seq;
    fe_metrics_t fe;
    metric_slot metrics[M_COUNT];
    live_prog_t live_prog[MAX_LIVE_PROG];
    long long live_prog_seq;

    session_t *sessions;
    char totp_secret[64];
    int otp_configured;
    uint64_t otp_last_counter;
    long long login_window_ms;
    int login_fails;

    int web_fd, api_fd;
    pthread_t web_tid, api_tid, sla_tid;
    tls_ctx *api_srv_ctx;
    int stop, started;
    int sla_started;
    int active_conns;
};

static long long now_ms(void) { return now_mono_ms(); }
static long long wall_ms(void) { return now_wall_ms(); }
static void logmsg(const char *fmt, ...) {
    va_list ap; va_start(ap, fmt);
    fprintf(stderr, "[mailbox] "); vfprintf(stderr, fmt, ap); fprintf(stderr, "\n");
    va_end(ap);
}

/* ---------------- validation ---------------- */
static int valid_token(const char *s, size_t max_len) {
    if (!s || !*s) return 0;
    size_t n = strlen(s);
    if (n > max_len) return 0;
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        if (!isalnum(*p) && *p != '-' && *p != '_' && *p != '.') return 0;
    }
    return 1;
}
static int valid_name(const char *s) { return valid_token(s, 64); }
static int valid_kind(const char *s) { return valid_token(s, 32); }
static int valid_target(const char *t) {
    if (!t || !*t) return 0;
    if (!strcmp(t, "*") || !strcmp(t, "all")) return 1;
    if (t[0] == '#') return valid_name(t + 1);
    if (!strncmp(t, "topic:", 6)) return valid_token(t + 6, 64);
    return valid_name(t[0] == '@' ? t + 1 : t);
}
static int valid_list(const strlist *l, size_t max_items) {
    if (l->n > (int)max_items) return 0;
    for (int i = 0; i < l->n; i++) if (!valid_token(l->v[i], 64)) return 0;
    return 1;
}
static int valid_hex_len(const char *s, size_t n) {
    if (!s || strlen(s) != n) return 0;
    for (const char *p = s; *p; p++) {
        if (!((*p >= '0' && *p <= '9') || (*p >= 'a' && *p <= 'f'))) return 0;
    }
    return 1;
}
static int valid_commit_hex(const char *s) { return valid_hex_len(s, 40) || valid_hex_len(s, 64); }
static int valid_receipt_type(const char *s) {
    static const char *types[] = {
        "gate_dev", "gate_release", "test", "deploy", "soak",
        "review", "readback", "audit", "benchmark", "verification",
    };
    if (!s || !*s) return 0;
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++) {
        if (!strcmp(s, types[i])) return 1;
    }
    return 0;
}
static int valid_evidence_level(const char *s) {
    return s && (!strcmp(s, "producer_reported") || !strcmp(s, "service_attested")
                 || !strcmp(s, "independently_read"));
}
static int valid_evidence_verdict(const char *s) {
    return s && (!strcmp(s, "pass") || !strcmp(s, "fail") || !strcmp(s, "warn")
                 || !strcmp(s, "waiting") || !strcmp(s, "unknown"));
}
static int valid_principal(const char *s) {
    if (!s || !*s || strlen(s) > 128) return 0;
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        if (!(isalnum(*p) || *p == '.' || *p == '_' || *p == '-' || *p == ':' || *p == '@')) return 0;
    }
    return 1;
}
static int valid_scope_str(const char *s) {
    if (!s || !*s || strlen(s) > 128) return 0;
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        if (!(isalnum(*p) || *p == '.' || *p == '_' || *p == '-' || *p == ':'
              || *p == '/' || *p == '=' || *p == '+' || *p == '@')) return 0;
    }
    return 1;
}
static int same_opt_str(const char *a, const char *b) {
    if (!a || !*a) return !b || !*b;
    if (!b) return 0;
    return !strcmp(a, b);
}
/* Monotonic trust tiers: producer upload < verifier service < independent readback. */
static int evidence_tier_rank(const char *level) {
    if (!level) return 0;
    if (!strcmp(level, "producer_reported")) return 1;
    if (!strcmp(level, "service_attested")) return 2;
    if (!strcmp(level, "independently_read")) return 3;
    return 0;
}
static int evidence_is_attested(const evidence_t *e) {
    return e && e->verification_level && strcmp(e->verification_level, "producer_reported") != 0;
}
static int valid_attestation(const char *s) {
    if (!s) return 0;
    size_t n = strlen(s);
    if (n == 0 || n > 512) return 0;
    int non_space = 0;
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        if (*p < 0x20 || *p == 0x7f) return 0;
        if (!isspace(*p)) non_space = 1;
    }
    return non_space;
}

/* ---------------- strlist ---------------- */
static void sl_free(strlist *l) {
    for (int i = 0; i < l->n; i++) free(l->v[i]);
    free(l->v); l->v = NULL; l->n = 0;
}
static void sl_push(strlist *l, const char *s) {
    l->v = xrealloc(l->v, sizeof(char *) * (size_t)(l->n + 1));
    l->v[l->n++] = xstrdup(s);
}
static int sl_has(const strlist *l, const char *s) {
    for (int i = 0; i < l->n; i++) if (!strcmp(l->v[i], s)) return 1;
    return 0;
}
static void sl_from_jval(strlist *l, const jval *v) {
    sl_free(l);
    if (!v) return;
    if (j_type(v) == J_ARR) {
        for (int i = 0; i < j_len(v); i++) {
            const char *s = j_str(j_at(v, i), NULL);
            if (s && *s) sl_push(l, s);
        }
    } else if (j_type(v) == J_STR) {
        const char *s = j_str(v, "");
        while (*s) {
            const char *c = strchr(s, ',');
            size_t n = c ? (size_t)(c - s) : strlen(s);
            while (n > 0 && isspace((unsigned char)*s)) { s++; n--; }
            while (n > 0 && isspace((unsigned char)s[n - 1])) n--;
            if (n > 0) { char *t = xstrndup(s, n); sl_push(l, t); free(t); }
            if (!c) break;
            s = c + 1;
        }
    }
}
static void sb_strlist(sb *b, const strlist *l) {
    sb_putc(b, '[');
    for (int i = 0; i < l->n; i++) { if (i) sb_putc(b, ','); sb_json_str(b, l->v[i], strlen(l->v[i])); }
    sb_putc(b, ']');
}

/* ---------------- model helpers (mu held) ---------------- */
/* Human/system identities are not runnable agents: never queue work to them
 * and never materialize an agent stub for them. */
static int is_human_identity(const char *name) {
    return name && (!strcmp(name, "lead") || !strcmp(name, "system"));
}
static agent_t *find_agent(mailbox *m, const char *name) {
    for (int i = 0; i < m->n_agents; i++) if (!strcmp(m->agents[i].name, name)) return &m->agents[i];
    return NULL;
}
static agent_t *ensure_agent(mailbox *m, const char *name) {
    agent_t *a = find_agent(m, name);
    if (a) return a;
    m->agents = xrealloc(m->agents, sizeof(agent_t) * (size_t)(m->n_agents + 1));
    a = &m->agents[m->n_agents++];
    memset(a, 0, sizeof(*a));
    a->name = xstrdup(name);
    a->harness = xstrdup("");
    return a;
}
static group_t *find_group(mailbox *m, const char *name) {
    for (int i = 0; i < m->n_groups; i++) if (!strcmp(m->groups[i].name, name)) return &m->groups[i];
    return NULL;
}
static group_t *ensure_group(mailbox *m, const char *name) {
    group_t *g = find_group(m, name);
    if (g) return g;
    m->groups = xrealloc(m->groups, sizeof(group_t) * (size_t)(m->n_groups + 1));
    g = &m->groups[m->n_groups++];
    memset(g, 0, sizeof(*g));
    g->name = xstrdup(name);
    return g;
}
static void agent_queue_push(agent_t *a, long long id) {
    if (a->qn == a->qcap) {
        a->qcap = a->qcap ? a->qcap * 2 : 16;
        a->q = xrealloc(a->q, sizeof(long long) * (size_t)a->qcap);
    }
    a->q[a->qn++] = id;
}
static void agent_queue_remove(agent_t *a, long long id) {
    int j = 0;
    for (int i = 0; i < a->qn; i++) if (a->q[i] != id) a->q[j++] = a->q[i];
    a->qn = j;
}
static message_t *find_msg(mailbox *m, long long id) {
    for (int i = m->n_msgs - 1; i >= 0; i--) if (m->msgs[i]->id == id) return m->msgs[i];
    return NULL;
}
/* Count genuinely waiting (claimable) entries in an agent's queue.
 * a->q retains running tasks so expired leases can be re-delivered by poll,
 * but a running task with an active lease is occupying a slot, not waiting
 * for one. Reporting raw a->qn caused the UI to show "queued N" alongside
 * idle slots and caused the todo-scheduler to double-subtract running slots. */
static int is_record_kind(const char *kind) {
    return kind && (!strcmp(kind, "progress") || !strcmp(kind, "report")
        || !strcmp(kind, "status") || !strcmp(kind, "review_escalation")
        || !strcmp(kind, "feedback"));
}
static int agent_pending_count(mailbox *m, const agent_t *a, long long wnow) {
    int n = 0;
    for (int i = 0; i < a->qn; i++) {
        message_t *msg = find_msg(m, a->q[i]);
        if (!msg) continue;
        if (is_record_kind(msg->kind)) continue;
        if (a->closed && strcmp(msg->kind, "shutdown")) continue;
        int deliverable = !msg->state || !strcmp(msg->state, "queued")
            || (!strcmp(msg->state, "running") && msg->lease_until_ms < wnow);
        if (deliverable) n++;
    }
    return n;
}
/* Poll priority: control/shutdown first, then the dedicated reviewer's
 * `review` work, then normal tasks, chat messages and low-priority probes.
 * Stable within a priority by ascending message id (queue/FIFO order). */
static int message_priority(const char *kind) {
    if (!kind) return 5;
    if (!strcmp(kind, "control") || !strcmp(kind, "shutdown")) return 0;
    if (!strcmp(kind, "review")) return 1;
    if (!strcmp(kind, "task")) return 2;
    if (!strcmp(kind, "msg")) return 3;
    if (!strcmp(kind, "probe")) return 4;
    return 5;
}
typedef struct { int idx; int pr; long long id; } poll_pick_t;
static int poll_pick_cmp(const void *a, const void *b) {
    const poll_pick_t *pa = a, *pb = b;
    if (pa->pr != pb->pr) return pa->pr < pb->pr ? -1 : 1;
    if (pa->id != pb->id) return pa->id < pb->id ? -1 : 1;
    return pa->idx < pb->idx ? -1 : (pa->idx > pb->idx);
}
static int review_escalated_locked(mailbox *m, long long review_id) {
    for (int i = m->n_msgs - 1; i >= 0; i--) {
        message_t *msg = m->msgs[i];
        if (!strcmp(msg->kind, "review_escalation") && msg->reply_to == review_id) return 1;
    }
    return 0;
}
static void add_recipient(strlist *rec, const char *name) {
    if (!name || !*name) return;
    if (!sl_has(rec, name)) sl_push(rec, name);
}
static void metric_record(mailbox *m, int id, long long dur_ms, int is_err) {
    if (id < 0 || id >= M_COUNT) return;
    if (dur_ms < 0) dur_ms = 0;
    uint32_t d = dur_ms > 0xFFFFFFFFLL ? 0xFFFFFFFFu : (uint32_t)dur_ms;
    pthread_mutex_lock(&m->mu);
    metric_slot *s = &m->metrics[id];
    s->count++;
    if (is_err) s->errors++;
    s->total_ms += d;
    if (d > s->max_ms) s->max_ms = d;
    s->samples[s->sample_idx] = d;
    s->sample_idx = (s->sample_idx + 1) % METRIC_SAMPLES;
    if (s->sample_n < METRIC_SAMPLES) s->sample_n++;
    pthread_mutex_unlock(&m->mu);
}
static void feedback_free(feedback_t *fb) {
    free(fb->from); free(fb->category); free(fb->severity);
    free(fb->title); free(fb->body); free(fb->status); free(fb->note);
    free(fb);
}
static feedback_t *find_feedback(mailbox *m, long long id) {
    for (int i = m->n_feedbacks - 1; i >= 0; i--) if (m->feedbacks[i]->id == id) return m->feedbacks[i];
    return NULL;
}
static void evidence_free(evidence_t *e) {
    if (!e) return;
    free(e->receipt_type); free(e->source_commit); free(e->target_sha);
    free(e->criteria_sha256); free(e->artifact_digest);
    free(e->verification_level); free(e->producer_principal);
    free(e->verifier_principal); free(e->verdict); free(e->scope);
    free(e->window); free(e->attestation); free(e->checks);
    free(e->artifact); free(e->revoked_by);
    free(e);
}
static evidence_t *find_evidence(mailbox *m, const char *digest) {
    if (!digest || !*digest) return NULL;
    for (int i = 0; i < m->n_evidence; i++) {
        if (!strcmp(m->evidence[i]->digest, digest)) return m->evidence[i];
    }
    return NULL;
}
static void evidence_insert_locked(mailbox *m, evidence_t *e) {
    if (find_evidence(m, e->digest)) return; /* content-addressed: idempotent */
    if (m->n_evidence == m->cap_evidence) {
        m->cap_evidence = m->cap_evidence ? m->cap_evidence * 2 : 32;
        m->evidence = xrealloc(m->evidence, sizeof(evidence_t *) * (size_t)m->cap_evidence);
    }
    m->evidence[m->n_evidence++] = e;
}
static void message_free(message_t *msg) {
    free(msg->from); free(msg->kind); free(msg->body);
    free(msg->state); free(msg->owner);
    sl_free(&msg->to); sl_free(&msg->recipients);
    sl_free(&msg->chain);
    free(msg);
}
static void completion_event_free(completion_event_t *ev) {
    if (!ev) return;
    free(ev->from); free(ev->kind); free(ev->status); free(ev->summary);
    free(ev);
}
static long long msg_root(mailbox *m, long long id);

static void record_completion_event_locked(mailbox *m, const message_t *msg) {
    if (!msg || !msg->from) return;
    int is_escalation = msg->kind && !strcmp(msg->kind, "review_escalation");
    if (is_human_identity(msg->from) && !(is_escalation && !strcmp(msg->from, "system"))) return;
    completion_event_t *ev = xcalloc(1, sizeof(*ev));
    ev->seq = msg->id;
    ev->msg_id = msg->id;
    ev->reply_to = msg->reply_to > 0 ? msg->reply_to : msg->id;
    ev->root_id = msg_root(m, msg->id);
    if (ev->root_id <= 0) ev->root_id = ev->reply_to;
    ev->from = xstrdup(msg->from);
    ev->kind = xstrdup(msg->kind ? msg->kind : "report");
    ev->ts = msg->ts;
    const char *body = msg->body ? msg->body : "";
    /* Fast bounded scan of JSON report head for status & narrative preview. */
    char status_buf[32] = "ok";
    if (msg->kind && !strcmp(msg->kind, "review_escalation")) {
        snprintf(status_buf, sizeof(status_buf), "decision");
    } else {
        const char *sp = strstr(body, "\"status\":\"");
        if (sp && (size_t)(sp - body) < 512) {
            sp += 10;
            size_t si = 0;
            while (sp[si] && sp[si] != '"' && si + 1 < sizeof(status_buf)) { status_buf[si] = sp[si]; si++; }
            status_buf[si] = 0;
        }
    }
    ev->status = xstrdup(status_buf);
    const char *src = body;
    const char *np = strstr(body, "\"narrative\":\"");
    if (np && (size_t)(np - body) < 1024) src = np + 13;
    char sum[241];
    size_t si = 0;
    for (size_t i = 0; src[i] && si + 1 < sizeof(sum); i++) {
        if (src != body && src[i] == '"') break;
        if (src != body && src[i] == '\\' && src[i + 1]) {
            char nxt = src[++i];
            if (nxt == 'n' || nxt == 'r' || nxt == 't') sum[si++] = ' ';
            else sum[si++] = nxt;
        } else if (src[i] == '\n' || src[i] == '\r') {
            sum[si++] = ' ';
        } else {
            sum[si++] = src[i];
        }
    }
    while (si > 0 && ((unsigned char)sum[si - 1] & 0xC0) == 0x80) si--;
    if (si > 0 && ((unsigned char)sum[si - 1] & 0x80) != 0) {
        /* Trim incomplete trailing UTF-8 lead byte if any. */
        unsigned char c = (unsigned char)sum[si - 1];
        if ((c & 0xE0) == 0xC0 || (c & 0xF0) == 0xE0 || (c & 0xF8) == 0xF0) si--;
    }
    sum[si] = 0;
    ev->summary = xstrdup(sum);
    if (m->n_events >= MAX_COMPLETION_EVENTS) {
        completion_event_free(m->events[0]);
        memmove(m->events, m->events + 1, sizeof(completion_event_t *) * (size_t)(m->n_events - 1));
        m->n_events--;
    }
    if (m->n_events == m->cap_events) {
        m->cap_events = m->cap_events ? m->cap_events * 2 : 64;
        m->events = xrealloc(m->events, sizeof(completion_event_t *) * (size_t)m->cap_events);
    }
    m->events[m->n_events++] = ev;
}
static void clear_state(mailbox *m) {
    for (int i = 0; i < m->n_agents; i++) {
        free(m->agents[i].name); free(m->agents[i].harness);
        sl_free(&m->agents[i].caps); sl_free(&m->agents[i].groups); sl_free(&m->agents[i].topics);
        free(m->agents[i].q);
    }
    free(m->agents); m->agents = NULL; m->n_agents = 0;
    for (int i = 0; i < m->n_groups; i++) { free(m->groups[i].name); sl_free(&m->groups[i].members); }
    free(m->groups); m->groups = NULL; m->n_groups = 0;
    for (int i = 0; i < m->n_msgs; i++) message_free(m->msgs[i]);
    free(m->msgs); m->msgs = NULL; m->n_msgs = 0; m->cap_msgs = 0;
    for (int i = 0; i < MAX_LIVE_PROG; i++) { free(m->live_prog[i].body); m->live_prog[i].body = NULL; m->live_prog[i].used = 0; }
    for (int i = 0; i < m->n_feedbacks; i++) feedback_free(m->feedbacks[i]);
    free(m->feedbacks); m->feedbacks = NULL; m->n_feedbacks = 0; m->cap_feedbacks = 0;
    for (int i = 0; i < m->n_events; i++) completion_event_free(m->events[i]);
    free(m->events); m->events = NULL; m->n_events = 0; m->cap_events = 0;
    for (int i = 0; i < m->n_evidence; i++) evidence_free(m->evidence[i]);
    free(m->evidence); m->evidence = NULL; m->n_evidence = 0; m->cap_evidence = 0;
    m->event_ack_seq = 0;
}

/* Ephemeral in-memory progress table (never enters Raft log or snapshots). */
static void live_prog_clear_locked(mailbox *m, long long task_id, const char *from) {
    for (int i = 0; i < MAX_LIVE_PROG; i++) {
        if (!m->live_prog[i].used || m->live_prog[i].task_id != task_id) continue;
        if (from && *from && strcmp(m->live_prog[i].from, from) != 0) continue;
        free(m->live_prog[i].body);
        memset(&m->live_prog[i], 0, sizeof(m->live_prog[i]));
    }
}

/* Single source of truth: a live_progress entry is never active once the
 * authoritative Raft task reaches a terminal state ("done"/"failed") or is
 * owned by a different agent. Explicit release/finish/abandon/takeover also
 * evict the entry immediately via live_prog_clear_locked(). */
static int live_prog_is_active_locked(mailbox *m, const live_prog_t *lp, long long lp_now) {
    if (!lp || !lp->used || !lp->body) return 0;
    if (lp->ts > 0 && lp_now - lp->ts > 12LL * 3600LL * 1000LL) return 0;
    message_t *msg = find_msg(m, lp->task_id);
    if (msg) {
        if (msg->state && (!strcmp(msg->state, "done") || !strcmp(msg->state, "failed"))) return 0;
        if (msg->owner && *msg->owner && strcmp(msg->owner, lp->from) != 0) return 0;
    }
    return 1;
}

/* Priority trace lines (assistant text `>>` and warnings `!!`) are compact and
 * high-signal; always retain them in full when bounding a live run's trace. */
static int is_priority_prog_line(const char *s, size_t len) {
    if (len >= 3 && (!memcmp(s, ">> ", 3) || !memcmp(s, "!! ", 3))) return 1;
    if (len >= 5 && s[0] == '+') {
        const char *sp = memchr(s, ' ', len);
        if (sp) {
            size_t rem = len - (size_t)(sp + 1 - s);
            if (rem >= 3 && (!memcmp(sp + 1, ">> ", 3) || !memcmp(sp + 1, "!! ", 3))) return 1;
        }
    }
    return 0;
}

static void trim_live_prog_preserve_priority(sb *merged, size_t limit) {
    if (merged->len <= limit) return;
    const char *h_end = strchr(merged->s, '\n');
    if (!h_end) return;
    size_t hlen = (size_t)(h_end - merged->s);
    const char *p = h_end + 1;
    const char *end = merged->s + merged->len;
    size_t cap = 256, n = 0;
    const char **starts = xmalloc(cap * sizeof(*starts));
    size_t *lens = xmalloc(cap * sizeof(*lens));
    unsigned char *prio = xmalloc(cap * sizeof(*prio));
    while (p < end) {
        const char *nl = memchr(p, '\n', (size_t)(end - p));
        size_t llen = nl ? (size_t)(nl - p) : (size_t)(end - p);
        if (n == cap) {
            cap *= 2;
            starts = xrealloc(starts, cap * sizeof(*starts));
            lens = xrealloc(lens, cap * sizeof(*lens));
            prio = xrealloc(prio, cap * sizeof(*prio));
        }
        starts[n] = p;
        lens[n] = llen;
        prio[n] = (unsigned char)is_priority_prog_line(p, llen);
        n++;
        p = nl ? nl + 1 : end;
    }
    size_t excess = merged->len - limit;
    unsigned char *drop = xcalloc(n ? n : 1, 1);
    /* Pass 1: drop oldest non-priority (tool/output) lines until within budget. */
    for (size_t i = 0; i < n && excess > 0; i++) {
        if (prio[i]) continue;
        drop[i] = 1;
        size_t cost = lens[i] + 1;
        excess = cost >= excess ? 0 : excess - cost;
    }
    sb trimmed; sb_init(&trimmed);
    sb_putn(&trimmed, merged->s, hlen);
    for (size_t i = 0; i < n; i++) {
        if (drop[i]) continue;
        sb_putc(&trimmed, '\n');
        sb_putn(&trimmed, starts[i], lens[i]);
    }
    free(starts); free(lens); free(prio); free(drop);
    sb_free(merged);
    *merged = trimmed;
}

static void live_prog_put_locked(mailbox *m, long long task_id, const char *from, long long ts, const char *body) {
    int slot = -1, oldest = 0;
    long long oldest_ts = 0;
    for (int i = 0; i < MAX_LIVE_PROG; i++) {
        if (m->live_prog[i].used && m->live_prog[i].task_id == task_id && !strcmp(m->live_prog[i].from, from)) {
            slot = i;
            break;
        }
        if (!m->live_prog[i].used && slot < 0) slot = i;
        if (m->live_prog[i].used && (oldest_ts == 0 || m->live_prog[i].ts < oldest_ts)) {
            oldest_ts = m->live_prog[i].ts;
            oldest = i;
        }
    }
    if (slot < 0) slot = oldest;
    live_prog_t *lp = &m->live_prog[slot];
    const char *nl = strchr(body, '\n');
    sb merged; sb_init(&merged);
    if (lp->used && !nl && lp->body && lp->body[0]) {
        /* Header-only keep-alive: update header line, keep accumulated trace lines. */
        const char *old_nl = strchr(lp->body, '\n');
        sb_puts(&merged, body);
        if (old_nl) sb_puts(&merged, old_nl);
    } else if (lp->used && nl && lp->body && lp->body[0]) {
        /* Delta update: keep new header + previous trace + new lines (bounded to 24 KiB). */
        const char *old_nl = strchr(lp->body, '\n');
        sb_putn(&merged, body, (size_t)(nl - body));
        if (old_nl) sb_puts(&merged, old_nl);
        const char *new_lines = nl + 1;
        const char *next_nl = strchr(new_lines, '\n');
        if (old_nl && next_nl) {
            size_t first_len = (size_t)(next_nl - new_lines);
            size_t old_len = strlen(old_nl);
            if (first_len > 0 && old_len >= first_len && !memcmp(old_nl + old_len - first_len, new_lines, first_len)) {
                sb_puts(&merged, next_nl);
            } else {
                sb_puts(&merged, nl);
            }
        } else {
            sb_puts(&merged, nl);
        }
    } else {
        sb_puts(&merged, body);
    }
    /* Keep bounded to 256 KiB per live run while preserving 100% of text (>>) and warning (!!) lines. */
    trim_live_prog_preserve_priority(&merged, 262144u);
    free(lp->body);
    lp->used = 1;
    lp->task_id = task_id;
    lp->ts = ts;
    lp->seq = ++m->live_prog_seq;
    snprintf(lp->from, sizeof(lp->from), "%s", from);
    lp->body = merged.s;
    lp->body_len = merged.len;
}

static void apply_command(mailbox *m, long long index, const char *data, size_t len) {
    char *tmp = xstrndup(data, len);
    jval *cmd = json_parse(tmp);
    free(tmp);
    if (!cmd) return;
    const char *op = j_str(j_get(cmd, "op"), "");
    if (!strcmp(op, "agent")) {
        const char *name = j_str(j_get(cmd, "name"), "");
        if (*name) {
            agent_t *a = ensure_agent(m, name);
            free(a->harness);
            a->harness = xstrdup(j_str(j_get(cmd, "harness"), ""));
            long long slots = j_int(j_get(cmd, "slots"), 1);
            a->slots = slots < 1 ? 1 : (slots > MAX_AGENT_SLOTS ? MAX_AGENT_SLOTS : (int)slots);
            sl_from_jval(&a->caps, j_get(cmd, "caps"));
            sl_from_jval(&a->groups, j_get(cmd, "groups"));
            sl_from_jval(&a->topics, j_get(cmd, "topics"));
            a->closed = 0;
            a->reg_idx = index;
            a->last_seen_ms = now_mono_ms();
        }
    } else if (!strcmp(op, "group")) {
        const char *name = j_str(j_get(cmd, "name"), "");
        if (*name) {
            group_t *g = ensure_group(m, name);
            sl_from_jval(&g->members, j_get(cmd, "members"));
            g->idx = index;
        }
    } else if (!strcmp(op, "send")) {
        const char *from = j_str(j_get(cmd, "from"), "");
        const char *kind = j_str(j_get(cmd, "kind"), "msg");
        const char *body = j_str(j_get(cmd, "body"), "");
        long long ts = j_int(j_get(cmd, "ts"), 0);
        long long reply_to = j_int(j_get(cmd, "reply_to"), 0);
        message_t *msg = xcalloc(1, sizeof(*msg));
        msg->id = index;
        msg->from = xstrdup(from);
        msg->kind = xstrdup(kind);
        msg->body = xstrdup(body);
        msg->ts = ts;
        msg->reply_to = reply_to;
        msg->depth = (int)j_int(j_get(cmd, "depth"), 0);
        msg->state = xstrdup("queued");
        msg->owner = xstrdup("");
        msg->lease_until_ms = 0;
        msg->attempts = 0;
        sl_from_jval(&msg->chain, j_get(cmd, "chain"));
        sl_from_jval(&msg->to, j_get(cmd, "to"));
        /* Records are for readers, not workers: progress, report and status are
         * painted in the feed and never carry work, so queueing them to every
         * group member only makes each agent spend requests claiming and
         * finishing them — which is also what delays a control message. */
        int is_record = is_record_kind(kind);
        int is_shutdown = !strcmp(kind, "shutdown");
        (void)is_record;
        int broadcast = 0;
        for (int i = 0; i < msg->to.n; i++) {
            const char *t = msg->to.v[i];
            if (t[0] == '#') {
                broadcast = 1;
                group_t *g = find_group(m, t + 1);
                if (g) {
                    for (int k = 0; k < g->members.n; k++) {
                        if (!strcmp(g->members.v[k], from)) continue;
                        if (is_human_identity(g->members.v[k])) continue;
                        agent_t *a = find_agent(m, g->members.v[k]);
                        if (a && a->closed && !is_shutdown) continue;
                        add_recipient(&msg->recipients, g->members.v[k]);
                    }
                } else {
                    for (int ai = 0; ai < m->n_agents; ai++) {
                        agent_t *a = &m->agents[ai];
                        if (!strcmp(a->name, from) || (a->closed && !is_shutdown)) continue;
                        if (is_human_identity(a->name)) continue;
                        if (sl_has(&a->groups, t + 1)) add_recipient(&msg->recipients, a->name);
                    }
                }
            } else if (!strncmp(t, "topic:", 6)) {
                broadcast = 1;
                const char *topic = t + 6;
                for (int ai = 0; ai < m->n_agents; ai++) {
                    agent_t *a = &m->agents[ai];
                    if (!strcmp(a->name, from) || (a->closed && !is_shutdown)) continue;
                    if (is_human_identity(a->name)) continue;
                    if (sl_has(&a->topics, topic)) add_recipient(&msg->recipients, a->name);
                }
            } else if (!strcmp(t, "*") || !strcmp(t, "all")) {
                broadcast = 1;
                for (int ai = 0; ai < m->n_agents; ai++) {
                    agent_t *a = &m->agents[ai];
                    if (!strcmp(a->name, from) || (a->closed && !is_shutdown)) continue;
                    if (is_human_identity(a->name)) continue;
                    add_recipient(&msg->recipients, a->name);
                }
            } else {
                const char *name = t[0] == '@' ? t + 1 : t;
                if (is_human_identity(name)) continue;
                agent_t *a = find_agent(m, name);
                if (a && a->closed && !is_shutdown) continue;
                add_recipient(&msg->recipients, name);
            }
        }
        /* A broadcast that names agents belongs only to those agents: the
         * channel decides who can be addressed in it, and naming an agent that
         * is not in this channel addresses nobody rather than everybody. A
         * handle that names no known agent at all is text, not an address, and
         * leaves the broadcast as it was. */
        if (broadcast) {
            int all_named = 0;
            strlist named = {0};
            const char *p = msg->body;
            while ((p = strchr(p, '@')) != NULL) {
                int boundary = (p == msg->body) || !(isalnum((unsigned char)p[-1]) || p[-1] == '_');
                const char *q = p + 1;
                if (boundary) {
                    while (isalnum((unsigned char)*q) || *q == '-' || *q == '_' || *q == '.') q++;
                    if (q > p + 1) {
                        char name[128];
                        size_t n = (size_t)(q - (p + 1));
                        if (n >= sizeof(name)) n = sizeof(name) - 1;
                        memcpy(name, p + 1, n); name[n] = 0;
                        if (!strcmp(name, "all") || !strcmp(name, "everyone")) { all_named = 1; break; }
                        agent_t *known = find_agent(m, name);
                        if (known && !is_human_identity(name) && !sl_has(&named, name)) sl_push(&named, name);
                    }
                } else {
                    q = p + 1;
                }
                p = q;
            }
            if (!all_named && named.n > 0) {
                strlist kept = {0};
                for (int i = 0; i < msg->recipients.n; i++) {
                    if (sl_has(&named, msg->recipients.v[i])) sl_push(&kept, msg->recipients.v[i]);
                }
                sl_free(&msg->recipients);
                msg->recipients = kept;
            }
            sl_free(&named);
        }
        {
            strlist kept = {0};
            for (int i = 0; i < msg->recipients.n; i++) {
                if (!is_human_identity(msg->recipients.v[i])) sl_push(&kept, msg->recipients.v[i]);
            }
            sl_free(&msg->recipients);
            msg->recipients = kept;
        }
        if (m->n_msgs == m->cap_msgs) {
            m->cap_msgs = m->cap_msgs ? m->cap_msgs * 2 : 64;
            m->msgs = xrealloc(m->msgs, sizeof(message_t *) * (size_t)m->cap_msgs);
        }
        if (msg->recipients.n == 0 || is_record) {
            /* Nobody has work to do, or the kind is a record for readers:
             * a log entry, not a task. */
            free(msg->state); msg->state = xstrdup("done");
        }
        m->msgs[m->n_msgs++] = msg;
        if (!strcmp(msg->kind, "report") && msg->reply_to > 0) {
            live_prog_clear_locked(m, msg->reply_to, msg->from);
        }
        if (!strcmp(msg->kind, "report")) {
            record_completion_event_locked(m, msg);
        }
        if (!is_record) {
            for (int i = 0; i < msg->recipients.n; i++) {
                agent_t *a = ensure_agent(m, msg->recipients.v[i]);
                agent_queue_push(a, msg->id);
            }
        }
    } else if (!strcmp(op, "claim")) {
        /* Deterministic: the caller supplies `now` and `lease_until`, so every
         * replica reaches the same decision. The log serializes claims, which
         * is what makes execution exactly-once. */
        long long id = j_int(j_get(cmd, "id"), 0);
        const char *agent = j_str(j_get(cmd, "agent"), "");
        long long now = j_int(j_get(cmd, "now"), 0);
        long long lease = j_int(j_get(cmd, "lease_until"), 0);
        message_t *msg = find_msg(m, id);
        if (msg && *agent && sl_has(&msg->recipients, agent)) {
            int is_renew = msg->state && !strcmp(msg->state, "running")
                && msg->owner && !strcmp(msg->owner, agent);
            int claimable = !msg->state || !strcmp(msg->state, "queued")
                || (!strcmp(msg->state, "running") && msg->lease_until_ms < now);
            if (is_renew) {
                if (lease > msg->lease_until_ms) msg->lease_until_ms = lease;
            } else if (claimable) {
                if (msg->owner && *msg->owner && strcmp(msg->owner, agent) != 0) {
                    live_prog_clear_locked(m, id, msg->owner);
                }
                free(msg->state); msg->state = xstrdup("running");
                free(msg->owner); msg->owner = xstrdup(agent);
                msg->lease_until_ms = lease;
                msg->attempts++;
            }
        }
    } else if (!strcmp(op, "finish")) {
        long long id = j_int(j_get(cmd, "id"), 0);
        const char *agent = j_str(j_get(cmd, "agent"), "");
        int ok = (int)j_int(j_get(cmd, "ok"), 0);
        message_t *msg = find_msg(m, id);
        if (msg && !strcmp(msg->state, "running") && !strcmp(msg->owner, agent)) {
            free(msg->state); msg->state = xstrdup(ok ? "done" : "failed");
            msg->lease_until_ms = 0;
            live_prog_clear_locked(m, id, agent);
            /* A terminal task leaves every queue: the queue is an index of
             * work, and scanning done work forever is how a queue rots. */
            for (int i = 0; i < msg->recipients.n; i++) {
                agent_t *r = find_agent(m, msg->recipients.v[i]);
                if (r) agent_queue_remove(r, msg->id);
            }
        }
    } else if (!strcmp(op, "abandon")) {
        long long id = j_int(j_get(cmd, "id"), 0);
        message_t *msg = find_msg(m, id);
        if (msg && strcmp(msg->state, "done") && strcmp(msg->state, "failed")) {
            free(msg->state); msg->state = xstrdup("failed");
            if (msg->owner) free(msg->owner);
            msg->owner = xstrdup("");
            msg->lease_until_ms = 0;
            live_prog_clear_locked(m, id, NULL);
            for (int i = 0; i < msg->recipients.n; i++) {
                agent_t *r = find_agent(m, msg->recipients.v[i]);
                if (r) agent_queue_remove(r, msg->id);
            }
        }
    } else if (!strcmp(op, "release")) {
        long long id = j_int(j_get(cmd, "id"), 0);
        const char *agent = j_str(j_get(cmd, "agent"), "");
        message_t *msg = find_msg(m, id);
        if (msg && !strcmp(msg->state, "running") && !strcmp(msg->owner, agent)) {
            free(msg->state); msg->state = xstrdup("queued");
            free(msg->owner); msg->owner = xstrdup("");
            msg->lease_until_ms = 0;
            live_prog_clear_locked(m, id, agent);
        }
    } else if (!strcmp(op, "close")) {
        const char *name = j_str(j_get(cmd, "name"), "");
        agent_t *existing = find_agent(m, name);
        if (*name && !(existing && existing->closed)) {
            agent_t *a = existing ? existing : ensure_agent(m, name);
            a->closed = 1;
            /* Drain stale pending work so a closed agent never holds zombie queued tasks.
             * Any message no longer referenced by any open agent becomes terminal ("failed")
             * so snapshot/restore reconciliation stays byte-identical. */
            long long *old_q = a->q;
            int old_qn = a->qn;
            a->q = NULL; a->qn = 0; a->qcap = 0;
            for (int qi = 0; qi < old_qn; qi++) {
                message_t *pm = find_msg(m, old_q[qi]);
                if (!pm || !pm->state) continue;
                if (strcmp(pm->state, "queued") && strcmp(pm->state, "running")) continue;
                int other_ref = 0;
                for (int ai = 0; ai < m->n_agents && !other_ref; ai++) {
                    if (&m->agents[ai] == a || m->agents[ai].closed) continue;
                    for (int k = 0; k < m->agents[ai].qn; k++) {
                        if (m->agents[ai].q[k] == pm->id) { other_ref = 1; break; }
                    }
                }
                if (!other_ref) {
                    free(pm->state); pm->state = xstrdup("failed");
                    free(pm->owner); pm->owner = xstrdup("");
                    pm->lease_until_ms = 0;
                }
            }
            free(old_q);
            /* queue a synthetic shutdown message (id = log index) */
            message_t *msg = xcalloc(1, sizeof(*msg));
            msg->id = index;
            msg->from = xstrdup("system");
            msg->kind = xstrdup("shutdown");
            msg->body = xstrdup("agent closed via control plane");
            msg->state = xstrdup("queued");
            msg->owner = xstrdup("");
            msg->ts = j_int(j_get(cmd, "ts"), 0);
            sl_push(&msg->to, name);
            sl_push(&msg->recipients, name);
            if (m->n_msgs == m->cap_msgs) {
                m->cap_msgs = m->cap_msgs ? m->cap_msgs * 2 : 64;
                m->msgs = xrealloc(m->msgs, sizeof(message_t *) * (size_t)m->cap_msgs);
            }
            m->msgs[m->n_msgs++] = msg;
            agent_queue_push(a, msg->id);
        }
    } else if (!strcmp(op, "review_escalate")) {
        /* Leader-driven SLA escalation: if a review message is still queued or
         * running after REVIEW_SLA_MS, record a human-visible escalation in the
         * same thread. Deduplicated by reply_to so leader retries/replays never
         * spam the thread; the state transition itself is part of the Raft log. */
        long long rid = j_int(j_get(cmd, "id"), 0);
        long long ts = j_int(j_get(cmd, "ts"), 0);
        message_t *rev = find_msg(m, rid);
        if (rev && !strcmp(rev->kind, "review") && rev->state
            && (!strcmp(rev->state, "queued") || !strcmp(rev->state, "running"))
            && !review_escalated_locked(m, rid)) {
            message_t *msg = xcalloc(1, sizeof(*msg));
            msg->id = index;
            msg->from = xstrdup("system");
            msg->kind = xstrdup("review_escalation");
            char body[512];
            long long waited_s = rev->ts > 0 ? (ts - rev->ts) / 1000 : 0;
            const char *owner = rev->owner && *rev->owner ? rev->owner : "unclaimed";
            snprintf(body, sizeof(body),
                     "review #%lld exceeded the 10m SLA (%llds waiting, state=%s, owner=%s); human decision required.",
                     rid, waited_s, rev->state ? rev->state : "queued", owner);
            msg->body = xstrdup(body);
            msg->ts = ts;
            msg->reply_to = rid;
            msg->depth = 0;
            msg->state = xstrdup("done");
            msg->owner = xstrdup("");
            if (m->n_msgs == m->cap_msgs) {
                m->cap_msgs = m->cap_msgs ? m->cap_msgs * 2 : 64;
                m->msgs = xrealloc(m->msgs, sizeof(message_t *) * (size_t)m->cap_msgs);
            }
            m->msgs[m->n_msgs++] = msg;
            record_completion_event_locked(m, msg);
        }
    } else if (!strcmp(op, "feedback")) {
        feedback_t *fb = xcalloc(1, sizeof(*fb));
        fb->id = index;
        fb->from = xstrdup(j_str(j_get(cmd, "from"), ""));
        fb->category = xstrdup(j_str(j_get(cmd, "category"), "general"));
        fb->severity = xstrdup(j_str(j_get(cmd, "severity"), "medium"));
        fb->title = xstrdup(j_str(j_get(cmd, "title"), ""));
        fb->body = xstrdup(j_str(j_get(cmd, "body"), ""));
        fb->status = xstrdup("open");
        fb->note = xstrdup("");
        fb->ts = j_int(j_get(cmd, "ts"), 0);
        fb->updated_ts = fb->ts;
        if (m->n_feedbacks == m->cap_feedbacks) {
            m->cap_feedbacks = m->cap_feedbacks ? m->cap_feedbacks * 2 : 32;
            m->feedbacks = xrealloc(m->feedbacks, sizeof(feedback_t *) * (size_t)m->cap_feedbacks);
        }
        m->feedbacks[m->n_feedbacks++] = fb;
    } else if (!strcmp(op, "feedback_status")) {
        long long id = j_int(j_get(cmd, "id"), 0);
        feedback_t *fb = find_feedback(m, id);
        if (fb) {
            const char *st = j_str(j_get(cmd, "status"), "");
            const char *note = j_str(j_get(cmd, "note"), NULL);
            if (*st) { free(fb->status); fb->status = xstrdup(st); }
            if (note) { free(fb->note); fb->note = xstrdup(note); }
            fb->updated_ts = j_int(j_get(cmd, "ts"), fb->updated_ts);
        }
    } else if (!strcmp(op, "events_ack")) {
        long long seq = j_int(j_get(cmd, "seq"), 0);
        if (seq > m->event_ack_seq) m->event_ack_seq = seq;
    } else if (!strcmp(op, "evidence")) {
        const char *digest = j_str(j_get(cmd, "digest"), "");
        if (valid_hex_len(digest, 64)) {
            evidence_t *e = xcalloc(1, sizeof(*e));
            snprintf(e->digest, sizeof(e->digest), "%s", digest);
            e->receipt_type = xstrdup(j_str(j_get(cmd, "receipt_type"), ""));
            e->schema_version = (int)j_int(j_get(cmd, "schema_version"), 0);
            e->source_commit = xstrdup(j_str(j_get(cmd, "source_commit"), ""));
            e->target_sha = xstrdup(j_str(j_get(cmd, "target_sha"), ""));
            e->criteria_sha256 = xstrdup(j_str(j_get(cmd, "criteria_sha256"), ""));
            e->artifact_digest = xstrdup(j_str(j_get(cmd, "artifact_digest"), ""));
            e->verification_level = xstrdup(j_str(j_get(cmd, "verification_level"), ""));
            e->producer_principal = xstrdup(j_str(j_get(cmd, "producer_principal"), ""));
            e->verifier_principal = xstrdup(j_str(j_get(cmd, "verifier_principal"), ""));
            e->verdict = xstrdup(j_str(j_get(cmd, "verdict"), ""));
            e->scope = xstrdup(j_str(j_get(cmd, "scope"), ""));
            e->window = xstrdup(j_str(j_get(cmd, "window"), ""));
            e->attestation = xstrdup(j_str(j_get(cmd, "attestation"), ""));
            const jval *checks = j_get(cmd, "checks");
            if (checks && j_type(checks) != J_NULL) {
                sb cj; sb_init(&cj);
                json_serialize(&cj, checks);
                e->checks = cj.s;
            }
            const char *artifact = j_str(j_get(cmd, "artifact"), "");
            e->artifact = xstrdup(artifact);
            e->artifact_len = strlen(artifact);
            e->created_ts = j_int(j_get(cmd, "created_ts"), 0);
            e->expires_ts = j_int(j_get(cmd, "expires_ts"), 0);
            e->revoked = (int)j_int(j_get(cmd, "revoked"), 0);
            e->revoked_by = xstrdup(j_str(j_get(cmd, "revoked_by"), ""));
            e->revoked_ts = j_int(j_get(cmd, "revoked_ts"), 0);
            int replace = j_bool(j_get(cmd, "replace"), 0);
            evidence_t *existing = find_evidence(m, e->digest);
            if (existing && replace) {
                for (int i = 0; i < m->n_evidence; i++) {
                    if (m->evidence[i] == existing) {
                        evidence_free(existing);
                        m->evidence[i] = e;
                        break;
                    }
                }
            } else if (existing) {
                evidence_free(e);
            } else {
                evidence_insert_locked(m, e);
            }
        }
    } else if (!strcmp(op, "evidence_revoke")) {
        const char *digest = j_str(j_get(cmd, "digest"), "");
        evidence_t *e = find_evidence(m, digest);
        if (e) {
            e->revoked = 1;
            free(e->revoked_by);
            e->revoked_by = xstrdup(j_str(j_get(cmd, "revoked_by"), ""));
            e->revoked_ts = j_int(j_get(cmd, "revoked_ts"), 0);
        }
    }
    json_free(cmd);
    pthread_cond_broadcast(&m->cv);
}

void mb_apply_cb(void *ctx, long long index, long long term, const void *data, size_t len) {
    (void)term;
    mailbox *m = ctx;
    pthread_mutex_lock(&m->mu);
    apply_command(m, index, data, len);
    pthread_mutex_unlock(&m->mu);
}

/* ---------------- snapshot / restore ---------------- */
static void sb_message(sb *b, const message_t *msg);

/* The message as the feed sees it: a preview when long, so one large prompt or
 * report cannot multiply into every 1.5 s poll. /v1/log, /v1/messages/{id} and
 * poll deliver the full body; the feed expands a cut body on demand. */
#define STATE_BODY_PREVIEW 4096u
static void sb_message_preview(sb *b, const message_t *msg) {
    size_t full = strlen(msg->body);
    size_t limit = STATE_BODY_PREVIEW;
    if (full <= limit) { sb_message(b, msg); return; }
    size_t cut = limit;
    while (cut > 0 && ((unsigned char)msg->body[cut] & 0xC0) == 0x80) cut--;
    sb_printf(b, "{\"id\":%lld,\"from\":", msg->id);
    sb_json_str(b, msg->from, strlen(msg->from));
    sb_puts(b, ",\"kind\":"); sb_json_str(b, msg->kind, strlen(msg->kind));
    sb_puts(b, ",\"to\":"); sb_strlist(b, &msg->to);
    sb_puts(b, ",\"recipients\":"); sb_strlist(b, &msg->recipients);
    sb_puts(b, ",\"body\":"); sb_json_str(b, msg->body, cut);
    sb_puts(b, ",\"body_bytes\":"); sb_printf(b, "%zu", full);
    sb_puts(b, ",\"body_cut\":true");
    sb_puts(b, ",\"chain\":"); sb_strlist(b, &msg->chain);
    sb_puts(b, ",\"state\":"); sb_json_str(b, msg->state ? msg->state : "queued", strlen(msg->state ? msg->state : "queued"));
    sb_puts(b, ",\"owner\":"); sb_json_str(b, msg->owner ? msg->owner : "", strlen(msg->owner ? msg->owner : ""));
    sb_printf(b, ",\"attempts\":%d,\"lease_until_ms\":%lld", msg->attempts, msg->lease_until_ms);
    sb_printf(b, ",\"ts\":%lld,\"reply_to\":%lld,\"depth\":%d}", msg->ts, msg->reply_to, msg->depth);
}

static void sb_message(sb *b, const message_t *msg) {
    sb_printf(b, "{\"id\":%lld,\"from\":", msg->id);
    sb_json_str(b, msg->from, strlen(msg->from));
    sb_puts(b, ",\"kind\":"); sb_json_str(b, msg->kind, strlen(msg->kind));
    sb_puts(b, ",\"to\":"); sb_strlist(b, &msg->to);
    sb_puts(b, ",\"recipients\":"); sb_strlist(b, &msg->recipients);
    sb_puts(b, ",\"body\":"); sb_json_str(b, msg->body, strlen(msg->body));
    sb_puts(b, ",\"chain\":"); sb_strlist(b, &msg->chain);
    sb_puts(b, ",\"state\":"); sb_json_str(b, msg->state ? msg->state : "queued", strlen(msg->state ? msg->state : "queued"));
    sb_puts(b, ",\"owner\":"); sb_json_str(b, msg->owner ? msg->owner : "", strlen(msg->owner ? msg->owner : ""));
    sb_printf(b, ",\"attempts\":%d,\"lease_until_ms\":%lld", msg->attempts, msg->lease_until_ms);
    sb_printf(b, ",\"ts\":%lld,\"reply_to\":%lld,\"depth\":%d}", msg->ts, msg->reply_to, msg->depth);
}
static void sb_agent(sb *b, const agent_t *a) {
    sb_puts(b, "{\"name\":"); sb_json_str(b, a->name, strlen(a->name));
    sb_puts(b, ",\"harness\":"); sb_json_str(b, a->harness ? a->harness : "", strlen(a->harness ? a->harness : ""));
    sb_puts(b, ",\"caps\":"); sb_strlist(b, &a->caps);
    sb_puts(b, ",\"groups\":"); sb_strlist(b, &a->groups);
    sb_puts(b, ",\"topics\":"); sb_strlist(b, &a->topics);
    sb_printf(b, ",\"closed\":%d,\"reg_idx\":%lld,\"slots\":%d,\"q\":[", a->closed, a->reg_idx, a->slots);
    for (int i = 0; i < a->qn; i++) { if (i) sb_putc(b, ','); sb_printf(b, "%lld", a->q[i]); }
    sb_puts(b, "]}");
}
static void sb_group(sb *b, const group_t *g) {
    sb_puts(b, "{\"name\":"); sb_json_str(b, g->name, strlen(g->name));
    sb_puts(b, ",\"members\":"); sb_strlist(b, &g->members);
    sb_printf(b, ",\"idx\":%lld}", g->idx);
}
static void sb_completion_event(sb *b, const completion_event_t *ev) {
    long long rid = ev->root_id > 0 ? ev->root_id : ev->reply_to;
    sb_printf(b, "{\"seq\":%lld,\"msg_id\":%lld,\"reply_to\":%lld,\"root_id\":%lld,\"from\":", ev->seq, ev->msg_id, ev->reply_to, rid);
    sb_json_str(b, ev->from ? ev->from : "", strlen(ev->from ? ev->from : ""));
    sb_puts(b, ",\"kind\":"); sb_json_str(b, ev->kind ? ev->kind : "", strlen(ev->kind ? ev->kind : ""));
    sb_puts(b, ",\"status\":"); sb_json_str(b, ev->status ? ev->status : "ok", strlen(ev->status ? ev->status : "ok"));
    sb_puts(b, ",\"summary\":"); sb_json_str(b, ev->summary ? ev->summary : "", strlen(ev->summary ? ev->summary : ""));
    sb_printf(b, ",\"ts\":%lld}", ev->ts);
}
static void sb_feedback(sb *b, const feedback_t *fb) {
    sb_printf(b, "{\"id\":%lld,\"from\":", fb->id);
    sb_json_str(b, fb->from, strlen(fb->from));
    sb_puts(b, ",\"category\":"); sb_json_str(b, fb->category, strlen(fb->category));
    sb_puts(b, ",\"severity\":"); sb_json_str(b, fb->severity, strlen(fb->severity));
    sb_puts(b, ",\"title\":"); sb_json_str(b, fb->title, strlen(fb->title));
    sb_puts(b, ",\"body\":"); sb_json_str(b, fb->body, strlen(fb->body));
    sb_puts(b, ",\"status\":"); sb_json_str(b, fb->status, strlen(fb->status));
    sb_puts(b, ",\"note\":"); sb_json_str(b, fb->note ? fb->note : "", strlen(fb->note ? fb->note : ""));
    sb_printf(b, ",\"ts\":%lld,\"updated_ts\":%lld}", fb->ts, fb->updated_ts);
}
static void sb_evidence(sb *b, const evidence_t *e) {
    sb_puts(b, "{\"digest\":"); sb_json_str(b, e->digest, strlen(e->digest));
    sb_puts(b, ",\"receipt_type\":"); sb_json_str(b, e->receipt_type ? e->receipt_type : "", strlen(e->receipt_type ? e->receipt_type : ""));
    sb_printf(b, ",\"schema_version\":%d", e->schema_version);
    sb_puts(b, ",\"source_commit\":"); sb_json_str(b, e->source_commit ? e->source_commit : "", strlen(e->source_commit ? e->source_commit : ""));
    sb_puts(b, ",\"target_sha\":"); sb_json_str(b, e->target_sha ? e->target_sha : "", strlen(e->target_sha ? e->target_sha : ""));
    sb_puts(b, ",\"criteria_sha256\":"); sb_json_str(b, e->criteria_sha256 ? e->criteria_sha256 : "", strlen(e->criteria_sha256 ? e->criteria_sha256 : ""));
    sb_puts(b, ",\"artifact_digest\":"); sb_json_str(b, e->artifact_digest ? e->artifact_digest : "", strlen(e->artifact_digest ? e->artifact_digest : ""));
    sb_puts(b, ",\"verification_level\":"); sb_json_str(b, e->verification_level ? e->verification_level : "", strlen(e->verification_level ? e->verification_level : ""));
    sb_puts(b, ",\"producer_principal\":"); sb_json_str(b, e->producer_principal ? e->producer_principal : "", strlen(e->producer_principal ? e->producer_principal : ""));
    sb_puts(b, ",\"verifier_principal\":"); sb_json_str(b, e->verifier_principal ? e->verifier_principal : "", strlen(e->verifier_principal ? e->verifier_principal : ""));
    sb_puts(b, ",\"verdict\":"); sb_json_str(b, e->verdict ? e->verdict : "", strlen(e->verdict ? e->verdict : ""));
    sb_puts(b, ",\"scope\":"); sb_json_str(b, e->scope ? e->scope : "", strlen(e->scope ? e->scope : ""));
    sb_puts(b, ",\"window\":"); sb_json_str(b, e->window ? e->window : "", strlen(e->window ? e->window : ""));
    sb_puts(b, ",\"attestation\":"); sb_json_str(b, e->attestation ? e->attestation : "", strlen(e->attestation ? e->attestation : ""));
    sb_puts(b, ",\"checks\":"); if (e->checks && e->checks[0]) sb_puts(b, e->checks); else sb_puts(b, "null");
    sb_puts(b, ",\"artifact\":"); sb_json_str(b, e->artifact ? e->artifact : "", e->artifact_len);
    sb_printf(b, ",\"created_ts\":%lld,\"expires_ts\":%lld,\"revoked\":%s", e->created_ts, e->expires_ts, e->revoked ? "true" : "false");
    sb_puts(b, ",\"revoked_by\":"); sb_json_str(b, e->revoked_by ? e->revoked_by : "", strlen(e->revoked_by ? e->revoked_by : ""));
    sb_printf(b, ",\"revoked_ts\":%lld}", e->revoked_ts);
}

int mb_snapshot_cb(void *ctx, void **out, size_t *out_len) {
    mailbox *m = ctx;
    sb b; sb_init(&b);
    sb_puts(&b, "{\"agents\":[");
    pthread_mutex_lock(&m->mu);
    for (int i = 0; i < m->n_agents; i++) { if (i) sb_putc(&b, ','); sb_agent(&b, &m->agents[i]); }
    sb_puts(&b, "],\"groups\":[");
    for (int i = 0; i < m->n_groups; i++) { if (i) sb_putc(&b, ','); sb_group(&b, &m->groups[i]); }
    sb_puts(&b, "],\"messages\":[");
    int first_msg = 1;
    for (int i = 0; i < m->n_msgs; i++) {
        if (!strcmp(m->msgs[i]->kind, "progress")) continue;
        if (!first_msg) sb_putc(&b, ',');
        first_msg = 0;
        sb_message(&b, m->msgs[i]);
    }
    sb_puts(&b, "],\"feedback\":[");
    for (int i = 0; i < m->n_feedbacks; i++) { if (i) sb_putc(&b, ','); sb_feedback(&b, m->feedbacks[i]); }
    sb_printf(&b, "],\"event_ack_seq\":%lld,\"completion_events\":[", m->event_ack_seq);
    for (int i = 0; i < m->n_events; i++) { if (i) sb_putc(&b, ','); sb_completion_event(&b, m->events[i]); }
    sb_puts(&b, "],\"evidence\":[");
    for (int i = 0; i < m->n_evidence; i++) { if (i) sb_putc(&b, ','); sb_evidence(&b, m->evidence[i]); }
    sb_puts(&b, "]}");
    pthread_mutex_unlock(&m->mu);
    *out = b.s; *out_len = b.len;
    return 0;
}

int mb_restore_cb(void *ctx, const void *data, size_t len) {
    mailbox *m = ctx;
    char *tmp = xstrndup(data, len);
    jval *root = json_parse(tmp);
    free(tmp);
    if (!root) return -1;
    pthread_mutex_lock(&m->mu);
    clear_state(m);
    const jval *msgs = j_get(root, "messages");
    for (int i = 0; i < j_len(msgs); i++) {
        const jval *jm = j_at(msgs, i);
        const char *mkind = j_str(j_get(jm, "kind"), "msg");
        /* Drop legacy persisted progress messages on restore so snapshots stay compact. */
        if (!strcmp(mkind, "progress")) continue;
        message_t *msg = xcalloc(1, sizeof(*msg));
        msg->id = j_int(j_get(jm, "id"), 0);
        msg->from = xstrdup(j_str(j_get(jm, "from"), ""));
        msg->kind = xstrdup(mkind);
        msg->body = xstrdup(j_str(j_get(jm, "body"), ""));
        msg->ts = j_int(j_get(jm, "ts"), 0);
        msg->reply_to = j_int(j_get(jm, "reply_to"), 0);
        msg->depth = (int)j_int(j_get(jm, "depth"), 0);
        /* Snapshots written before the lifecycle fields exist describe an
         * acked log, not pending work: default them to terminal so a restored
         * cluster does not replay history as fresh tasks. */
        msg->state = xstrdup(j_str(j_get(jm, "state"), "done"));
        msg->owner = xstrdup(j_str(j_get(jm, "owner"), ""));
        msg->lease_until_ms = j_int(j_get(jm, "lease_until_ms"), 0);
        msg->attempts = (int)j_int(j_get(jm, "attempts"), 0);
        sl_from_jval(&msg->chain, j_get(jm, "chain"));
        sl_from_jval(&msg->to, j_get(jm, "to"));
        sl_from_jval(&msg->recipients, j_get(jm, "recipients"));
        if (m->n_msgs == m->cap_msgs) {
            m->cap_msgs = m->cap_msgs ? m->cap_msgs * 2 : 64;
            m->msgs = xrealloc(m->msgs, sizeof(message_t *) * (size_t)m->cap_msgs);
        }
        m->msgs[m->n_msgs++] = msg;
    }
    const jval *ag = j_get(root, "agents");
    for (int i = 0; i < j_len(ag); i++) {
        const jval *ja = j_at(ag, i);
        const char *name = j_str(j_get(ja, "name"), "");
        agent_t *a = ensure_agent(m, name);
        free(a->harness);
        a->harness = xstrdup(j_str(j_get(ja, "harness"), ""));
        a->slots = (int)j_int(j_get(ja, "slots"), 1);
        sl_from_jval(&a->caps, j_get(ja, "caps"));
        sl_from_jval(&a->groups, j_get(ja, "groups"));
        sl_from_jval(&a->topics, j_get(ja, "topics"));
        a->closed = (int)j_int(j_get(ja, "closed"), 0);
        a->reg_idx = j_int(j_get(ja, "reg_idx"), 0);
        a->qn = 0;
        const jval *q = j_get(ja, "q");
        for (int k = 0; k < j_len(q); k++) agent_queue_push(a, j_int(j_at(q, k), 0));
    }
    /* Reconcile the work index with the lifecycle after a restore.
     *
     * A snapshot written before claims existed expressed "this was handled" as
     * "not in any agent queue". Reading that back must produce the same
     * meaning, so a queued message that no queue references becomes terminal,
     * and a queued message that its recipients lost from their queue is put
     * back. Both directions make the queue a faithful index of the state. */
    for (int i = 0; i < m->n_msgs; i++) {
        message_t *msg = m->msgs[i];
        int referenced = 0;
        for (int ai = 0; ai < m->n_agents && !referenced; ai++) {
            for (int k = 0; k < m->agents[ai].qn; k++) {
                if (m->agents[ai].q[k] == msg->id) { referenced = 1; break; }
            }
        }
        if (!msg->state) msg->state = xstrdup("queued");
        if (is_record_kind(msg->kind) && strcmp(msg->state, "done")) {
            free(msg->state); msg->state = xstrdup("done");
            msg->lease_until_ms = 0;
            if (!msg->owner) msg->owner = xstrdup("");
        }
        int live = !strcmp(msg->state, "queued") || !strcmp(msg->state, "running");
        if (live && !referenced && msg->recipients.n > 0) {
            free(msg->state); msg->state = xstrdup("done");
            msg->lease_until_ms = 0;
            if (!msg->owner) msg->owner = xstrdup("");
        }
    }
    for (int ai = 0; ai < m->n_agents; ai++) {
        agent_t *a = &m->agents[ai];
        int j = 0;
        for (int k = 0; k < a->qn; k++) {
            message_t *msg = find_msg(m, a->q[k]);
            if (msg && (!strcmp(msg->state, "queued") || !strcmp(msg->state, "running"))) {
                a->q[j++] = a->q[k];
            }
        }
        a->qn = j;
    }
    for (int i = 0; i < m->n_msgs; i++) {
        message_t *msg = m->msgs[i];
        if (strcmp(msg->state, "queued")) continue;
        for (int k = 0; k < msg->recipients.n; k++) {
            agent_t *a = find_agent(m, msg->recipients.v[k]);
            if (!a || a->closed) continue;
            int present = 0;
            for (int q = 0; q < a->qn && !present; q++) present = a->q[q] == msg->id;
            if (!present) agent_queue_push(a, msg->id);
        }
    }
    const jval *gr = j_get(root, "groups");
    for (int i = 0; i < j_len(gr); i++) {
        const jval *jg = j_at(gr, i);
        group_t *g = ensure_group(m, j_str(j_get(jg, "name"), ""));
        sl_from_jval(&g->members, j_get(jg, "members"));
        g->idx = j_int(j_get(jg, "idx"), 0);
    }
    const jval *fbs = j_get(root, "feedback");
    for (int i = 0; i < j_len(fbs); i++) {
        const jval *jf = j_at(fbs, i);
        feedback_t *fb = xcalloc(1, sizeof(*fb));
        fb->id = j_int(j_get(jf, "id"), 0);
        fb->from = xstrdup(j_str(j_get(jf, "from"), ""));
        fb->category = xstrdup(j_str(j_get(jf, "category"), "general"));
        fb->severity = xstrdup(j_str(j_get(jf, "severity"), "medium"));
        fb->title = xstrdup(j_str(j_get(jf, "title"), ""));
        fb->body = xstrdup(j_str(j_get(jf, "body"), ""));
        fb->status = xstrdup(j_str(j_get(jf, "status"), "open"));
        fb->note = xstrdup(j_str(j_get(jf, "note"), ""));
        fb->ts = j_int(j_get(jf, "ts"), 0);
        fb->updated_ts = j_int(j_get(jf, "updated_ts"), fb->ts);
        if (m->n_feedbacks == m->cap_feedbacks) {
            m->cap_feedbacks = m->cap_feedbacks ? m->cap_feedbacks * 2 : 32;
            m->feedbacks = xrealloc(m->feedbacks, sizeof(feedback_t *) * (size_t)m->cap_feedbacks);
        }
        m->feedbacks[m->n_feedbacks++] = fb;
    }
    m->event_ack_seq = j_int(j_get(root, "event_ack_seq"), 0);
    const jval *evs = j_get(root, "completion_events");
    for (int i = 0; i < j_len(evs); i++) {
        const jval *je = j_at(evs, i);
        completion_event_t *ev = xcalloc(1, sizeof(*ev));
        ev->seq = j_int(j_get(je, "seq"), 0);
        ev->msg_id = j_int(j_get(je, "msg_id"), 0);
        ev->reply_to = j_int(j_get(je, "reply_to"), 0);
        ev->root_id = j_int(j_get(je, "root_id"), ev->reply_to);
        ev->from = xstrdup(j_str(j_get(je, "from"), ""));
        ev->kind = xstrdup(j_str(j_get(je, "kind"), "report"));
        ev->status = xstrdup(j_str(j_get(je, "status"), "ok"));
        ev->summary = xstrdup(j_str(j_get(je, "summary"), ""));
        ev->ts = j_int(j_get(je, "ts"), 0);
        if (m->n_events == m->cap_events) {
            m->cap_events = m->cap_events ? m->cap_events * 2 : 64;
            m->events = xrealloc(m->events, sizeof(completion_event_t *) * (size_t)m->cap_events);
        }
        m->events[m->n_events++] = ev;
    }
    const jval *evid = j_get(root, "evidence");
    for (int i = 0; i < j_len(evid); i++) {
        const jval *je = j_at(evid, i);
        evidence_t *e = xcalloc(1, sizeof(*e));
        snprintf(e->digest, sizeof(e->digest), "%s", j_str(j_get(je, "digest"), ""));
        e->receipt_type = xstrdup(j_str(j_get(je, "receipt_type"), ""));
        e->schema_version = (int)j_int(j_get(je, "schema_version"), 0);
        e->source_commit = xstrdup(j_str(j_get(je, "source_commit"), ""));
        e->target_sha = xstrdup(j_str(j_get(je, "target_sha"), ""));
        e->criteria_sha256 = xstrdup(j_str(j_get(je, "criteria_sha256"), ""));
        e->artifact_digest = xstrdup(j_str(j_get(je, "artifact_digest"), ""));
        e->verification_level = xstrdup(j_str(j_get(je, "verification_level"), ""));
        e->producer_principal = xstrdup(j_str(j_get(je, "producer_principal"), ""));
        e->verifier_principal = xstrdup(j_str(j_get(je, "verifier_principal"), ""));
        e->verdict = xstrdup(j_str(j_get(je, "verdict"), ""));
        e->scope = xstrdup(j_str(j_get(je, "scope"), ""));
        e->window = xstrdup(j_str(j_get(je, "window"), ""));
        e->attestation = xstrdup(j_str(j_get(je, "attestation"), ""));
        const jval *checks = j_get(je, "checks");
        if (checks && j_type(checks) != J_NULL) {
            sb cj; sb_init(&cj);
            json_serialize(&cj, checks);
            e->checks = cj.s;
        }
        const char *artifact = j_str(j_get(je, "artifact"), "");
        e->artifact = xstrdup(artifact);
        e->artifact_len = strlen(artifact);
        e->created_ts = j_int(j_get(je, "created_ts"), 0);
        e->expires_ts = j_int(j_get(je, "expires_ts"), 0);
        e->revoked = j_bool(j_get(je, "revoked"), 0) ? 1 : 0;
        e->revoked_by = xstrdup(j_str(j_get(je, "revoked_by"), ""));
        e->revoked_ts = j_int(j_get(je, "revoked_ts"), 0);
        if (valid_hex_len(e->digest, 64)) evidence_insert_locked(m, e);
        else evidence_free(e);
    }
    pthread_mutex_unlock(&m->mu);
    json_free(root);
    return 0;
}

/* ---------------- auth: sessions + TOTP ---------------- */
static int ct_eq_str(const char *a, const char *b) {
    size_t la = strlen(a), lb = strlen(b);
    if (la != lb) return 0;
    unsigned char diff = 0;
    for (size_t i = 0; i < la; i++) diff |= (unsigned char)(a[i] ^ b[i]);
    return diff == 0;
}
static int session_valid_locked(mailbox *m, const char *token) {
    if (!token || !*token) return 0;
    long long now = wall_ms();
    int valid = 0;
    for (session_t *s = m->sessions; s; s = s->next) {
        if (ct_eq_str(s->token, token) && s->expires_ms > now) valid = 1;
    }
    return valid;
}
static void sessions_save_locked(mailbox *m) {
    if (!m->cfg.session_file || !*m->cfg.session_file) return;
    sb b; sb_init(&b);
    long long now = wall_ms();
    for (session_t *s = m->sessions; s; s = s->next) {
        if (s->expires_ms > now) sb_printf(&b, "%s %lld\n", s->token, s->expires_ms);
    }
    char tmp[1024];
    snprintf(tmp, sizeof(tmp), "%s.tmp.%d", m->cfg.session_file, (int)getpid());
    int fd = open(tmp, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (fd >= 0) {
        size_t off = 0;
        int ok = 1;
        while (off < b.len) {
            ssize_t w = write(fd, b.s + off, b.len - off);
            if (w <= 0) { if (w < 0 && errno == EINTR) continue; ok = 0; break; }
            off += (size_t)w;
        }
        if (ok && fsync(fd) != 0) ok = 0;
        close(fd);
        if (ok) rename(tmp, m->cfg.session_file);
        else unlink(tmp);
    }
    sb_free(&b);
}
static void sessions_load(mailbox *m) {
    if (!m->cfg.session_file || !*m->cfg.session_file) return;
    FILE *f = fopen(m->cfg.session_file, "r");
    if (!f) return;
    char line[256];
    while (fgets(line, sizeof(line), f)) {
        char tok[128]; long long exp = 0;
        if (sscanf(line, "%127s %lld", tok, &exp) == 2 && strlen(tok) == 64) {
            if (exp <= wall_ms()) continue;
            session_t *s = xcalloc(1, sizeof(*s));
            memcpy(s->token, tok, 65); /* strlen(tok) == 64, plus NUL; token[65] */
            s->expires_ms = exp;
            s->next = m->sessions;
            m->sessions = s;
        }
    }
    fclose(f);
}
static void session_add_locked(mailbox *m, const char *token) {
    session_t *s = xcalloc(1, sizeof(*s));
    snprintf(s->token, sizeof(s->token), "%s", token);
    s->expires_ms = wall_ms() + SESSION_TTL_MS;
    s->next = m->sessions;
    m->sessions = s;
    sessions_save_locked(m);
}
static void session_remove_locked(mailbox *m, const char *token) {
    session_t **pp = &m->sessions;
    while (*pp) {
        if (!strcmp((*pp)->token, token)) {
            session_t *s = *pp;
            *pp = s->next;
            free(s);
            break;
        }
        pp = &(*pp)->next;
    }
    sessions_save_locked(m);
}
static void totp_load(mailbox *m) {
    m->otp_configured = 0;
    if (!m->cfg.totp_secret_file || !*m->cfg.totp_secret_file) return;
    FILE *f = fopen(m->cfg.totp_secret_file, "r");
    if (!f) return;
    char buf[128] = {0};
    if (fgets(buf, sizeof(buf), f)) {
        char *p = buf;
        while (*p && isspace((unsigned char)*p)) p++;
        size_t n = strlen(p);
        while (n > 0 && isspace((unsigned char)p[n - 1])) p[--n] = 0;
        if (n >= 16 && n < sizeof(m->totp_secret)) {
            snprintf(m->totp_secret, sizeof(m->totp_secret), "%s", p);
            unsigned char tmp[64];
            if (otp_base32_decode(m->totp_secret, tmp, sizeof(tmp)) > 0) m->otp_configured = 1;
        }
    }
    fclose(f);
}

/* ---------------- HTTP connection abstraction ---------------- */
typedef struct { int fd; tls_conn *tls; } hconn;
static ssize_t hc_read(hconn *c, void *buf, size_t n) {
    if (c->tls) return tls_read(c->tls, buf, n);
    for (;;) {
        ssize_t r = recv(c->fd, buf, n, 0);
        if (r < 0 && errno == EINTR) continue;
        return r;
    }
}
static int hc_write_all(hconn *c, const void *buf, size_t n) {
    if (c->tls) return tls_write_all(c->tls, buf, n);
    return sock_write_all(c->fd, buf, n);
}

typedef struct {
    char method[16];
    char target[4096];
    char path[2048];
    char query[1024];
    char *body;
    size_t body_len;
    char content_type[128];
    char cookie[4096];
    char x_principal[128];
    char x_admin[16];
} hreq;

static const char *http_reason(int s) {
    switch (s) {
    case 200: return "OK"; case 204: return "No Content"; case 301: return "Moved Permanently";
    case 400: return "Bad Request";
    case 401: return "Unauthorized"; case 403: return "Forbidden"; case 404: return "Not Found";
    case 405: return "Method Not Allowed"; case 410: return "Gone"; case 413: return "Payload Too Large";
    case 429: return "Too Many Requests"; case 500: return "Internal Server Error";
    case 502: return "Bad Gateway"; case 503: return "Service Unavailable"; default: return "Status";
    }
}
static void send_full(hconn *c, int status, const char *ctype, const char *extra_hdrs, const char *body, size_t blen) {
    sb h; sb_init(&h);
    sb_printf(&h, "HTTP/1.1 %d %s\r\n", status, http_reason(status));
    sb_printf(&h, "Content-Type: %s\r\n", ctype);
    sb_printf(&h, "Content-Length: %zu\r\n", blen);
    sb_puts(&h, "Connection: close\r\n");
    if (!extra_hdrs || !strstr(extra_hdrs, "Cache-Control:"))
        sb_puts(&h, "Cache-Control: no-store\r\n");
    sb_puts(&h, "X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n");
    if (extra_hdrs) sb_puts(&h, extra_hdrs);
    sb_puts(&h, "\r\n");
    hc_write_all(c, h.s, h.len);
    if (blen) hc_write_all(c, body, blen);
    sb_free(&h);
}
static void send_json(hconn *c, int status, const char *json) {
    send_full(c, status, "application/json; charset=utf-8", NULL, json, json ? strlen(json) : 0);
}
static void send_err(hconn *c, int status, const char *msg) {
    sb b; sb_init(&b); sb_puts(&b, "{\"error\":"); sb_json_str(&b, msg, strlen(msg)); sb_putc(&b, '}');
    send_json(c, status, b.s); sb_free(&b);
}
static void send_err_allow(hconn *c, int status, const char *allow, const char *msg) {
    sb b; sb_init(&b); sb_puts(&b, "{\"error\":"); sb_json_str(&b, msg, strlen(msg)); sb_putc(&b, '}');
    sb hdr; sb_init(&hdr); sb_printf(&hdr, "Allow: %s\r\n", allow);
    send_full(c, status, "application/json; charset=utf-8", hdr.s, b.s, b.len);
    sb_free(&hdr); sb_free(&b);
}
static int header_value(const char *headers, const char *name, char *out, size_t n) {
    size_t nl = strlen(name);
    const char *p = headers;
    while (p && *p) {
        const char *eol = strstr(p, "\r\n");
        if (!eol) break;
        if ((size_t)(eol - p) > nl && !strncasecmp(p, name, nl) && p[nl] == ':') {
            const char *v = p + nl + 1;
            while (v < eol && (*v == ' ' || *v == '\t')) v++;
            size_t len = (size_t)(eol - v);
            if (len >= n) len = n - 1;
            memcpy(out, v, len); out[len] = 0;
            return 1;
        }
        p = eol + 2;
    }
    return 0;
}
static int read_hreq(hconn *c, hreq *r) {
    memset(r, 0, sizeof(*r));
    sb hdr; sb_init(&hdr);
    char buf[8192];
    char *hend = NULL;
    while (!(hend = strstr(hdr.s ? hdr.s : "", "\r\n\r\n"))) {
        if (hdr.len > 65536) { sb_free(&hdr); return -2; }
        ssize_t n = hc_read(c, buf, sizeof(buf));
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) { sb_free(&hdr); return n == 0 ? -1 : -2; }
        sb_putn(&hdr, buf, (size_t)n);
    }
    size_t hdrlen = (size_t)(hend - hdr.s) + 4;
    char *line_end = strstr(hdr.s, "\r\n");
    if (!line_end) { sb_free(&hdr); return -2; }
    char *sp1 = strchr(hdr.s, ' '); if (!sp1 || sp1 > line_end) { sb_free(&hdr); return -2; }
    char *sp2 = strchr(sp1 + 1, ' '); if (!sp2 || sp2 > line_end) { sb_free(&hdr); return -2; }
    size_t mlen = (size_t)(sp1 - hdr.s); if (mlen >= sizeof(r->method)) mlen = sizeof(r->method) - 1;
    memcpy(r->method, hdr.s, mlen); r->method[mlen] = 0;
    size_t tlen = (size_t)(sp2 - sp1 - 1); if (tlen >= sizeof(r->target)) tlen = sizeof(r->target) - 1;
    memcpy(r->target, sp1 + 1, tlen); r->target[tlen] = 0;
    char *q = strchr(r->target, '?');
    if (q) {
        size_t plen = (size_t)(q - r->target); if (plen >= sizeof(r->path)) plen = sizeof(r->path) - 1;
        memcpy(r->path, r->target, plen); r->path[plen] = 0;
        snprintf(r->query, sizeof(r->query), "%s", q + 1);
    } else {
        size_t plen = strlen(r->target); if (plen >= sizeof(r->path)) plen = sizeof(r->path) - 1;
        memcpy(r->path, r->target, plen); r->path[plen] = 0;
    }
    header_value(hdr.s, "Content-Type", r->content_type, sizeof(r->content_type));
    header_value(hdr.s, "Cookie", r->cookie, sizeof(r->cookie));
    header_value(hdr.s, "X-Relay-Principal", r->x_principal, sizeof(r->x_principal));
    header_value(hdr.s, "X-Relay-Admin", r->x_admin, sizeof(r->x_admin));
    char clbuf[64] = {0};
    header_value(hdr.s, "Content-Length", clbuf, sizeof(clbuf));
    size_t clen = 0;
    if (clbuf[0]) {
        for (const char *p = clbuf; *p; p++) {
            if (!isdigit((unsigned char)*p)) { sb_free(&hdr); return -2; }
        }
        errno = 0;
        unsigned long long parsed = strtoull(clbuf, NULL, 10);
        if (errno == ERANGE || parsed > MAX_BODY) { sb_free(&hdr); return -3; }
        clen = (size_t)parsed;
    }
    r->body = xmalloc(clen + 1);
    size_t have = hdr.len - hdrlen;
    if (have > clen) have = clen;
    memcpy(r->body, hdr.s + hdrlen, have);
    sb_free(&hdr);
    while (have < clen) {
        ssize_t n = hc_read(c, r->body + have, clen - have);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) { free(r->body); r->body = NULL; return -1; }
        have += (size_t)n;
    }
    r->body[clen] = 0; r->body_len = clen;
    return 0;
}
static int query_param(const char *qs, const char *key, char *out, size_t outsz) {
    size_t kl = strlen(key);
    const char *p = qs;
    while (p && *p) {
        const char *amp = strchr(p, '&');
        size_t seg = amp ? (size_t)(amp - p) : strlen(p);
        if (seg > kl && !strncmp(p, key, kl) && p[kl] == '=') {
            size_t vlen = seg - kl - 1;
            if (vlen >= outsz) vlen = outsz - 1;
            memcpy(out, p + kl + 1, vlen); out[vlen] = 0;
            return 1;
        }
        if (!amp) break;
        p = amp + 1;
    }
    return 0;
}
static void url_decode(const char *in, char *out, size_t n) {
    size_t j = 0;
    for (size_t i = 0; in[i] && j + 1 < n; i++) {
        if (in[i] == '%' && isxdigit((unsigned char)in[i + 1]) && isxdigit((unsigned char)in[i + 2])) {
            char h[3] = { in[i + 1], in[i + 2], 0 };
            out[j++] = (char)strtol(h, NULL, 16); i += 2;
        } else out[j++] = in[i];
    }
    out[j] = 0;
}
static int cookie_token(const hreq *r, char *out, size_t n) {
    const char *p = r->cookie;
    while (*p) {
        while (*p == ' ' || *p == '\t' || *p == ';') p++;
        if (!strncmp(p, "relay_sess=", 11)) {
            p += 11;
            size_t j = 0;
            while (*p && *p != ';' && *p != ' ' && *p != '\t' && j + 1 < n) out[j++] = *p++;
            out[j] = 0;
            return j > 0;
        }
        const char *sc = strchr(p, ';');
        if (!sc) break;
        p = sc + 1;
    }
    return 0;
}

/* ---------------- forwarding ---------------- */
static int forward_to_leader(mailbox *m, hconn *c, hreq *r, const char *rest, const char *principal, int is_admin, int timeout_ms) {
    if (!raft_rt_wait_leader(m->rt, 1500)) return 0;
    if (raft_rt_is_leader(m->rt)) return 0;
    const char *lh = raft_rt_leader_http(m->rt);
    if (!lh || !*lh) return 0;
    sb url; sb_init(&url);
    sb_printf(&url, "https://%s%s%s", lh, m->base_path, rest);
    if (r->query[0]) { sb_putc(&url, '?'); sb_puts(&url, r->query); }
    sb hdr; sb_init(&hdr);
    sb_printf(&hdr, "X-Relay-Principal: %s\nX-Relay-Admin: %d\n", principal, is_admin ? 1 : 0);
    httpc_opts opts = { .ca_file = m->cfg.tls_ca, .cert_file = m->cfg.node_cert, .key_file = m->cfg.node_key,
                        .server_cn = "mailbox", .timeout_ms = timeout_ms };
    int status = 0; char *body = NULL; size_t blen = 0;
    long long t0 = now_ms();
    int rc = httpc_request(&opts, r->method, url.s, r->content_type[0] ? r->content_type : "application/json",
                           r->body_len ? r->body : NULL, r->body_len, hdr.s, &status, &body, &blen);
    metric_record(m, M_FORWARD, now_ms() - t0, rc != 0 || status >= 500);
    sb_free(&url); sb_free(&hdr);
    if (rc != 0) return 0;
    send_full(c, status ? status : 502, "application/json; charset=utf-8", NULL, body, blen);
    free(body);
    return 1;
}

/* ---------------- raft propose helper ---------------- */
static int propose(mailbox *m, sb *cmd, long long *idx_out) {
    long long t0 = now_ms();
    long long rc = raft_rt_propose(m->rt, cmd->s, cmd->len, 6000);
    metric_record(m, M_PROPOSE, now_ms() - t0, rc <= 0);
    if (rc > 0) { if (idx_out) *idx_out = rc; return 0; }
    return rc == -1 ? -1 : (rc == -3 ? -1 : -2);
}

/* ---------------- handlers ---------------- */
typedef struct {
    mailbox *m;
    hconn *c;
    hreq *r;
    int is_api;
    char principal[128];
    int is_admin;
    char rest[2048]; /* normalized path starting with /v1/... (web /api mapped) */
} hctx;

static void handle_health(mailbox *m, hconn *c) {
    int role = raft_rt_role(m->rt);
    int lid = raft_rt_leader_id(m->rt);
    long long term = raft_rt_term(m->rt);
    long long commit = raft_rt_commit(m->rt);
    long long snap = raft_rt_snapshot_index(m->rt);
    long long uptime_s = (now_ms() - m->started_ms) / 1000;
    if (uptime_s < 0) uptime_s = 0;
    sb out; sb_init(&out);
    sb_printf(&out, "{\"status\":\"ok\",\"version\":\"%s\",\"node\":%d,\"role\":\"%s\",\"leader\":%d,\"term\":%lld,\"commit\":%lld,\"snapshot\":%lld,\"uptime_s\":%lld}",
              RELAY_VERSION, m->node_id, raft_role_name(role), lid, term, commit, snap, uptime_s);
    send_json(c, 200, out.s); sb_free(&out);
}

static void handle_register(hctx *x, const jval *b) {
    mailbox *m = x->m;
    long long t0 = now_ms();
    const char *name = j_str(j_get(b, "name"), "");
    if (!*name) { send_err(x->c, 400, "name required"); return; }
    if (!valid_name(name)) { send_err(x->c, 400, "invalid name (1-64 chars of A-Za-z0-9._-)"); return; }
    if (!x->is_admin && strcmp(x->principal, name) != 0) { send_err(x->c, 403, "cert CN must match agent name"); return; }
    const char *harness = j_str(j_get(b, "harness"), "");
    if (strlen(harness) > 128) { send_err(x->c, 400, "harness too long (max 128)"); return; }
    long long slots = j_int(j_get(b, "slots"), 1);
    if (slots < 1 || slots > MAX_AGENT_SLOTS) { send_err(x->c, 400, "slots must be 1-16"); return; }
    strlist caps = {0}, groups = {0}, topics = {0};
    sl_from_jval(&caps, j_get(b, "caps"));
    sl_from_jval(&groups, j_get(b, "groups"));
    sl_from_jval(&topics, j_get(b, "topics"));
    if (!valid_list(&caps, 16)) { send_err(x->c, 400, "invalid caps (max 16 names)"); goto out; }
    if (!valid_list(&groups, 16)) { send_err(x->c, 400, "invalid groups (max 16 names)"); goto out; }
    if (!valid_list(&topics, 16)) { send_err(x->c, 400, "invalid topics (max 16 names)"); goto out; }
    sb cmd; sb_init(&cmd);
    sb_puts(&cmd, "{\"op\":\"agent\",\"name\":"); sb_json_str(&cmd, name, strlen(name));
    sb_puts(&cmd, ",\"harness\":"); sb_json_str(&cmd, harness, strlen(harness));
    sb_puts(&cmd, ",\"caps\":"); sb_strlist(&cmd, &caps);
    sb_puts(&cmd, ",\"groups\":"); sb_strlist(&cmd, &groups);
    sb_puts(&cmd, ",\"topics\":"); sb_strlist(&cmd, &topics);
    sb_printf(&cmd, ",\"slots\":%lld}", slots);
    long long idx = 0;
    int rc = propose(m, &cmd, &idx);
    if (rc == 0) {
        sb out; sb_init(&out);
        sb_puts(&out, "{\"ok\":true,\"name\":"); sb_json_str(&out, name, strlen(name));
        sb_printf(&out, ",\"index\":%lld}", idx);
        send_json(x->c, 200, out.s); sb_free(&out);
        metric_record(m, M_REGISTER, now_ms() - t0, 0);
    } else if (rc == -1) { metric_record(m, M_REGISTER, now_ms() - t0, 1); send_err(x->c, 503, "not leader"); }
    else { metric_record(m, M_REGISTER, now_ms() - t0, 1); send_err(x->c, 500, "propose failed"); }
    sb_free(&cmd);
out:
    sl_free(&caps); sl_free(&groups); sl_free(&topics);
}
static void handle_group(hctx *x, const jval *b) {
    mailbox *m = x->m;
    long long t0 = now_ms();
    const char *name = j_str(j_get(b, "name"), "");
    if (!*name) { send_err(x->c, 400, "name required"); return; }
    if (!valid_name(name)) { send_err(x->c, 400, "invalid group name (1-64 chars of A-Za-z0-9._-)"); return; }
    strlist members = {0};
    sl_from_jval(&members, j_get(b, "members"));
    if (!valid_list(&members, MAX_GROUP_MEMBERS)) { sl_free(&members); send_err(x->c, 400, "invalid members (max 64 names)"); return; }
    sb cmd; sb_init(&cmd);
    sb_puts(&cmd, "{\"op\":\"group\",\"name\":"); sb_json_str(&cmd, name, strlen(name));
    sb_puts(&cmd, ",\"members\":"); sb_strlist(&cmd, &members);
    sb_putc(&cmd, '}');
    sl_free(&members);
    long long idx = 0;
    int rc = propose(m, &cmd, &idx);
    if (rc == 0) {
        sb out; sb_init(&out);
        sb_printf(&out, "{\"ok\":true,\"index\":%lld}", idx);
        send_json(x->c, 200, out.s); sb_free(&out);
        metric_record(m, M_GROUP, now_ms() - t0, 0);
    } else if (rc == -1) { metric_record(m, M_GROUP, now_ms() - t0, 1); send_err(x->c, 503, "not leader"); }
    else { metric_record(m, M_GROUP, now_ms() - t0, 1); send_err(x->c, 500, "propose failed"); }
    sb_free(&cmd);
}
static void handle_send(hctx *x, const jval *b) {
    mailbox *m = x->m;
    long long t0 = now_ms();
    const char *from = j_str(j_get(b, "from"), x->is_admin ? "lead" : x->principal);
    const char *body = j_str(j_get(b, "body"), "");
    const char *kind = j_str(j_get(b, "kind"), "msg");
    long long reply_to = j_int(j_get(b, "reply_to"), 0);
    if (!*from) { send_err(x->c, 400, "from required"); return; }
    if (!valid_name(from)) { send_err(x->c, 400, "invalid from name"); return; }
    if (!x->is_admin && strcmp(from, x->principal) != 0) { send_err(x->c, 403, "from must match cert CN"); return; }
    if (!*body) { send_err(x->c, 400, "body required"); return; }
    if (strlen(body) > MAX_BODY_BYTES) { send_err(x->c, 400, "body too large (max 8 MiB)"); return; }
    if (!valid_kind(kind)) { send_err(x->c, 400, "invalid kind (1-32 chars of A-Za-z0-9._-)"); return; }
    if (!x->is_admin && !strcmp(kind, "shutdown")) { send_err(x->c, 403, "shutdown kind requires admin"); return; }
    if (reply_to < 0) { send_err(x->c, 400, "invalid reply_to"); return; }
    long long depth = j_int(j_get(b, "depth"), 0);
    if (depth < 0 || depth > MAX_DEPTH) { send_err(x->c, 400, "invalid depth (0-16)"); return; }
    strlist chain = {0};
    sl_from_jval(&chain, j_get(b, "chain"));
    if (!valid_list(&chain, 16)) { sl_free(&chain); send_err(x->c, 400, "invalid chain (max 16 names)"); return; }
    strlist to = {0};
    sl_from_jval(&to, j_get(b, "to"));
    if (to.n == 0) { sl_free(&to); send_err(x->c, 400, "to required"); return; }
    if (to.n > MAX_TARGETS) { sl_free(&to); send_err(x->c, 400, "too many targets (max 32)"); return; }
    for (int i = 0; i < to.n; i++) {
        if (!valid_target(to.v[i])) { sl_free(&to); send_err(x->c, 400, "invalid target (use @name, #group, topic:x, or *)"); return; }
    }
    /* Ephemeral progress never enters the Raft log or snapshots. */
    if (!strcmp(kind, "progress")) {
        sl_free(&to);
        sl_free(&chain);
        pthread_mutex_lock(&m->mu);
        live_prog_put_locked(m, reply_to, from, wall_ms(), body);
        agent_t *sa = find_agent(m, from);
        if (sa) sa->last_seen_ms = now_ms();
        pthread_cond_broadcast(&m->cv);
        pthread_mutex_unlock(&m->mu);
        send_json(x->c, 200, "{\"ok\":true,\"ephemeral\":true}");
        metric_record(m, M_SEND, now_ms() - t0, 0);
        return;
    }
    /* Idempotent dedup for retried agent reports: guarantees exactly-once
     * delivery when retry_send() retries after a transport timeout or failover. */
    if (!strcmp(kind, "report") && reply_to > 0) {
        long long dup_id = 0;
        pthread_mutex_lock(&m->mu);
        int start = m->n_msgs > 256 ? m->n_msgs - 256 : 0;
        for (int i = m->n_msgs - 1; i >= start; i--) {
            const message_t *prev = m->msgs[i];
            if (prev->reply_to == reply_to &&
                !strcmp(prev->kind, "report") &&
                !strcmp(prev->from, from) &&
                !strcmp(prev->body, body)) {
                dup_id = prev->id;
                break;
            }
        }
        pthread_mutex_unlock(&m->mu);
        if (dup_id > 0) {
            sl_free(&to);
            sl_free(&chain);
            sb out; sb_init(&out);
            sb_printf(&out, "{\"ok\":true,\"id\":%lld,\"dedup\":true}", dup_id);
            send_json(x->c, 200, out.s); sb_free(&out);
            metric_record(m, M_SEND, now_ms() - t0, 0);
            return;
        }
    }
    sb cmd; sb_init(&cmd);
    sb_puts(&cmd, "{\"op\":\"send\",\"from\":"); sb_json_str(&cmd, from, strlen(from));
    sb_puts(&cmd, ",\"to\":"); sb_strlist(&cmd, &to);
    sb_puts(&cmd, ",\"kind\":"); sb_json_str(&cmd, kind, strlen(kind));
    sb_puts(&cmd, ",\"body\":"); sb_json_str(&cmd, body, strlen(body));
    sb_puts(&cmd, ",\"chain\":"); sb_strlist(&cmd, &chain);
    sb_printf(&cmd, ",\"ts\":%lld,\"reply_to\":%lld,\"depth\":%lld}", wall_ms(), reply_to, depth);
    sl_free(&to);
    sl_free(&chain);
    long long idx = 0;
    int rc = propose(m, &cmd, &idx);
    if (rc == 0) {
        pthread_mutex_lock(&m->mu);
        agent_t *sa = find_agent(m, from);
        if (sa) sa->last_seen_ms = now_ms();
        pthread_mutex_unlock(&m->mu);
        sb out; sb_init(&out); sb_printf(&out, "{\"ok\":true,\"id\":%lld}", idx);
        send_json(x->c, 200, out.s); sb_free(&out);
        metric_record(m, M_SEND, now_ms() - t0, 0);
    } else if (rc == -1) { metric_record(m, M_SEND, now_ms() - t0, 1); send_err(x->c, 503, "not leader"); }
    else { metric_record(m, M_SEND, now_ms() - t0, 1); send_err(x->c, 500, "propose failed"); }
    sb_free(&cmd);
}
/* Claim a task for this agent. The lease is carried in the command so every
 * replica applies the same decision; the winner is whoever the log orders
 * first, which is what makes execution exactly-once. */
static void handle_claim(hctx *x, const char *agent, const jval *body) {
    mailbox *m = x->m;
    long long t0 = now_ms();
    if (!x->is_admin && strcmp(agent, x->principal) != 0) { send_err(x->c, 403, "can only claim own queue"); return; }
    if (!valid_name(agent)) { send_err(x->c, 400, "invalid agent name"); return; }
    long long id = j_int(j_get(body, "id"), 0);
    long long lease_ms = j_int(j_get(body, "lease_ms"), 600000);
    if (id <= 0) { send_err(x->c, 400, "id required"); return; }
    if (lease_ms < 1000 || lease_ms > 86400000) { send_err(x->c, 400, "lease_ms must be 1s..24h"); return; }
    long long now = wall_ms();
    long long lease_until = now + lease_ms;
    sb cmd; sb_init(&cmd);
    sb_printf(&cmd, "{\"op\":\"claim\",\"id\":%lld,\"agent\":", id);
    sb_json_str(&cmd, agent, strlen(agent));
    sb_printf(&cmd, ",\"now\":%lld,\"lease_until\":%lld}", now, lease_until);
    long long idx = 0;
    int rc = propose(m, &cmd, &idx);
    if (rc == 0) {
        int claimed = 0; long long until = 0;
        pthread_mutex_lock(&m->mu);
        message_t *msg = find_msg(m, id);
        agent_t *aa = find_agent(m, agent);
        if (aa) aa->last_seen_ms = now_ms();
        if (msg && msg->owner && !strcmp(msg->owner, agent)) {
            claimed = 1; until = msg->lease_until_ms;
        }
        pthread_mutex_unlock(&m->mu);
        sb out; sb_init(&out);
        sb_printf(&out, "{\"ok\":true,\"claimed\":%s,\"lease_until_ms\":%lld}", claimed ? "true" : "false", until);
        send_json(x->c, 200, out.s); sb_free(&out);
        metric_record(m, M_ACK, now_ms() - t0, 0);
    }
    else if (rc == -1) { metric_record(m, M_ACK, now_ms() - t0, 1); send_err(x->c, 503, "not leader"); }
    else { metric_record(m, M_ACK, now_ms() - t0, 1); send_err(x->c, 500, "propose failed"); }
    sb_free(&cmd);
}

/* Finish a claimed task. Only the lease holder may finish it, so a zombie
 * worker cannot overwrite the state of a task somebody else owns. */
static void handle_finish(hctx *x, const char *agent, const jval *body) {
    mailbox *m = x->m;
    long long t0 = now_ms();
    if (!x->is_admin && strcmp(agent, x->principal) != 0) { send_err(x->c, 403, "can only finish own task"); return; }
    if (!valid_name(agent)) { send_err(x->c, 400, "invalid agent name"); return; }
    long long id = j_int(j_get(body, "id"), 0);
    const char *status = j_str(j_get(body, "status"), "done");
    if (id <= 0) { send_err(x->c, 400, "id required"); return; }
    int ok = !strcmp(status, "done");
    sb cmd; sb_init(&cmd);
    sb_printf(&cmd, "{\"op\":\"finish\",\"id\":%lld,\"agent\":", id);
    sb_json_str(&cmd, agent, strlen(agent));
    sb_printf(&cmd, ",\"ok\":%d}", ok);
    long long idx = 0;
    int rc = propose(m, &cmd, &idx);
    if (rc == 0) {
        const char *state = "unknown";
        pthread_mutex_lock(&m->mu);
        message_t *msg = find_msg(m, id);
        agent_t *aa = find_agent(m, agent);
        if (aa) aa->last_seen_ms = now_ms();
        if (msg && msg->state) state = msg->state;
        pthread_mutex_unlock(&m->mu);
        sb out; sb_init(&out);
        sb_puts(&out, "{\"ok\":true,\"state\":");
        sb_json_str(&out, state, strlen(state));
        sb_putc(&out, '}');
        send_json(x->c, 200, out.s); sb_free(&out);
        metric_record(m, M_ACK, now_ms() - t0, 0);
    }
    else if (rc == -1) { metric_record(m, M_ACK, now_ms() - t0, 1); send_err(x->c, 503, "not leader"); }
    else { metric_record(m, M_ACK, now_ms() - t0, 1); send_err(x->c, 500, "propose failed"); }
    sb_free(&cmd);
}

/* Give a claimed task back (operator stop, or a worker that cannot start). */
static void handle_release(hctx *x, const char *agent, const jval *body) {
    mailbox *m = x->m;
    if (!x->is_admin && strcmp(agent, x->principal) != 0) { send_err(x->c, 403, "can only release own task"); return; }
    long long id = j_int(j_get(body, "id"), 0);
    if (id <= 0) { send_err(x->c, 400, "id required"); return; }
    sb cmd; sb_init(&cmd);
    sb_printf(&cmd, "{\"op\":\"release\",\"id\":%lld,\"agent\":", id);
    sb_json_str(&cmd, agent, strlen(agent));
    sb_puts(&cmd, "}");
    long long idx = 0;
    int rc = propose(m, &cmd, &idx);
    if (rc == 0) send_json(x->c, 200, "{\"ok\":true}");
    else if (rc == -1) send_err(x->c, 503, "not leader");
    else send_err(x->c, 500, "propose failed");
    sb_free(&cmd);
}
/* Abandon a task nobody should run (operator action). Admin only. */
static void handle_abandon(hctx *x, long long id) {
    mailbox *m = x->m;
    if (!x->is_admin) { send_err(x->c, 403, "admin required"); return; }
    sb cmd; sb_init(&cmd);
    sb_printf(&cmd, "{\"op\":\"abandon\",\"id\":%lld}", id);
    long long idx = 0;
    int rc = propose(m, &cmd, &idx);
    if (rc == 0) send_json(x->c, 200, "{\"ok\":true}");
    else if (rc == -1) send_err(x->c, 503, "not leader");
    else send_err(x->c, 500, "propose failed");
    sb_free(&cmd);
}

static void handle_close(hctx *x, const char *name) {
    mailbox *m = x->m;
    if (!x->is_admin) { send_err(x->c, 403, "admin required"); return; }
    if (!*name) { send_err(x->c, 400, "name required"); return; }
    if (!valid_name(name)) { send_err(x->c, 400, "invalid name"); return; }
    sb cmd; sb_init(&cmd);
    sb_puts(&cmd, "{\"op\":\"close\",\"name\":"); sb_json_str(&cmd, name, strlen(name));
    sb_printf(&cmd, ",\"ts\":%lld}", wall_ms());
    long long idx = 0;
    int rc = propose(m, &cmd, &idx);
    if (rc == 0) {
        sb out; sb_init(&out); sb_printf(&out, "{\"ok\":true,\"index\":%lld}", idx);
        send_json(x->c, 200, out.s); sb_free(&out);
    } else if (rc == -1) send_err(x->c, 503, "not leader");
    else send_err(x->c, 500, "propose failed");
    sb_free(&cmd);
}
static void handle_poll(hctx *x, const char *name) {
    mailbox *m = x->m;
    long long t0 = now_ms();
    if (!valid_name(name)) { send_err(x->c, 400, "invalid agent name"); return; }
    if (!x->is_admin && strcmp(name, x->principal) != 0) { send_err(x->c, 403, "can only poll own queue"); return; }
    char wbuf[32] = {0}, mbuf[32] = {0};
    query_param(x->r->query, "wait", wbuf, sizeof(wbuf));
    query_param(x->r->query, "max", mbuf, sizeof(mbuf));
    long long wait_ms = wbuf[0] ? strtoll(wbuf, NULL, 10) * 1000 : 20000;
    if (wait_ms < 0) wait_ms = 0;
    if (wait_ms > 60000) wait_ms = 60000;
    int max = mbuf[0] ? atoi(mbuf) : 10;
    if (max < 0) max = 0;   /* 0 = presence-only poll (refresh last_seen, return nothing) */
    if (max > 100) max = 100;
    pthread_mutex_lock(&m->mu);
    long long deadline = now_ms() + wait_ms;
    int closed_empty = 0;
    for (;;) {
        if (m->stop) break;
        agent_t *a = find_agent(m, name);
        if (a) a->last_seen_ms = now_ms();
        if (a && a->qn > 0 && max > 0) {
            long long wnow = wall_ms();
            int any = 0;
            for (int i = 0; i < a->qn && !any; i++) {
                message_t *msg = find_msg(m, a->q[i]);
                if (!msg) continue;
                /* A closed agent only gets its shutdown message: closing means
                 * stop working, then exit, so pending work must not resurrect it. */
                if (a->closed && strcmp(msg->kind, "shutdown")) continue;
                any = !msg->state || !strcmp(msg->state, "queued")
                    || (!strcmp(msg->state, "running") && msg->lease_until_ms < wnow);
            }
            if (any) break;
        }
        if (a && a->closed) { closed_empty = 1; break; }
        long long now = now_ms();
        if (now >= deadline) break;
        long long left = deadline - now;
        struct timespec ts; clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += left / 1000; ts.tv_nsec += (long)((left % 1000) * 1000000L);
        if (ts.tv_nsec >= 1000000000L) { ts.tv_sec++; ts.tv_nsec -= 1000000000L; }
        pthread_cond_timedwait(&m->cv, &m->mu, &ts);
    }
    if (closed_empty) { pthread_mutex_unlock(&m->mu); send_err(x->c, 410, "agent closed"); return; }
    sb out; sb_init(&out);
    sb_puts(&out, "{\"agent\":"); sb_json_str(&out, name, strlen(name));
    sb_puts(&out, ",\"messages\":[");
    agent_t *a = find_agent(m, name);
    int cnt = 0;
    long long now = wall_ms();
    if (a) {
        int qn = a->qn;
        poll_pick_t *pick = qn > 0 ? xcalloc((size_t)qn, sizeof(*pick)) : NULL;
        int npick = 0;
        for (int i = 0; i < qn; i++) {
            message_t *msg = find_msg(m, a->q[i]);
            if (!msg) continue;
            if (is_record_kind(msg->kind)) continue;
            /* Delivery is a view of the lifecycle: a queued task, or a running
             * task whose lease expired (its worker died). Done and failed are
             * terminal and never come back. */
            if (a->closed && strcmp(msg->kind, "shutdown")) continue;
            int deliverable = !msg->state || !strcmp(msg->state, "queued")
                || (!strcmp(msg->state, "running") && msg->lease_until_ms < now);
            if (!deliverable) continue;
            pick[npick].idx = i;
            pick[npick].pr = message_priority(msg->kind);
            pick[npick].id = msg->id;
            npick++;
        }
        if (npick > 1) qsort(pick, (size_t)npick, sizeof(*pick), poll_pick_cmp);
        for (int k = 0; k < npick && cnt < max; k++) {
            message_t *msg = find_msg(m, a->q[pick[k].idx]);
            if (!msg) continue;
            if (cnt) sb_putc(&out, ',');
            sb_message(&out, msg);
            cnt++;
        }
        free(pick);
    }
    sb_puts(&out, "]}");
    pthread_mutex_unlock(&m->mu);
    send_json(x->c, 200, out.s); sb_free(&out);
    metric_record(m, M_POLL, now_ms() - t0, 0);
}
static long long msg_root(mailbox *m, long long id);

/* Truncate byte length to <= max without splitting a multi-byte UTF-8 sequence. */
static size_t utf8_clip_len(const char *s, size_t len, size_t max) {
    if (len <= max) return len;
    size_t n = max;
    while (n > 0 && (((unsigned char)s[n]) & 0xC0) == 0x80) n--;
    return n;
}

/* Lightweight team awareness snapshot (<2 KiB, zero Raft writes):
   online agents + active live_progress headers + last 5 report titles. */
static void handle_pulse(hctx *x) {
    mailbox *m = x->m;
    sb out; sb_init(&out);
    long long now = now_ms();
    long long lp_now = wall_ms();
    pthread_mutex_lock(&m->mu);
    sb_puts(&out, "{\"agents\":[");
    int ae = 0;
    for (int i = 0; i < m->n_agents; i++) {
        agent_t *a = &m->agents[i];
        if (a->closed || is_human_identity(a->name)) continue;
        int online = a->last_seen_ms > 0 && (now - a->last_seen_ms) < ONLINE_WINDOW_MS;
        if (!online) continue;
        if (ae++) sb_putc(&out, ',');
        sb_puts(&out, "{\"name\":"); sb_json_str(&out, a->name, strlen(a->name));
        sb_printf(&out, ",\"slots\":%d,\"pending\":%d,\"caps\":", a->slots, agent_pending_count(m, a, lp_now));
        sb_strlist(&out, &a->caps);
        sb_putc(&out, '}');
    }
    sb_puts(&out, "],\"live\":[");
    int le = 0;
    for (int i = 0; i < MAX_LIVE_PROG; i++) {
        live_prog_t *lp = &m->live_prog[i];
        if (!live_prog_is_active_locked(m, lp, lp_now)) continue;
        const char *nl = strchr(lp->body, '\n');
        size_t hlen = nl ? (size_t)(nl - lp->body) : lp->body_len;
        hlen = utf8_clip_len(lp->body, hlen, 160);
        if (le++) sb_putc(&out, ',');
        sb_printf(&out, "{\"task_id\":%lld,\"from\":", lp->task_id);
        sb_json_str(&out, lp->from, strlen(lp->from));
        sb_puts(&out, ",\"head\":"); sb_json_str(&out, lp->body, hlen);
        sb_putc(&out, '}');
    }
    sb_puts(&out, "],\"recent_reports\":[");
    int re = 0;
    for (int i = m->n_msgs - 1; i >= 0 && re < 5; i--) {
        message_t *msg = m->msgs[i];
        if (strcmp(msg->kind, "report") != 0) continue;
        const char *s = msg->body;
        size_t slen = strlen(s);
        slen = utf8_clip_len(s, slen, 160);
        if (re++) sb_putc(&out, ',');
        sb_printf(&out, "{\"id\":%lld,\"reply_to\":%lld,\"from\":", msg->id, msg->reply_to);
        sb_json_str(&out, msg->from, strlen(msg->from));
        sb_puts(&out, ",\"preview\":"); sb_json_str(&out, s, slen);
        sb_putc(&out, '}');
    }
    sb_puts(&out, "]}");
    pthread_mutex_unlock(&m->mu);
    send_json(x->c, 200, out.s); sb_free(&out);
}

typedef struct {
    mailbox *m;
    int n;
    int *sel;
    unsigned char *picked;
    int nsel;
    size_t used;
    size_t budget;
    int cap;
} state_window;

static int msg_index_by_id(const mailbox *m, long long id) {
    int lo = 0, hi = m->n_msgs - 1;
    while (lo <= hi) {
        int mid = lo + (hi - lo) / 2;
        long long mid_id = m->msgs[mid]->id;
        if (mid_id == id) return mid;
        if (mid_id < id) lo = mid + 1;
        else hi = mid - 1;
    }
    return -1;
}

/* Case-insensitive substring search over the head of a message only: the
 * operator's attention classification is about what a message opens with, not
 * an incidental mention of "L1 review" deep inside a real delivery report. */
static int head_contains_ci(const char *body, const char *needle) {
    if (!body || !needle || !*needle) return 0;
    char head[768];
    size_t n = strlen(body);
    if (n >= sizeof(head)) n = sizeof(head) - 1;
    memcpy(head, body, n);
    head[n] = 0;
    return strcasestr(head, needle) != NULL;
}

/* Internal automated chatter that must not crowd out operator-facing events.
 * Mirrors `isInternalNoiseMessage` in web/src/lib/view.ts. */
static int msg_is_internal_noise(const message_t *msg) {
    if (!msg) return 1;
    const char *kind = msg->kind ? msg->kind : "";
    const char *body = msg->body ? msg->body : "";
    if (!strcmp(kind, "progress") || !strcmp(kind, "control") || !strcmp(kind, "shutdown")) return 1;
    if (!strcmp(kind, "task") && strstr(body, "[relay-todo-scheduler")) return 1;
    if (!strcmp(kind, "review")) {
        if (strstr(body, "[todo-confirmation review]") || head_contains_ci(body, "l1 fast review")
            || head_contains_ci(body, "l1 review") || head_contains_ci(body, "review packet for report #")) return 1;
    }
    if (!strcmp(kind, "report")) {
        if (head_contains_ci(body, "l1 review") || head_contains_ci(body, "l1 fast review")
            || head_contains_ci(body, "review of report #") || head_contains_ci(body, "reviewer: @")
            || head_contains_ci(body, "todo-confirmation review")
            || head_contains_ci(body, "contains no reviewable change")) return 1;
    }
    if (!strcmp(kind, "msg")) {
        if (head_contains_ci(body, "[relay-wait ") || head_contains_ci(body, "delegated subtask #")
            || head_contains_ci(body, "[coalesced ")) return 1;
    }
    return 0;
}

/* True only for genuinely live work: queued or running task/review not
 * stranded on a closed agent or human mailbox. Ancient @lead queued msgs
 * and closed-agent reviews must not stay pinned in Class 0 forever. */
static int msg_is_live_active(const mailbox *m, const message_t *msg) {
    if (!msg || !msg->state) return 0;
    if (strcmp(msg->state, "queued") && strcmp(msg->state, "running")) return 0;
    const char *kind = msg->kind ? msg->kind : "";
    if (strcmp(kind, "task") && strcmp(kind, "review")) return 0;
    if (msg->owner && *msg->owner) {
        agent_t *oa = find_agent((mailbox *)m, msg->owner);
        if (oa && oa->closed) return 0;
    }
    if (msg->recipients.n > 0) {
        int any_open_agent = 0;
        for (int i = 0; i < msg->recipients.n; i++) {
            const char *r = msg->recipients.v[i];
            if (is_human_identity(r)) continue;
            agent_t *ra = find_agent((mailbox *)m, r);
            if (!ra || !ra->closed) { any_open_agent = 1; break; }
        }
        if (!any_open_agent) return 0;
    }
    return 1;
}

/* Admission priority:
 *   0 = genuinely live active work (queued/running task or review on open agent)
 *   1 = all operator-facing signal (lead tasks, ok reports, failures, escalations)
 *       in strict newest-first chronological order so ancient historical failures
 *       never starve recent completed tasks/reports (#111532 / #112153)
 *   2 = internal automated noise (admitted only in leftover budget). */
static int msg_window_class(const mailbox *m, const message_t *msg) {
    if (msg_is_live_active(m, msg)) return 0;
    if (msg_is_internal_noise(msg)) return 2;
    return 1;
}

static int state_admit_index(state_window *sw, int i) {
    if (!sw || i < 0 || i >= sw->n || sw->picked[i]) return 0;
    if (sw->nsel >= sw->cap) return 0;
    const char *body = sw->m->msgs[i]->body ? sw->m->msgs[i]->body : "";
    size_t blen = strlen(body);
    size_t sz = (blen > STATE_BODY_PREVIEW ? STATE_BODY_PREVIEW : blen) + 300;
    if (sw->nsel >= 60 && sw->used + sz > sw->budget) return 0;
    sw->picked[i] = 1;
    sw->sel[sw->nsel++] = i;
    sw->used += sz;
    return 1;
}

/* Select the `/v1/state` message window with three priority passes (class 0,
 * 1, 2) newest-first within each class, then sort selected indices ascending
 * by Raft id. Caller holds `m->mu`. */
static void state_select_window(mailbox *m, int delta, long long since, state_window *sw) {
    memset(sw, 0, sizeof(*sw));
    int n = m->n_msgs;
    sw->m = m;
    sw->n = n;
    sw->sel = xcalloc((size_t)(n > 0 ? n : 1), sizeof(int));
    sw->picked = xcalloc((size_t)(n > 0 ? n : 1), 1);
    sw->budget = 256 * 1024;
    sw->cap = 300;
    long long seen_reply[300];
    const char *seen_from[300];
    int nseen = 0;
    for (int pass = 0; pass < 3; pass++) {
        int want = pass;
        for (int i = n - 1; i >= 0 && sw->nsel < sw->cap; i--) {
            message_t *msg = m->msgs[i];
            int is_active = msg->state && (!strcmp(msg->state, "queued") || !strcmp(msg->state, "running"));
            if (delta && !is_active && msg->id <= since) continue;
            if (msg_window_class(m, msg) != want) continue;
            if (!strcmp(msg->kind, "progress")) {
                int dup = 0;
                const char *from = msg->from ? msg->from : "";
                for (int j = 0; j < nseen; j++) {
                    if (seen_reply[j] == msg->reply_to && !strcmp(seen_from[j], from)) { dup = 1; break; }
                }
                if (dup) continue;
                if (nseen < 300) { seen_reply[nseen] = msg->reply_to; seen_from[nseen] = from; nseen++; }
            }
            if (!state_admit_index(sw, i)) {
                if (sw->nsel >= 60) break;
            } else if (!delta && want != 2) {
                long long root_id = msg_root(m, msg->id);
                if (root_id > 0 && root_id != msg->id) {
                    int ridx = msg_index_by_id(m, root_id);
                    if (ridx >= 0 && !sw->picked[ridx]) state_admit_index(sw, ridx);
                }
            }
        }
    }
    for (int a = 1; a < sw->nsel; a++) {
        int v = sw->sel[a], b = a - 1;
        while (b >= 0 && sw->sel[b] > v) { sw->sel[b + 1] = sw->sel[b]; b--; }
        sw->sel[b + 1] = v;
    }
}

/* Oldest message id in the newest `/v1/state` window (same priority admission
 * and 300-message / 256 KiB body budget as the payload), computed without
 * `since` delta filtering so every poll carries a stable boundary clients can
 * use to scope derived views (Auto-Todo) to the canonical recent window.
 * Progress heartbeats are ephemeral and never stored in m->msgs. */
static long long state_window_from(mailbox *m) {
    state_window sw;
    state_select_window(m, 0, 0, &sw);
    long long window_from = sw.nsel > 0 ? m->msgs[sw.sel[0]]->id : 0;
    free(sw.sel);
    free(sw.picked);
    return window_from;
}

static void handle_evidence_post(hctx *x, const jval *b) {
    mailbox *m = x->m;
    long long t0 = now_ms();
    if (j_int(j_get(b, "schema_version"), -1) != 1) {
        send_err(x->c, 400, "schema_version must be 1"); return;
    }
    const char *receipt_type = j_str(j_get(b, "receipt_type"), "");
    if (!valid_receipt_type(receipt_type)) { send_err(x->c, 400, "invalid receipt_type"); return; }
    const char *source_commit = j_str(j_get(b, "source_commit"), "");
    if (!valid_commit_hex(source_commit)) {
        send_err(x->c, 400, "source_commit must be 40 or 64 lowercase hex"); return;
    }
    const char *target_sha = j_str(j_get(b, "target_sha"), "");
    if (*target_sha && !valid_commit_hex(target_sha)) {
        send_err(x->c, 400, "target_sha must be 40 or 64 lowercase hex"); return;
    }
    const char *criteria = j_str(j_get(b, "criteria_sha256"), "");
    if (!valid_hex_len(criteria, 64)) {
        send_err(x->c, 400, "criteria_sha256 must be 64 lowercase hex"); return;
    }
    const char *digest = j_str(j_get(b, "artifact_digest"), "");
    if (!valid_hex_len(digest, 64)) {
        send_err(x->c, 400, "artifact_digest must be 64 lowercase hex"); return;
    }
    const char *level = j_str(j_get(b, "verification_level"), "");
    if (!valid_evidence_level(level)) { send_err(x->c, 400, "invalid verification_level"); return; }
    const char *verdict = j_str(j_get(b, "verdict"), "");
    if (!valid_evidence_verdict(verdict)) { send_err(x->c, 400, "invalid verdict"); return; }
    const char *producer = j_str(j_get(b, "producer_principal"), "");
    if (!valid_principal(producer)) { send_err(x->c, 400, "producer_principal required"); return; }
    const char *verifier = j_str(j_get(b, "verifier_principal"), "");
    if (*verifier && !valid_principal(verifier)) {
        send_err(x->c, 400, "invalid verifier_principal"); return;
    }
    if (!strcmp(level, "producer_reported") && *verifier) {
        send_err(x->c, 400, "verifier_principal not allowed for producer_reported"); return;
    }
    /* Bind uploader identity to the mTLS CN: producer_reported uploads must come
     * from the producer (same rule as handle_send); attested tiers must come from
     * the named independent verifier so a producer cannot self-issue a pass. */
    if (!strcmp(level, "producer_reported")) {
        if (!x->is_admin && strcmp(producer, x->principal) != 0) {
            send_err(x->c, 403, "producer_principal must match cert CN"); return;
        }
    } else if (*verifier && !x->is_admin && strcmp(verifier, x->principal) != 0) {
        send_err(x->c, 403, "attested receipt must be uploaded by verifier_principal"); return;
    }
    const char *scope = j_str(j_get(b, "scope"), "");
    if (!valid_scope_str(scope)) { send_err(x->c, 400, "scope required (1-128 token chars)"); return; }
    const char *window = j_str(j_get(b, "window"), "");
    if (*window && !valid_scope_str(window)) { send_err(x->c, 400, "invalid window"); return; }
    const char *attestation = j_str(j_get(b, "attestation"), "");
    if (!*attestation) attestation = j_str(j_get(b, "readback"), "");
    if (!*attestation) attestation = j_str(j_get(b, "signature"), "");
    if (!*attestation) attestation = j_str(j_get(b, "evidence_ref"), "");
    if (strlen(attestation) > 512) { send_err(x->c, 400, "attestation too long (max 512)"); return; }
    long long expires_ts = j_int(j_get(b, "expires_ts"), j_int(j_get(b, "expires_at"), 0));
    if (expires_ts < 0) { send_err(x->c, 400, "invalid expires_ts"); return; }
    const char *artifact = j_str(j_get(b, "artifact"), NULL);
    if (!artifact) artifact = j_str(j_get(b, "content"), NULL);
    if (!artifact) { send_err(x->c, 400, "artifact required (stored bytes)"); return; }
    size_t alen = strlen(artifact);
    if (alen == 0) { send_err(x->c, 400, "artifact must not be empty"); return; }
    if (alen > MAX_EVIDENCE_ARTIFACT) { send_err(x->c, 400, "artifact too large (max 256 KiB)"); return; }
    char computed[65];
    sha256_hex(artifact, alen, computed);
    if (strcmp(computed, digest) != 0) {
        send_err(x->c, 400, "artifact_digest must equal sha256(stored bytes)"); return;
    }
    if (!strcmp(level, "producer_reported")) {
        /* Upload-only tier: a producer can never attest its own pass. */
        if (!strcmp(verdict, "pass")) {
            send_err(x->c, 400, "producer_reported receipt cannot attest pass"); return;
        }
    } else {
        if (!*verifier) {
            send_err(x->c, 400, "verifier_principal required for attested receipt"); return;
        }
        if (!strcmp(verifier, producer)) {
            send_err(x->c, 400, "verifier_principal must be independent of producer_principal"); return;
        }
        if (!valid_attestation(attestation)) {
            send_err(x->c, 400, "attestation/readback required for attested receipt"); return;
        }
    }
    const jval *checks = j_get(b, "checks");
    char *checks_json = NULL;
    if (checks && j_type(checks) != J_NULL) {
        sb cj; sb_init(&cj);
        json_serialize(&cj, checks);
        if (cj.len > MAX_EVIDENCE_CHECKS) {
            sb_free(&cj); send_err(x->c, 400, "checks too large (max 64 KiB)"); return;
        }
        checks_json = cj.s;
    }
    pthread_mutex_lock(&m->evidence_mu);
    int existed = 0;       /* 0=new, 1=duplicate, 2=conflict, 3=needs producer upload, 4=quota */
    int same = 0, replace = 0, advance = 0, reset = 0;
    pthread_mutex_lock(&m->mu);
    evidence_t *prev = find_evidence(m, digest);
    if (prev) {
        existed = 1;
        int binding_same = !strcmp(prev->receipt_type, receipt_type)
            && !strcmp(prev->source_commit, source_commit)
            && !strcmp(prev->target_sha, target_sha)
            && !strcmp(prev->criteria_sha256, criteria)
            && !strcmp(prev->producer_principal, producer)
            && !strcmp(prev->scope, scope)
            && !strcmp(prev->window, window);
        same = binding_same
            && !strcmp(prev->verdict, verdict)
            && !strcmp(prev->verification_level, level)
            && !strcmp(prev->verifier_principal, verifier)
            && !strcmp(prev->attestation, attestation)
            && prev->expires_ts == expires_ts
            && same_opt_str(prev->checks, checks_json);
        int prev_revoked = prev->revoked || prev->revoked_ts > 0;
        long long now = wall_ms();
        int prev_expired = !prev_revoked && prev->expires_ts > 0 && now > prev->expires_ts;
        if (prev_revoked || prev_expired) {
            /* Revoked/expired records reset to producer_reported on re-upload. */
            if (binding_same && !strcmp(level, "producer_reported")) { replace = 1; reset = 1; }
            else if (!same) existed = 2;
        } else if (same) {
            /* idempotent content-addressed retry */
        } else if (binding_same && evidence_tier_rank(level) > evidence_tier_rank(prev->verification_level)) {
            /* Monotonic trust-tier advancement while active. */
            replace = 1;
            advance = 1;
        } else {
            existed = 2;
        }
    } else if (!strcmp(level, "service_attested")) {
        /* service_attested is an attestation of a stored producer upload. */
        existed = 3;
    } else {
        size_t total = alen;
        for (int i = 0; i < m->n_evidence; i++) total += m->evidence[i]->artifact_len;
        if (m->n_evidence >= MAX_EVIDENCE_RECORDS || total > MAX_EVIDENCE_TOTAL_BYTES) existed = 4;
    }
    pthread_mutex_unlock(&m->mu);
    if (existed == 4) {
        free(checks_json);
        pthread_mutex_unlock(&m->evidence_mu);
        send_err(x->c, 413, "evidence store quota exceeded");
        return;
    }
    if (existed == 3) {
        free(checks_json);
        pthread_mutex_unlock(&m->evidence_mu);
        send_err(x->c, 409, "service_attested requires prior producer_reported upload");
        return;
    }
    if (existed == 2) {
        free(checks_json);
        pthread_mutex_unlock(&m->evidence_mu);
        send_err(x->c, 409, "digest already stored with conflicting or lower-tier receipt");
        return;
    }
    if (existed == 1 && same) {
        free(checks_json);
        pthread_mutex_unlock(&m->evidence_mu);
        sb out; sb_init(&out);
        sb_puts(&out, "{\"ok\":true,\"digest\":"); sb_json_str(&out, digest, strlen(digest));
        sb_puts(&out, ",\"idempotent\":true}");
        send_json(x->c, 200, out.s); sb_free(&out);
        metric_record(m, M_SEND, now_ms() - t0, 0);
        return;
    }
    sb cmd; sb_init(&cmd);
    sb_puts(&cmd, "{\"op\":\"evidence\",\"digest\":"); sb_json_str(&cmd, digest, strlen(digest));
    sb_puts(&cmd, ",\"receipt_type\":"); sb_json_str(&cmd, receipt_type, strlen(receipt_type));
    sb_puts(&cmd, ",\"schema_version\":1,\"source_commit\":"); sb_json_str(&cmd, source_commit, strlen(source_commit));
    sb_puts(&cmd, ",\"target_sha\":"); sb_json_str(&cmd, target_sha, strlen(target_sha));
    sb_puts(&cmd, ",\"criteria_sha256\":"); sb_json_str(&cmd, criteria, strlen(criteria));
    sb_puts(&cmd, ",\"artifact_digest\":"); sb_json_str(&cmd, digest, strlen(digest));
    sb_puts(&cmd, ",\"verification_level\":"); sb_json_str(&cmd, level, strlen(level));
    sb_puts(&cmd, ",\"producer_principal\":"); sb_json_str(&cmd, producer, strlen(producer));
    sb_puts(&cmd, ",\"verifier_principal\":"); sb_json_str(&cmd, verifier, strlen(verifier));
    sb_puts(&cmd, ",\"verdict\":"); sb_json_str(&cmd, verdict, strlen(verdict));
    sb_puts(&cmd, ",\"scope\":"); sb_json_str(&cmd, scope, strlen(scope));
    sb_puts(&cmd, ",\"window\":"); sb_json_str(&cmd, window, strlen(window));
    sb_puts(&cmd, ",\"attestation\":"); sb_json_str(&cmd, attestation, strlen(attestation));
    sb_puts(&cmd, ",\"checks\":");
    if (checks_json) sb_puts(&cmd, checks_json); else sb_puts(&cmd, "null");
    sb_puts(&cmd, ",\"artifact\":"); sb_json_str(&cmd, artifact, alen);
    sb_printf(&cmd, ",\"created_ts\":%lld,\"expires_ts\":%lld,\"revoked\":0,\"revoked_by\":\"\",\"revoked_ts\":0,\"replace\":%d}",
              wall_ms(), expires_ts, replace ? 1 : 0);
    free(checks_json);
    long long idx = 0;
    int rc = propose(m, &cmd, &idx);
    sb_free(&cmd);
    pthread_mutex_unlock(&m->evidence_mu);
    if (rc == 0) {
        sb out; sb_init(&out);
        sb_puts(&out, "{\"ok\":true,\"digest\":"); sb_json_str(&out, digest, strlen(digest));
        sb_printf(&out, ",\"idempotent\":false%s%s}",
                  advance ? ",\"advanced\":true" : "",
                  reset ? ",\"reset\":true" : "");
        send_json(x->c, 200, out.s); sb_free(&out);
        metric_record(m, M_SEND, now_ms() - t0, 0);
    } else if (rc == -1) { metric_record(m, M_SEND, now_ms() - t0, 1); send_err(x->c, 503, "not leader"); }
    else { metric_record(m, M_SEND, now_ms() - t0, 1); send_err(x->c, 500, "propose failed"); }
}

static void handle_evidence_get(hctx *x, const char *digest) {
    mailbox *m = x->m;
    long long t0 = now_ms();
    if (!valid_hex_len(digest, 64)) {
        send_err(x->c, 400, "invalid digest (64 lowercase hex)"); return;
    }
    int rrc = raft_rt_read_index(m->rt, 2000);
    metric_record(m, M_READ_INDEX, now_ms() - t0, rrc != 0);
    if (rrc != 0) { send_err(x->c, 503, "read barrier failed"); return; }
    pthread_mutex_lock(&m->mu);
    evidence_t *e = find_evidence(m, digest);
    if (!e) { pthread_mutex_unlock(&m->mu); send_err(x->c, 404, "evidence not found"); return; }
    /* A digest is never a bearer credential: re-authorize the current
     * principal on every fetch (admin/lead, producer, or named verifier). */
    int allowed = x->is_admin
        || (e->producer_principal && !strcmp(e->producer_principal, x->principal))
        || (evidence_is_attested(e) && e->verifier_principal && e->verifier_principal[0]
            && !strcmp(e->verifier_principal, x->principal));
    if (!allowed) {
        pthread_mutex_unlock(&m->mu);
        send_err(x->c, 403, "current principal is not authorized to read this evidence");
        return;
    }
    long long now = wall_ms();
    int revoked = e->revoked || e->revoked_ts > 0;
    int expired = !revoked && e->expires_ts > 0 && now > e->expires_ts;
    const char *state = revoked ? "revoked" : (expired ? "expired" : "valid");
    int can_pass = !revoked && !expired && !strcmp(e->verdict, "pass")
        && (!strcmp(e->verification_level, "independently_read")
            || !strcmp(e->verification_level, "service_attested"));
    sb out; sb_init(&out);
    sb_puts(&out, "{\"digest\":"); sb_json_str(&out, e->digest, strlen(e->digest));
    sb_puts(&out, ",\"receipt_type\":"); sb_json_str(&out, e->receipt_type ? e->receipt_type : "", strlen(e->receipt_type ? e->receipt_type : ""));
    sb_printf(&out, ",\"schema_version\":%d", e->schema_version);
    sb_puts(&out, ",\"source_commit\":"); sb_json_str(&out, e->source_commit ? e->source_commit : "", strlen(e->source_commit ? e->source_commit : ""));
    sb_puts(&out, ",\"target_sha\":"); sb_json_str(&out, e->target_sha ? e->target_sha : "", strlen(e->target_sha ? e->target_sha : ""));
    sb_puts(&out, ",\"criteria_sha256\":"); sb_json_str(&out, e->criteria_sha256 ? e->criteria_sha256 : "", strlen(e->criteria_sha256 ? e->criteria_sha256 : ""));
    sb_puts(&out, ",\"artifact_digest\":"); sb_json_str(&out, e->artifact_digest ? e->artifact_digest : "", strlen(e->artifact_digest ? e->artifact_digest : ""));
    sb_puts(&out, ",\"verification_level\":"); sb_json_str(&out, e->verification_level ? e->verification_level : "", strlen(e->verification_level ? e->verification_level : ""));
    sb_puts(&out, ",\"producer_principal\":"); sb_json_str(&out, e->producer_principal ? e->producer_principal : "", strlen(e->producer_principal ? e->producer_principal : ""));
    sb_puts(&out, ",\"verifier_principal\":"); sb_json_str(&out, e->verifier_principal ? e->verifier_principal : "", strlen(e->verifier_principal ? e->verifier_principal : ""));
    sb_puts(&out, ",\"verdict\":"); sb_json_str(&out, e->verdict ? e->verdict : "", strlen(e->verdict ? e->verdict : ""));
    sb_puts(&out, ",\"scope\":"); sb_json_str(&out, e->scope ? e->scope : "", strlen(e->scope ? e->scope : ""));
    sb_puts(&out, ",\"window\":"); sb_json_str(&out, e->window ? e->window : "", strlen(e->window ? e->window : ""));
    sb_puts(&out, ",\"attestation\":"); sb_json_str(&out, e->attestation ? e->attestation : "", strlen(e->attestation ? e->attestation : ""));
    sb_puts(&out, ",\"checks\":"); if (e->checks && e->checks[0]) sb_puts(&out, e->checks); else sb_puts(&out, "null");
    sb_puts(&out, ",\"artifact\":"); sb_json_str(&out, e->artifact ? e->artifact : "", e->artifact_len);
    sb_printf(&out, ",\"created_ts\":%lld,\"expires_ts\":%lld,\"revoked\":%s",
              e->created_ts, e->expires_ts, revoked ? "true" : "false");
    sb_puts(&out, ",\"revoked_by\":"); sb_json_str(&out, e->revoked_by ? e->revoked_by : "", strlen(e->revoked_by ? e->revoked_by : ""));
    sb_printf(&out, ",\"revoked_ts\":%lld,\"state\":\"%s\",\"can_pass\":%s}",
              e->revoked_ts, state, can_pass ? "true" : "false");
    pthread_mutex_unlock(&m->mu);
    send_json(x->c, 200, out.s); sb_free(&out);
    metric_record(m, M_STATE, now_ms() - t0, 0);
}

static void handle_evidence_revoke(hctx *x, const char *digest) {
    mailbox *m = x->m;
    long long t0 = now_ms();
    if (!valid_hex_len(digest, 64)) {
        send_err(x->c, 400, "invalid digest (64 lowercase hex)"); return;
    }
    pthread_mutex_lock(&m->evidence_mu);
    pthread_mutex_lock(&m->mu);
    evidence_t *e = find_evidence(m, digest);
    if (!e) {
        pthread_mutex_unlock(&m->mu);
        pthread_mutex_unlock(&m->evidence_mu);
        send_err(x->c, 404, "evidence not found");
        return;
    }
    int allowed = x->is_admin
        || (e->producer_principal && !strcmp(e->producer_principal, x->principal))
        || (evidence_is_attested(e) && e->verifier_principal && e->verifier_principal[0]
            && !strcmp(e->verifier_principal, x->principal));
    int already = e->revoked || e->revoked_ts > 0;
    pthread_mutex_unlock(&m->mu);
    if (!allowed) {
        pthread_mutex_unlock(&m->evidence_mu);
        send_err(x->c, 403, "current principal is not authorized to revoke this evidence");
        return;
    }
    if (already) {
        pthread_mutex_unlock(&m->evidence_mu);
        sb out; sb_init(&out);
        sb_puts(&out, "{\"ok\":true,\"digest\":"); sb_json_str(&out, digest, strlen(digest));
        sb_puts(&out, ",\"revoked\":true,\"idempotent\":true}");
        send_json(x->c, 200, out.s); sb_free(&out);
        metric_record(m, M_SEND, now_ms() - t0, 0);
        return;
    }
    sb cmd; sb_init(&cmd);
    sb_puts(&cmd, "{\"op\":\"evidence_revoke\",\"digest\":"); sb_json_str(&cmd, digest, strlen(digest));
    sb_puts(&cmd, ",\"revoked_by\":"); sb_json_str(&cmd, x->principal, strlen(x->principal));
    sb_printf(&cmd, ",\"revoked_ts\":%lld}", wall_ms());
    long long idx = 0;
    int rc = propose(m, &cmd, &idx);
    sb_free(&cmd);
    pthread_mutex_unlock(&m->evidence_mu);
    if (rc == 0) {
        sb out; sb_init(&out);
        sb_puts(&out, "{\"ok\":true,\"digest\":"); sb_json_str(&out, digest, strlen(digest));
        sb_puts(&out, ",\"revoked\":true,\"idempotent\":false}");
        send_json(x->c, 200, out.s); sb_free(&out);
        metric_record(m, M_SEND, now_ms() - t0, 0);
    } else if (rc == -1) { metric_record(m, M_SEND, now_ms() - t0, 1); send_err(x->c, 503, "not leader"); }
    else { metric_record(m, M_SEND, now_ms() - t0, 1); send_err(x->c, 500, "propose failed"); }
}

static void handle_state(hctx *x) {
    mailbox *m = x->m;
    long long t0 = now_ms();
    int rrc = raft_rt_read_index(m->rt, 2000);
    metric_record(m, M_READ_INDEX, now_ms() - t0, rrc != 0);
    if (rrc != 0) { metric_record(m, M_STATE, now_ms() - t0, 1); send_err(x->c, 503, "read barrier failed"); return; }
    int role = raft_rt_role(m->rt);
    int lid = raft_rt_leader_id(m->rt);
    long long term = raft_rt_term(m->rt);
    long long commit = raft_rt_commit(m->rt);
    long long last = raft_rt_last_index(m->rt);
    long long snap = raft_rt_snapshot_index(m->rt);
    sb out; sb_init(&out);
    long long uptime_s = (now_ms() - m->started_ms) / 1000;
    if (uptime_s < 0) uptime_s = 0;
    sb_printf(&out, "{\"version\":\"%s\",\"cluster\":{\"node\":%d,\"role\":\"%s\",\"leader\":%d,\"term\":%lld,\"commit\":%lld,\"last_index\":%lld,\"snapshot\":%lld,\"uptime_s\":%lld}",
              RELAY_VERSION, m->node_id, raft_role_name(role), lid, term, commit, last, snap, uptime_s);
    pthread_mutex_lock(&m->mu);
    char ab[16] = {0};
    int active_only = query_param(x->r->query, "active", ab, sizeof(ab)) &&
                      strcmp(ab, "0") && strcmp(ab, "false");
    if (active_only) {
        /* Cross-thread continuation checks only need queued/running tasks with
         * full bodies, not the entire feed: keep this response tiny. */
        sb_puts(&out, ",\"messages\":[");
        int a_first = 1;
        for (int i = 0; i < m->n_msgs; i++) {
            message_t *msg = m->msgs[i];
            if (strcmp(msg->kind, "task")) continue;
            const char *st = msg->state ? msg->state : "";
            if (strcmp(st, "queued") && strcmp(st, "running")) continue;
            if (!a_first) sb_putc(&out, ',');
            a_first = 0;
            sb_message(&out, msg);
        }
        sb_puts(&out, "]}");
        pthread_mutex_unlock(&m->mu);
        send_json(x->c, 200, out.s); sb_free(&out);
        metric_record(m, M_STATE, now_ms() - t0, 0);
        return;
    }
    long long now = now_ms();
    char sbuf[32] = {0};
    long long since = 0;
    int delta = 0;
    if (query_param(x->r->query, "since", sbuf, sizeof(sbuf))) {
        since = strtoll(sbuf, NULL, 10);
        if (since > 0) {
            int new_count = 0;
            for (int i = m->n_msgs - 1; i >= 0; i--) {
                if (m->msgs[i]->id <= since) break;
                if (++new_count > 120) break;
            }
            delta = new_count <= 120;
        }
    }
    state_window sw;
    state_select_window(m, delta, since, &sw);
    long long window_from = delta ? state_window_from(m) : (sw.nsel > 0 ? m->msgs[sw.sel[0]]->id : 0);
    if (delta) sb_puts(&out, ",\"delta\":true");
    sb_printf(&out, ",\"window_from\":%lld", window_from);
    sb_puts(&out, ",\"agents\":[");
    int sae = 0;
    long long wnow = wall_ms();
    for (int i = 0; i < m->n_agents; i++) {
        agent_t *a = &m->agents[i];
        if (is_human_identity(a->name)) continue;
        if (sae++) sb_putc(&out, ',');
        sb_puts(&out, "{\"name\":"); sb_json_str(&out, a->name, strlen(a->name));
        sb_puts(&out, ",\"harness\":"); sb_json_str(&out, a->harness ? a->harness : "", strlen(a->harness ? a->harness : ""));
        sb_puts(&out, ",\"caps\":"); sb_strlist(&out, &a->caps);
        sb_puts(&out, ",\"groups\":"); sb_strlist(&out, &a->groups);
        sb_puts(&out, ",\"topics\":"); sb_strlist(&out, &a->topics);
        int online = !a->closed && a->last_seen_ms > 0 && (now - a->last_seen_ms) < ONLINE_WINDOW_MS;
        sb_printf(&out, ",\"pending\":%d,\"closed\":%s,\"online\":%s,\"reg_idx\":%lld,\"slots\":%d}",
                  agent_pending_count(m, a, wnow), a->closed ? "true" : "false", online ? "true" : "false", a->reg_idx, a->slots);
    }
    sb_puts(&out, "],\"groups\":[");
    for (int i = 0; i < m->n_groups; i++) { if (i) sb_putc(&out, ','); sb_group(&out, &m->groups[i]); }
    sb_puts(&out, "],\"messages\":[");
    int emitted = 0;
    for (int k = 0; k < sw.nsel; k++) {
        if (emitted++) sb_putc(&out, ',');
        sb_message_preview(&out, m->msgs[sw.sel[k]]);
    }
    free(sw.sel);
    free(sw.picked);
    sb_puts(&out, "],\"live_progress\":[");
    int lp_emitted = 0;
    long long lp_now = wall_ms();
    for (int i = 0; i < MAX_LIVE_PROG; i++) {
        live_prog_t *lp = &m->live_prog[i];
        if (!live_prog_is_active_locked(m, lp, lp_now)) continue;
        if (lp_emitted++) sb_putc(&out, ',');
        sb_puts(&out, "{\"task_id\":"); sb_printf(&out, "%lld", lp->task_id);
        sb_puts(&out, ",\"from\":"); sb_json_str(&out, lp->from, strlen(lp->from));
        sb_puts(&out, ",\"ts\":"); sb_printf(&out, "%lld", lp->ts);
        sb_puts(&out, ",\"seq\":"); sb_printf(&out, "%lld", lp->seq);
        sb_puts(&out, ",\"body\":"); sb_json_str(&out, lp->body, lp->body_len);
        sb_putc(&out, '}');
    }
    long long ev_ack = m->event_ack_seq;
    long long ev_latest = m->n_events > 0 ? m->events[m->n_events - 1]->seq : 0;
    sb_printf(&out, "],\"event_ack_seq\":%lld,\"event_latest_seq\":%lld}", ev_ack, ev_latest);
    pthread_mutex_unlock(&m->mu);
    send_json(x->c, 200, out.s); sb_free(&out);
    metric_record(m, M_STATE, now_ms() - t0, 0);
}
static long long msg_root(mailbox *m, long long id) {
    message_t *cur = find_msg(m, id);
    int guard = 0;
    while (cur && cur->reply_to > 0 && guard++ < 32) {
        message_t *parent = find_msg(m, cur->reply_to);
        if (!parent) break;
        cur = parent;
    }
    return cur ? cur->id : id;
}

static void handle_message_thread(hctx *x, long long id) {
    mailbox *m = x->m;
    if (id <= 0) { send_err(x->c, 400, "invalid message id"); return; }
    long long before = 0, limit = 200;
    char qb[32] = {0}, ql[32] = {0}, qs[8] = {0};
    int single = query_param(x->r->query, "single", qs, sizeof(qs)) && strcmp(qs, "0") && strcmp(qs, "false");
    if (query_param(x->r->query, "before", qb, sizeof(qb))) before = strtoll(qb, NULL, 10);
    if (query_param(x->r->query, "limit", ql, sizeof(ql))) limit = strtoll(ql, NULL, 10);
    if (limit < 1) limit = 1;
    if (limit > 400) limit = 400;
    pthread_mutex_lock(&m->mu);
    message_t *any = find_msg(m, id);
    if (!any) { pthread_mutex_unlock(&m->mu); send_err(x->c, 404, "not found"); return; }
    long long root = msg_root(m, id);
    if (single) {
        sb one; sb_init(&one);
        sb_printf(&one, "{\"root\":%lld,\"has_more\":false,\"messages\":[", root);
        sb_message(&one, any);
        sb_puts(&one, "]}");
        pthread_mutex_unlock(&m->mu);
        send_json(x->c, 200, one.s); sb_free(&one);
        return;
    }
    /* thread members in id order */
    int n_thread = 0;
    for (int i = 0; i < m->n_msgs; i++) {
        message_t *msg = m->msgs[i];
        if (msg->id == root || msg_root(m, msg->id) == root) n_thread++;
    }
    int *idx = xcalloc((size_t)(n_thread ? n_thread : 1), sizeof(int));
    int k = 0, has_more = 0;
    for (int i = 0; i < m->n_msgs; i++) {
        message_t *msg = m->msgs[i];
        if (msg->id != root && msg_root(m, msg->id) != root) continue;
        if (before > 0 && msg->id >= before) continue;
        idx[k++] = i;
    }
    /* keep the newest `limit` of the selected window */
    int start_i = k > (int)limit ? k - (int)limit : 0;
    if (start_i > 0) {
        /* the root alone does not make a page "older"; a real reply does */
        for (int j = 0; j < start_i; j++) {
            if (m->msgs[idx[j]]->id != root) { has_more = 1; break; }
        }
    }
    sb out; sb_init(&out);
    sb_printf(&out, "{\"root\":%lld,\"has_more\":%s,\"messages\":[", root, has_more ? "true" : "false");
    int cnt = 0;
    /* the root is the anchor of the thread: always include it */
    message_t *root_msg = find_msg(m, root);
    if (root_msg) { sb_message(&out, root_msg); cnt++; }
    for (int j = start_i; j < k; j++) {
        message_t *msg = m->msgs[idx[j]];
        if (msg->id == root) continue;
        if (cnt) sb_putc(&out, ',');
        sb_message(&out, msg);
        cnt++;
    }
    sb_puts(&out, "]}");
    free(idx);
    pthread_mutex_unlock(&m->mu);
    send_json(x->c, 200, out.s); sb_free(&out);
}

static void sort_u32(uint32_t *a, int n) {
    for (int i = 1; i < n; i++) {
        uint32_t k = a[i]; int j = i - 1;
        while (j >= 0 && a[j] > k) { a[j + 1] = a[j]; j--; }
        a[j + 1] = k;
    }
}
static void handle_metrics(hctx *x) {
    mailbox *m = x->m;
    int role = raft_rt_role(m->rt);
    int lid = raft_rt_leader_id(m->rt);
    long long term = raft_rt_term(m->rt);
    long long commit = raft_rt_commit(m->rt);
    long long last = raft_rt_last_index(m->rt);
    long long snap = raft_rt_snapshot_index(m->rt);
    long long uptime_s = (now_ms() - m->started_ms) / 1000;
    if (uptime_s < 0) uptime_s = 0;

    metric_slot copy[M_COUNT];
    int n_agents = 0, n_online = 0, n_closed = 0, n_groups = 0, n_msgs = 0, n_fb = 0, n_fb_open = 0, active_conns = 0;
    long long queued_total = 0, queued_closed = 0;
    long long ev_ack = 0, ev_latest = 0;
    int n_events = 0, ev_unacked = 0;
    fe_metrics_t fe_copy;
    size_t msg_body_bytes = 0;

    pthread_mutex_lock(&m->mu);
    memcpy(copy, m->metrics, sizeof(copy));
    fe_copy = m->fe;
    ev_ack = m->event_ack_seq;
    n_events = m->n_events;
    ev_latest = n_events > 0 ? m->events[n_events - 1]->seq : 0;
    for (int i = 0; i < n_events; i++) if (m->events[i]->seq > ev_ack) ev_unacked++;
    long long now = now_ms();
    long long wnow = wall_ms();
    n_agents = 0;
    for (int i = 0; i < m->n_agents; i++) {
        agent_t *a = &m->agents[i];
        if (is_human_identity(a->name)) continue;
        n_agents++;
        int pend = agent_pending_count(m, a, wnow);
        if (a->closed) { n_closed++; queued_closed += pend; }
        else {
            if (a->last_seen_ms > 0 && (now - a->last_seen_ms) < ONLINE_WINDOW_MS) n_online++;
            queued_total += pend;
        }
    }
    n_groups = m->n_groups;
    n_msgs = m->n_msgs;
    for (int i = 0; i < m->n_msgs; i++) msg_body_bytes += strlen(m->msgs[i]->body);
    n_fb = m->n_feedbacks;
    for (int i = 0; i < m->n_feedbacks; i++) if (!strcmp(m->feedbacks[i]->status, "open")) n_fb_open++;
    active_conns = m->active_conns;
    pthread_mutex_unlock(&m->mu);

    sb out; sb_init(&out);
    sb_printf(&out, "{\"version\":\"%s\",\"cluster\":{\"node\":%d,\"role\":\"%s\",\"leader\":%d,\"term\":%lld,\"commit\":%lld,\"last_index\":%lld,\"snapshot\":%lld,\"uptime_s\":%lld}",
              RELAY_VERSION, m->node_id, raft_role_name(role), lid, term, commit, last, snap, uptime_s);
    sb_printf(&out, ",\"mailbox\":{\"agents_total\":%d,\"agents_online\":%d,\"agents_closed\":%d,\"groups_total\":%d,\"messages_total\":%d,\"message_body_bytes\":%zu,\"queued_total\":%lld,\"queued_closed\":%lld,\"feedback_total\":%d,\"feedback_open\":%d,\"active_conns\":%d}",
              n_agents, n_online, n_closed, n_groups, n_msgs, msg_body_bytes, queued_total, queued_closed, n_fb, n_fb_open, active_conns);
    sb_printf(&out, ",\"completion_events\":{\"retained\":%d,\"latest_seq\":%lld,\"ack_seq\":%lld,\"unacked\":%d}",
              n_events, ev_latest, ev_ack, ev_unacked);
    sb_printf(&out, ",\"fe\":{\"reports\":%lld,\"updated_ms\":%lld,\"render_p95_ms\":%u,\"poll_p95_ms\":%u,\"notify_delivered\":%llu,\"notify_suppressed\":%llu,\"notify_blocked\":%llu,\"notify_errors\":%llu,\"long_tasks\":%u,\"state_bytes\":%u}",
              fe_copy.reports, fe_copy.updated_ms, fe_copy.render_p95_ms, fe_copy.poll_p95_ms,
              (unsigned long long)fe_copy.notify_delivered, (unsigned long long)fe_copy.notify_suppressed,
              (unsigned long long)fe_copy.notify_blocked, (unsigned long long)fe_copy.notify_errors,
              fe_copy.long_tasks, fe_copy.state_bytes);
    sb_puts(&out, ",\"ops\":{");
    for (int i = 0; i < M_COUNT; i++) {
        metric_slot *s = &copy[i];
        uint32_t p50 = 0, p95 = 0;
        if (s->sample_n > 0) {
            uint32_t tmp[METRIC_SAMPLES];
            memcpy(tmp, s->samples, sizeof(uint32_t) * (size_t)s->sample_n);
            sort_u32(tmp, s->sample_n);
            p50 = tmp[(s->sample_n - 1) / 2];
            int idx95 = (int)((s->sample_n * 95) / 100);
            if (idx95 >= s->sample_n) idx95 = s->sample_n - 1;
            p95 = tmp[idx95];
        }
        uint64_t avg = s->count ? (s->total_ms / s->count) : 0;
        if (i) sb_putc(&out, ',');
        sb_printf(&out, "\"%s\":{\"count\":%llu,\"errors\":%llu,\"avg_ms\":%llu,\"p50_ms\":%u,\"p95_ms\":%u,\"max_ms\":%u}",
                  metric_names[i], (unsigned long long)s->count, (unsigned long long)s->errors,
                  (unsigned long long)avg, p50, p95, s->max_ms);
    }
    sb_puts(&out, "}}");
    send_json(x->c, 200, out.s); sb_free(&out);
}
static void handle_events(hctx *x) {
    mailbox *m = x->m;
    char qa[32] = {0}, ql[32] = {0};
    long long after = -1;
    int limit = 64;
    if (query_param(x->r->query, "after", qa, sizeof(qa))) after = strtoll(qa, NULL, 10);
    if (query_param(x->r->query, "limit", ql, sizeof(ql))) {
        int lv = atoi(ql);
        if (lv > 0 && lv <= 256) limit = lv;
    }
    sb out; sb_init(&out);
    pthread_mutex_lock(&m->mu);
    long long ack_seq = m->event_ack_seq;
    long long latest_seq = m->n_events > 0 ? m->events[m->n_events - 1]->seq : 0;
    long long cursor = after >= 0 ? after : ack_seq;
    int unacked = 0;
    for (int i = 0; i < m->n_events; i++) if (m->events[i]->seq > ack_seq) unacked++;
    sb_printf(&out, "{\"ack_seq\":%lld,\"latest_seq\":%lld,\"unacked\":%d,\"events\":[", ack_seq, latest_seq, unacked);
    int emitted = 0;
    for (int i = 0; i < m->n_events && emitted < limit; i++) {
        if (m->events[i]->seq <= cursor) continue;
        if (emitted++) sb_putc(&out, ',');
        sb_completion_event(&out, m->events[i]);
    }
    sb_puts(&out, "]}");
    pthread_mutex_unlock(&m->mu);
    send_json(x->c, 200, out.s); sb_free(&out);
}

static void handle_events_ack(hctx *x, const jval *b) {
    mailbox *m = x->m;
    long long seq = j_int(j_get(b, "seq"), 0);
    if (seq <= 0) { send_err(x->c, 400, "seq must be > 0"); return; }
    sb cmd; sb_init(&cmd);
    sb_printf(&cmd, "{\"op\":\"events_ack\",\"seq\":%lld}", seq);
    long long idx = 0;
    int rc = propose(m, &cmd, &idx);
    sb_free(&cmd);
    if (rc == 0) {
        pthread_mutex_lock(&m->mu);
        long long ack_seq = m->event_ack_seq;
        pthread_mutex_unlock(&m->mu);
        char resp[128];
        snprintf(resp, sizeof(resp), "{\"ok\":true,\"ack_seq\":%lld}", ack_seq);
        send_json(x->c, 200, resp);
    } else if (rc == -1) send_err(x->c, 503, "not leader");
    else send_err(x->c, 500, "propose failed");
}

static void handle_fe_metrics(hctx *x, const jval *b) {
    mailbox *m = x->m;
    pthread_mutex_lock(&m->mu);
    m->fe.reports++;
    m->fe.updated_ms = wall_ms();
    long long v;
    v = j_int(j_get(b, "render_p95_ms"), -1); if (v >= 0) m->fe.render_p95_ms = (uint32_t)v;
    v = j_int(j_get(b, "poll_p95_ms"), -1); if (v >= 0) m->fe.poll_p95_ms = (uint32_t)v;
    v = j_int(j_get(b, "notify_delivered"), -1); if (v >= 0) m->fe.notify_delivered = (uint64_t)v;
    v = j_int(j_get(b, "notify_suppressed"), -1); if (v >= 0) m->fe.notify_suppressed = (uint64_t)v;
    v = j_int(j_get(b, "notify_blocked"), -1); if (v >= 0) m->fe.notify_blocked = (uint64_t)v;
    v = j_int(j_get(b, "notify_errors"), -1); if (v >= 0) m->fe.notify_errors = (uint64_t)v;
    v = j_int(j_get(b, "long_tasks"), -1); if (v >= 0) m->fe.long_tasks = (uint32_t)v;
    v = j_int(j_get(b, "state_bytes"), -1); if (v >= 0) m->fe.state_bytes = (uint32_t)v;
    pthread_mutex_unlock(&m->mu);
    send_json(x->c, 200, "{\"ok\":true}");
}

static void handle_agents(hctx *x) {
    mailbox *m = x->m;
    sb out; sb_init(&out); sb_puts(&out, "{\"agents\":[");
    pthread_mutex_lock(&m->mu);
    long long wnow = wall_ms();
    int ae = 0;
    for (int i = 0; i < m->n_agents; i++) {
        agent_t *a = &m->agents[i];
        if (is_human_identity(a->name)) continue;
        if (ae++) sb_putc(&out, ',');
        sb_puts(&out, "{\"name\":"); sb_json_str(&out, a->name, strlen(a->name));
        sb_puts(&out, ",\"harness\":"); sb_json_str(&out, a->harness ? a->harness : "", strlen(a->harness ? a->harness : ""));
        sb_puts(&out, ",\"caps\":"); sb_strlist(&out, &a->caps);
        sb_puts(&out, ",\"groups\":"); sb_strlist(&out, &a->groups);
        sb_puts(&out, ",\"topics\":"); sb_strlist(&out, &a->topics);
        sb_printf(&out, ",\"pending\":%d,\"closed\":%d}", agent_pending_count(m, a, wnow), a->closed);
    }
    pthread_mutex_unlock(&m->mu);
    sb_puts(&out, "]}");
    send_json(x->c, 200, out.s); sb_free(&out);
}
static void handle_groups(hctx *x) {
    mailbox *m = x->m;
    sb out; sb_init(&out); sb_puts(&out, "{\"groups\":[");
    pthread_mutex_lock(&m->mu);
    for (int i = 0; i < m->n_groups; i++) { if (i) sb_putc(&out, ','); sb_group(&out, &m->groups[i]); }
    pthread_mutex_unlock(&m->mu);
    sb_puts(&out, "]}");
    send_json(x->c, 200, out.s); sb_free(&out);
}
static void handle_log(hctx *x) {
    mailbox *m = x->m;
    char sbuf[32] = {0};
    query_param(x->r->query, "since", sbuf, sizeof(sbuf));
    long long since = sbuf[0] ? strtoll(sbuf, NULL, 10) : 0;
    sb out; sb_init(&out); sb_puts(&out, "{\"messages\":[");
    pthread_mutex_lock(&m->mu);
    int first = 1;
    for (int i = 0; i < m->n_msgs; i++) {
        if (m->msgs[i]->id <= since) continue;
        if (!first) sb_putc(&out, ',');
        first = 0;
        sb_message(&out, m->msgs[i]);
    }
    pthread_mutex_unlock(&m->mu);
    sb_puts(&out, "]}");
    send_json(x->c, 200, out.s); sb_free(&out);
}
static const char *static_type(const char *path) {
    const char *dot = strrchr(path, '.');
    if (!dot) return NULL;
    if (!strcmp(dot, ".html")) return "text/html; charset=utf-8";
    if (!strcmp(dot, ".js")) return "text/javascript; charset=utf-8";
    if (!strcmp(dot, ".css")) return "text/css; charset=utf-8";
    if (!strcmp(dot, ".svg")) return "image/svg+xml";
    if (!strcmp(dot, ".json")) return "application/json; charset=utf-8";
    if (!strcmp(dot, ".png")) return "image/png";
    if (!strcmp(dot, ".woff2")) return "font/woff2";
    return NULL;
}

/* The web root is a small static tree: index.html, style.css, app.js and
 * lib JS modules. Only those asset shapes are served; anything with a dot
 * segment, a backslash or an unknown extension is a 404. */
static void serve_static(mailbox *m, hconn *c, const char *rel) {
    const char *root = m->cfg.web_root ? m->cfg.web_root : "/opt/relay/web";
    if (!rel || !*rel || !strcmp(rel, "/") || !strcmp(rel, "/ui") || !strcmp(rel, "/index.html")) rel = "/index.html";
    if (rel[0] != '/' || strstr(rel, "..") || strchr(rel, '\\')) { send_err(c, 404, "not found"); return; }
    for (const char *q = rel; *q; q++) {
        unsigned char ch = (unsigned char)*q;
        if (!(isalnum(ch) || ch == '/' || ch == '.' || ch == '_' || ch == '-')) { send_err(c, 404, "not found"); return; }
    }
    const char *type = static_type(rel);
    if (!type) { send_err(c, 404, "not found"); return; }
    sb path; sb_init(&path); sb_printf(&path, "%s%s", root, rel);
    FILE *f = fopen(path.s, "rb");
    sb_free(&path);
    if (!f) { send_err(c, 404, "not found"); return; }
    sb b; sb_init(&b); char buf[8192];
    size_t n;
    while ((n = fread(buf, 1, sizeof(buf), f)) > 0) sb_putn(&b, buf, n);
    fclose(f);
    const char *headers = NULL;
    if (!strcmp(type, "text/html; charset=utf-8"))
        headers = "Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self' https://static.cloudflareinsights.com; img-src 'self' data:; font-src 'self'; connect-src 'self' https://cloudflareinsights.com; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\nCache-Control: no-store\r\n";
    else if (!strcmp(type, "font/woff2"))
        headers = "Cache-Control: public, max-age=31536000, immutable\r\n";
    else
        headers = "Cache-Control: no-store\r\n";
    send_full(c, 200, type, headers, b.s, b.len);
    sb_free(&b);
}

/* ---------------- web auth endpoints ---------------- */
static void send_auth_cookie(mailbox *m, hconn *c, int status, const char *set_cookie) {
    (void)m;
    sb hdr; sb_init(&hdr);
    if (set_cookie) sb_printf(&hdr, "Set-Cookie: %s\r\n", set_cookie);
    const char *body = "{\"ok\":true}";
    send_full(c, status, "application/json; charset=utf-8", hdr.s, body, strlen(body));
    sb_free(&hdr);
}
static void handle_auth(mailbox *m, hconn *c, hreq *r, const char *action) {
    if (!strcmp(action, "status") && !strcmp(r->method, "GET")) {
        char tok[128]; int authed = 0;
        if (cookie_token(r, tok, sizeof(tok))) {
            pthread_mutex_lock(&m->mu);
            authed = session_valid_locked(m, tok);
            pthread_mutex_unlock(&m->mu);
        }
        char body[160];
        snprintf(body, sizeof(body), "{\"authenticated\":%s,\"otp_configured\":%s}", authed ? "true" : "false", m->otp_configured ? "true" : "false");
        send_json(c, 200, body);
        return;
    }
    if (!strcmp(action, "login") && !strcmp(r->method, "POST")) {
        if (!m->otp_configured) { send_err(c, 503, "otp not configured"); return; }
        jval *b = json_parse(r->body ? r->body : "");
        if (!b || j_type(b) != J_OBJ) { json_free(b); send_err(c, 400, "bad json"); return; }
        const char *code = j_str(j_get(b, "code"), "");
        char digits[8]; int dn = 0; int bad_char = 0;
        for (const char *p = code; *p; p++) {
            if (isdigit((unsigned char)*p)) {
                if (dn < 7) digits[dn] = *p;
                dn++;
            } else if (*p != ' ' && *p != '-') {
                bad_char = 1;
            }
        }
        digits[dn < 7 ? dn : 7] = 0;
        pthread_mutex_lock(&m->mu);
        long long now = wall_ms();
        if (now - m->login_window_ms > 60000) { m->login_window_ms = now; m->login_fails = 0; }
        if (m->login_fails >= 8) { pthread_mutex_unlock(&m->mu); json_free(b); send_err(c, 429, "too many attempts"); return; }
        int okcode = !bad_char && (dn == 6) && (strlen(code) <= 12);
        uint32_t num = (uint32_t)strtoul(digits, NULL, 10);
        if (okcode) okcode = otp_verify(m->totp_secret, num, time(NULL), 1, &m->otp_last_counter);
        if (!okcode) {
            m->login_fails++;
            pthread_mutex_unlock(&m->mu);
            json_free(b);
            send_err(c, 401, "invalid code");
            return;
        }
        char token[65];
        if (otp_random_hex(token, 32) != 0) { pthread_mutex_unlock(&m->mu); json_free(b); send_err(c, 500, "rng failed"); return; }
        session_add_locked(m, token);
        pthread_mutex_unlock(&m->mu);
        json_free(b);
        char cookie[256];
        snprintf(cookie, sizeof(cookie), "relay_sess=%s; Path=%s/; HttpOnly; SameSite=Lax; Max-Age=1209600%s",
                 token, m->base_path, m->cfg.cookie_secure ? "; Secure" : "");
        send_auth_cookie(m, c, 200, cookie);
        return;
    }
    if (!strcmp(action, "logout") && !strcmp(r->method, "POST")) {
        char tok[128];
        if (cookie_token(r, tok, sizeof(tok))) {
            pthread_mutex_lock(&m->mu);
            session_remove_locked(m, tok);
            pthread_mutex_unlock(&m->mu);
        }
        char cookie[256];
        snprintf(cookie, sizeof(cookie), "relay_sess=; Path=%s/; HttpOnly; SameSite=Lax; Max-Age=0%s",
                 m->base_path, m->cfg.cookie_secure ? "; Secure" : "");
        send_auth_cookie(m, c, 200, cookie);
        return;
    }
    if (!strcmp(action, "status") || !strcmp(action, "login") || !strcmp(action, "logout")) {
        send_err_allow(c, 405, !strcmp(action, "status") ? "GET" : "POST", "method not allowed");
        return;
    }
    send_err(c, 404, "not found");
}

/* ---------------- router ---------------- */
static int path_strip_base(const char *path, const char *base, const char **rest) {
    size_t bl = strlen(base);
    if (bl == 0) { *rest = path; return 1; }
    if (strncmp(path, base, bl) != 0) return 0;
    if (path[bl] != 0 && path[bl] != '/') return 0;
    *rest = path + bl;
    return 1;
}

static int parse_node_cn(const char *cn, int *out_id) {
    if (!cn || strncmp(cn, "node-", 5) != 0) return 0;
    const char *p = cn + 5;
    if (*p < '1' || *p > '9') return 0;
    long v = 0;
    for (; *p; p++) {
        if (*p < '0' || *p > '9') return 0;
        v = v * 10 + (*p - '0');
        if (v > 1000000) return 0;
    }
    *out_id = (int)v;
    return 1;
}
static int parse_pos_id(const char *start, const char *end, long long *out_id) {
    if (!start || !end || start >= end) return 0;
    long long v = 0;
    for (const char *p = start; p < end; p++) {
        if (*p < '0' || *p > '9') return 0;
        if (v > (9223372036854775807LL - (*p - '0')) / 10) return 0;
        v = v * 10 + (*p - '0');
    }
    if (v <= 0) return 0;
    *out_id = v;
    return 1;
}

typedef struct { mailbox *m; int fd; int is_api; } conn_arg;

static int valid_doc_path(const char *p) {
    size_t n = strlen(p);
    if (n < 4 || n > 256) return 0;
    if (p[0] == '/' || strstr(p, "..") != NULL) return 0;
    if (strcmp(p + n - 3, ".md") != 0) return 0;
    for (size_t i = 0; i < n; i++) {
        unsigned char ch = (unsigned char)p[i];
        if (!(isalnum(ch) || ch == '.' || ch == '_' || ch == '-' || ch == '/')) return 0;
    }
    return 1;
}

static int valid_doc_agent(const char *s) {
    size_t n = strlen(s);
    if (n > 32) return 0;
    for (size_t i = 0; i < n; i++) {
        unsigned char ch = (unsigned char)s[i];
        if (!(isalnum(ch) || ch == '_' || ch == '-')) return 0;
    }
    return 1;
}

static int valid_doc_root(const char *s) {
    size_t n = strlen(s);
    if (n > 12) return 0;
    for (size_t i = 0; i < n; i++) {
        if (!isdigit((unsigned char)s[i])) return 0;
    }
    return 1;
}

static void handle_doc(hconn *c, const hreq *r) {
    if (strcmp(r->method, "GET") != 0) {
        send_err_allow(c, 405, "GET", "method not allowed");
        return;
    }
    char raw_path[512] = {0}, path[512] = {0};
    char raw_agent[64] = {0}, agent[64] = {0};
    char raw_root[32] = {0}, root_id[32] = {0};
    if (!query_param(r->query, "path", raw_path, sizeof(raw_path))) {
        send_err(c, 400, "path required");
        return;
    }
    url_decode(raw_path, path, sizeof(path));
    if (query_param(r->query, "agent", raw_agent, sizeof(raw_agent)))
        url_decode(raw_agent, agent, sizeof(agent));
    if (query_param(r->query, "root", raw_root, sizeof(raw_root)))
        url_decode(raw_root, root_id, sizeof(root_id));
    if (!valid_doc_path(path) || !valid_doc_agent(agent) || !valid_doc_root(root_id)) {
        send_err(c, 400, "invalid doc query");
        return;
    }
    const char *helper = "/opt/relay/bin/fetch-doc";
    if (access(helper, X_OK) != 0) {
        send_err(c, 503, "doc fetcher unavailable");
        return;
    }
    int pfd[2];
    if (pipe(pfd) != 0) { send_err(c, 500, "pipe failed"); return; }
    pid_t pid = fork();
    if (pid < 0) {
        close(pfd[0]); close(pfd[1]);
        send_err(c, 500, "fork failed");
        return;
    }
    if (pid == 0) {
        close(pfd[0]);
        dup2(pfd[1], STDOUT_FILENO);
        int devnull = open("/dev/null", O_WRONLY);
        if (devnull >= 0) { dup2(devnull, STDERR_FILENO); close(devnull); }
        close(pfd[1]);
        char *argv[] = { (char *)helper, path, agent, root_id, NULL };
        execv(helper, argv);
        _exit(127);
    }
    close(pfd[1]);
    sb out; sb_init(&out);
    char buf[8192];
    ssize_t nr;
    while ((nr = read(pfd[0], buf, sizeof(buf))) > 0) {
        if (out.len + (size_t)nr > MAX_BODY_BYTES) break;
        sb_putn(&out, buf, (size_t)nr);
    }
    close(pfd[0]);
    int status = 0;
    waitpid(pid, &status, 0);
    int code = WIFEXITED(status) ? WEXITSTATUS(status) : 1;
    if (code == 0 && out.len > 0 && out.s[0] == '{') {
        send_json(c, 200, out.s);
    } else if (code == 44) {
        send_err(c, 404, "document not found");
    } else if (code == 22) {
        send_err(c, 400, "invalid doc path");
    } else {
        send_err(c, 502, "failed to fetch document");
    }
    sb_free(&out);
}

static void route_conn(mailbox *m, hconn *c, hreq *r, int is_api, const char *peer_cn) {
    const char *rest_raw = NULL;
    if (!path_strip_base(r->path, m->base_path, &rest_raw)) { send_err(c, 404, "not found"); return; }
    /* When mounted under a non-empty base_path (e.g. /team), canonicalize the
     * bare mount path to /team/ so relative assets (style.css, app.js, lib/)
     * resolve inside the mount instead of the site root. */
    if (!is_api && m->base_path[0] && !*rest_raw) {
        if (!strcmp(r->method, "GET")) {
            sb loc; sb_init(&loc);
            sb_printf(&loc, "Location: %s/", m->base_path);
            if (r->query[0]) sb_printf(&loc, "?%s", r->query);
            sb_puts(&loc, "\r\n");
            send_full(c, 301, "text/plain; charset=utf-8", loc.s, "", 0);
            sb_free(&loc);
            return;
        }
        send_err_allow(c, 405, "GET", "method not allowed"); return;
    }
    if (!*rest_raw) rest_raw = "/";
    if (!strcmp(rest_raw, "/healthz")) {
        if (!strcmp(r->method, "GET")) { handle_health(m, c); return; }
        send_err_allow(c, 405, "GET", "method not allowed"); return;
    }

    hctx x;
    memset(&x, 0, sizeof(x));
    x.m = m; x.c = c; x.r = r;

    if (!is_api) {
        /* web listener: static UI + auth + /api/... session auth */
        if (!strcmp(rest_raw, "/") || !strcmp(rest_raw, "/ui") || !strcmp(rest_raw, "/index.html")) {
            if (!strcmp(r->method, "GET")) { serve_static(m, c, rest_raw); return; }
            send_err_allow(c, 405, "GET", "method not allowed"); return;
        }
        if (!strncmp(rest_raw, "/api/auth/", 10)) { handle_auth(m, c, r, rest_raw + 10); return; }
        if (strncmp(rest_raw, "/api/", 5) != 0) {
            if (!strcmp(r->method, "GET")) { serve_static(m, c, rest_raw); return; }
            send_err_allow(c, 405, "GET", "method not allowed"); return;
        }
        char tok[128]; int authed = 0;
        if (cookie_token(r, tok, sizeof(tok))) {
            pthread_mutex_lock(&m->mu);
            authed = session_valid_locked(m, tok);
            pthread_mutex_unlock(&m->mu);
        }
        if (!authed) { send_err(c, 401, "unauthorized"); return; }
        if (!strcmp(rest_raw, "/api/doc")) { handle_doc(c, r); return; }
        char norm[2048];
        snprintf(norm, sizeof(norm), "/v1/%s", rest_raw + 5);
        if (!strcmp(norm, "/v1/")) { send_err(c, 404, "not found"); return; }
        int wait_s = 0; char wb[32];
        if (query_param(r->query, "wait", wb, sizeof(wb))) wait_s = atoi(wb);
        int timeout_ms = (wait_s + 20) * 1000;
        if (timeout_ms < 20000) timeout_ms = 20000;
        if (forward_to_leader(m, c, r, norm, "lead", 1, timeout_ms)) return;
        if (!raft_rt_is_leader(m->rt)) { send_err(c, 503, "no leader"); return; }
        x.is_api = 0; x.is_admin = 1;
        snprintf(x.principal, sizeof(x.principal), "lead");
        snprintf(x.rest, sizeof(x.rest), "%s", norm);
    } else {
        /* API listener (mTLS): CN = node-<id> (known peer) with X-Relay-Principal = forwarded request */
        char principal[128] = {0};
        int is_admin = 0, is_node = 0;
        int nid = 0;
        if (parse_node_cn(peer_cn, &nid) && nid != m->node_id && raft_rt_has_node(m->rt, nid)) {
            is_node = 1;
        }
        if (is_node && r->x_principal[0]) {
            snprintf(principal, sizeof(principal), "%s", r->x_principal);
            is_admin = !strcmp(r->x_admin, "1");
        } else {
            snprintf(principal, sizeof(principal), "%s", peer_cn);
            is_admin = 0;
        }
        if (!principal[0]) { send_err(c, 401, "client certificate required"); return; }
        if (strncmp(rest_raw, "/v1/", 4) != 0) { send_err(c, 404, "not found"); return; }
        int wait_s = 0; char wb[32];
        if (query_param(r->query, "wait", wb, sizeof(wb))) wait_s = atoi(wb);
        int timeout_ms = (wait_s + 20) * 1000;
        if (timeout_ms < 20000) timeout_ms = 20000;
        if (forward_to_leader(m, c, r, rest_raw, principal, is_admin, timeout_ms)) return;
        if (!raft_rt_is_leader(m->rt)) { send_err(c, 503, "no leader"); return; }
        x.is_api = 1; x.is_admin = is_admin;
        snprintf(x.principal, sizeof(x.principal), "%s", principal);
        snprintf(x.rest, sizeof(x.rest), "%s", rest_raw);
    }

    const char *rest = x.rest;
    const char *method = r->method;
    if (!strcmp(rest, "/v1/pulse")) {
        if (!strcmp(method, "GET")) { handle_pulse(&x); return; }
        send_err_allow(c, 405, "GET", "method not allowed"); return;
    }
    if (!strcmp(rest, "/v1/state")) {
        if (!strcmp(method, "GET")) { handle_state(&x); return; }
        send_err_allow(c, 405, "GET", "method not allowed"); return;
    }
    if (!strcmp(rest, "/v1/metrics")) {
        if (!strcmp(method, "GET")) { handle_metrics(&x); return; }
        send_err_allow(c, 405, "GET", "method not allowed"); return;
    }
    if (!strcmp(rest, "/v1/fe-metrics")) {
        if (!strcmp(method, "POST")) {
            jval *b = json_parse(r->body ? r->body : "");
            if (!b) { send_err(c, 400, "bad json"); return; }
            handle_fe_metrics(&x, b); json_free(b); return;
        }
        send_err_allow(c, 405, "POST", "method not allowed"); return;
    }
    if (!strcmp(rest, "/v1/events")) {
        if (!strcmp(method, "GET")) { handle_events(&x); return; }
        send_err_allow(c, 405, "GET", "method not allowed"); return;
    }
    if (!strcmp(rest, "/v1/events/ack")) {
        if (!strcmp(method, "POST")) {
            jval *b = json_parse(r->body ? r->body : "");
            if (!b) { send_err(c, 400, "bad json"); return; }
            handle_events_ack(&x, b); json_free(b); return;
        }
        send_err_allow(c, 405, "POST", "method not allowed"); return;
    }
    if (!strcmp(rest, "/v1/agents")) {
        if (!strcmp(method, "GET")) { handle_agents(&x); return; }
        if (!strcmp(method, "POST")) {
            jval *b = json_parse(r->body ? r->body : "");
            if (!b) { send_err(c, 400, "bad json"); return; }
            handle_register(&x, b); json_free(b); return;
        }
        send_err_allow(c, 405, "GET, POST", "method not allowed"); return;
    }
    if (!strcmp(rest, "/v1/groups")) {
        if (!strcmp(method, "GET")) { handle_groups(&x); return; }
        if (!strcmp(method, "POST")) {
            jval *b = json_parse(r->body ? r->body : "");
            if (!b) { send_err(c, 400, "bad json"); return; }
            handle_group(&x, b); json_free(b); return;
        }
        send_err_allow(c, 405, "GET, POST", "method not allowed"); return;
    }
    if (!strcmp(rest, "/v1/log")) {
        if (!strcmp(method, "GET")) { handle_log(&x); return; }
        send_err_allow(c, 405, "GET", "method not allowed"); return;
    }
    if (!strcmp(rest, "/v1/evidence")) {
        if (!strcmp(method, "POST")) {
            jval *b = json_parse(r->body ? r->body : "");
            if (!b) { send_err(c, 400, "bad json"); return; }
            handle_evidence_post(&x, b); json_free(b); return;
        }
        send_err_allow(c, 405, "POST", "method not allowed"); return;
    }
    if (!strncmp(rest, "/v1/evidence/", 13)) {
        const char *p = rest + 13;
        const char *slash = strchr(p, '/');
        if (slash) {
            if (!strcmp(slash, "/revoke")) {
                if (!strcmp(method, "POST")) {
                    size_t n = (size_t)(slash - p);
                    if (n != 64) { send_err(c, 400, "invalid digest (64 lowercase hex)"); return; }
                    char dg[65];
                    memcpy(dg, p, n); dg[n] = 0;
                    handle_evidence_revoke(&x, dg);
                    return;
                }
                send_err_allow(c, 405, "POST", "method not allowed"); return;
            }
            send_err(c, 404, "not found"); return;
        }
        if (!strcmp(method, "GET")) { handle_evidence_get(&x, p); return; }
        send_err_allow(c, 405, "GET", "method not allowed"); return;
    }
    if (!strcmp(rest, "/v1/messages")) {
        if (!strcmp(method, "POST")) {
            jval *b = json_parse(r->body ? r->body : "");
            if (!b) { send_err(c, 400, "bad json"); return; }
            handle_send(&x, b); json_free(b); return;
        }
        send_err_allow(c, 405, "POST", "method not allowed"); return;
    }
    if (!strncmp(rest, "/v1/agents/", 11)) {
        const char *p = rest + 11;
        const char *slash = strchr(p, '/');
        if (slash) {
            char name[128]; size_t n = (size_t)(slash - p);
            if (n >= sizeof(name)) n = sizeof(name) - 1;
            memcpy(name, p, n); name[n] = 0;
            url_decode(name, name, sizeof(name));
            if (!strcmp(slash, "/poll")) {
                if (!strcmp(method, "GET")) { handle_poll(&x, name); return; }
                send_err_allow(c, 405, "GET", "method not allowed"); return;
            }
            if (!strcmp(slash, "/claim") || !strcmp(slash, "/finish") || !strcmp(slash, "/release")) {
                if (!strcmp(method, "POST")) {
                    jval *b = json_parse(r->body ? r->body : "");
                    if (!b) { send_err(c, 400, "bad json"); return; }
                    if (!strcmp(slash, "/claim")) handle_claim(&x, name, b);
                    else if (!strcmp(slash, "/finish")) handle_finish(&x, name, b);
                    else handle_release(&x, name, b);
                    json_free(b); return;
                }
                send_err_allow(c, 405, "POST", "method not allowed"); return;
            }
            if (!strcmp(slash, "/close")) {
                if (!strcmp(method, "POST")) { handle_close(&x, name); return; }
                send_err_allow(c, 405, "POST", "method not allowed"); return;
            }
        }
    }
    if (!strncmp(rest, "/v1/messages/", 13)) {
        const char *p = rest + 13;
        const char *slash = strchr(p, '/');
        if (!slash && !strcmp(method, "GET")) {
            long long id = 0;
            if (!parse_pos_id(p, p + strlen(p), &id)) { send_err(c, 400, "invalid message id"); return; }
            handle_message_thread(&x, id);
            return;
        }
        if (slash && !strcmp(slash, "/abandon")) {
            if (!strcmp(method, "POST")) {
                long long id = 0;
                if (!parse_pos_id(p, slash, &id)) { send_err(c, 400, "invalid message id"); return; }
                handle_abandon(&x, id);
                return;
            }
            send_err_allow(c, 405, "POST", "method not allowed"); return;
        }
    }
    send_err(c, 404, "not found");
}

static void *conn_thread(void *varg) {
    conn_arg *a = varg;
    mailbox *m = a->m; int fd = a->fd; int is_api = a->is_api; free(a);
    int one = 1; setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
    hconn c = { .fd = fd, .tls = NULL };
    char cn[128] = {0};
    if (is_api) {
        sock_set_timeout(fd, 5000);
        c.tls = tls_accept(m->api_srv_ctx, fd, cn, sizeof(cn), 5000);
        if (!c.tls) { close(fd); goto out; }
        tls_set_timeout(c.tls, 120000);
    } else {
        sock_set_timeout(fd, 30000);
    }
    pthread_mutex_lock(&m->mu);
    m->active_conns++;
    pthread_mutex_unlock(&m->mu);
    {
        hreq r;
        int rc = read_hreq(&c, &r);
        if (rc == 0) route_conn(m, &c, &r, is_api, cn);
        else if (rc == -2) send_err(&c, 400, "bad request");
        else if (rc == -3) send_err(&c, 413, "body too large");
        free(r.body);
    }
    if (c.tls) tls_close(c.tls); else close(fd);
    pthread_mutex_lock(&m->mu);
    m->active_conns--;
    pthread_cond_broadcast(&m->cv);
    pthread_mutex_unlock(&m->mu);
    return NULL;
out:
    return NULL;
}

typedef struct { mailbox *m; int is_api; } listener_arg;
static void *accept_thread(void *varg) {
    listener_arg *a = varg;
    mailbox *m = a->m; int is_api = a->is_api; free(a);
    int lfd = is_api ? m->api_fd : m->web_fd;
    for (;;) {
        int fd = accept(lfd, NULL, NULL);
        if (fd < 0) { if (errno == EINTR) continue; break; }
        conn_arg *ca = xmalloc(sizeof(*ca));
        ca->m = m; ca->fd = fd; ca->is_api = is_api;
        pthread_t t;
        if (pthread_create(&t, NULL, conn_thread, ca) != 0) { close(fd); free(ca); }
        else pthread_detach(t);
    }
    return NULL;
}

static int bind_listener(const char *addr) {
    const char *c = strrchr(addr, ':');
    if (!c) return -1;
    int port = atoi(c + 1);
    int s = socket(AF_INET, SOCK_STREAM, 0);
    if (s < 0) return -1;
    int one = 1; setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));
    struct sockaddr_in a; memset(&a, 0, sizeof(a));
    a.sin_family = AF_INET; a.sin_port = htons((uint16_t)port);
    char host[128]; size_t n = (size_t)(c - addr);
    if (n >= sizeof(host)) { close(s); return -1; }
    memcpy(host, addr, n); host[n] = 0;
    if (inet_pton(AF_INET, host, &a.sin_addr) != 1) a.sin_addr.s_addr = htonl(INADDR_ANY);
    if (bind(s, (struct sockaddr *)&a, sizeof(a)) != 0) { close(s); return -1; }
    if (listen(s, 128) != 0) { close(s); return -1; }
    return s;
}

/* ---------------- public API ---------------- */
mailbox *mailbox_new(const mailbox_config *cfg) {
    mailbox *m = xcalloc(1, sizeof(*m));
    pthread_mutex_init(&m->mu, NULL);
    pthread_mutex_init(&m->evidence_mu, NULL);
    pthread_cond_init(&m->cv, NULL);
    m->cfg = *cfg;
    m->node_id = cfg->node_id;
    m->base_path = xstrdup(cfg->base_path && *cfg->base_path ? cfg->base_path : "/team");
    size_t n = strlen(m->base_path);
    while (n > 1 && m->base_path[n - 1] == '/') m->base_path[--n] = 0;
    m->web_fd = m->api_fd = -1;
    m->started_ms = now_mono_ms();
    sessions_load(m);
    totp_load(m);
    return m;
}
void mailbox_free(mailbox *m) {
    if (!m) return;
    clear_state(m);
    session_t *s = m->sessions;
    while (s) { session_t *nx = s->next; free(s); s = nx; }
    for (int i = 0; i < 128; i++) (void)i;
    if (m->active_conns == 0 && m->api_srv_ctx) tls_ctx_free(m->api_srv_ctx);
    free(m->base_path);
    pthread_mutex_destroy(&m->evidence_mu);
    pthread_mutex_destroy(&m->mu);
    pthread_cond_destroy(&m->cv);
    free(m);
}
void mailbox_set_raft(mailbox *m, raft_runtime *rt) { m->rt = rt; }

/* Background review SLA policy: the leader scans queued/running `review`
 * messages and proposes a `review_escalate` record once a request has been
 * waiting longer than REVIEW_SLA_MS. All state changes still flow through
 * Raft; this thread only observes and proposes, so followers never escalate
 * on their own. */
static void *review_sla_thread(void *arg) {
    mailbox *m = arg;
    for (;;) {
        for (int i = 0; i < REVIEW_SLA_SCAN_MS / 200; i++) {
            struct timespec req = { .tv_sec = 0, .tv_nsec = 200L * 1000L * 1000L };
            nanosleep(&req, NULL);
            pthread_mutex_lock(&m->mu);
            int stop = m->stop;
            pthread_mutex_unlock(&m->mu);
            if (stop) return NULL;
        }
        if (!m->rt || !raft_rt_is_leader(m->rt)) continue;
        long long now_wall = wall_ms();
        long long candidates[64];
        int nc = 0;
        pthread_mutex_lock(&m->mu);
        for (int i = 0; i < m->n_msgs && nc < 64; i++) {
            message_t *msg = m->msgs[i];
            if (strcmp(msg->kind, "review")) continue;
            if (!msg->state || (strcmp(msg->state, "queued") && strcmp(msg->state, "running"))) continue;
            if (msg->ts <= 0 || now_wall - msg->ts < REVIEW_SLA_MS) continue;
            if (review_escalated_locked(m, msg->id)) continue;
            candidates[nc++] = msg->id;
        }
        pthread_mutex_unlock(&m->mu);
        for (int i = 0; i < nc; i++) {
            char cmd[160];
            snprintf(cmd, sizeof(cmd), "{\"op\":\"review_escalate\",\"id\":%lld,\"ts\":%lld}",
                     candidates[i], wall_ms());
            (void)raft_rt_propose(m->rt, cmd, strlen(cmd), 3000);
        }
    }
}

int mailbox_start(mailbox *m) {
    if (!m) return -1;
    m->api_srv_ctx = tls_ctx_server(m->cfg.tls_ca, m->cfg.api_cert, m->cfg.api_key);
    if (!m->api_srv_ctx) { logmsg("api tls context failed"); return -1; }
    m->web_fd = bind_listener(m->cfg.web_bind ? m->cfg.web_bind : "127.0.0.1:8790");
    if (m->web_fd < 0) { logmsg("web bind failed"); return -1; }
    m->api_fd = bind_listener(m->cfg.api_bind ? m->cfg.api_bind : "0.0.0.0:8791");
    if (m->api_fd < 0) { logmsg("api bind failed"); return -1; }
    signal(SIGPIPE, SIG_IGN);
    listener_arg *wa = xmalloc(sizeof(*wa)); wa->m = m; wa->is_api = 0;
    listener_arg *aa = xmalloc(sizeof(*aa)); aa->m = m; aa->is_api = 1;
    if (pthread_create(&m->web_tid, NULL, accept_thread, wa) != 0) { logmsg("web thread failed"); return -1; }
    if (pthread_create(&m->api_tid, NULL, accept_thread, aa) != 0) { logmsg("api thread failed"); return -1; }
    if (pthread_create(&m->sla_tid, NULL, review_sla_thread, m) != 0) { logmsg("review sla thread failed"); return -1; }
    m->sla_started = 1;
    m->started = 1;
    return 0;
}
void mailbox_stop(mailbox *m) {
    if (!m || !m->started) return;
    pthread_mutex_lock(&m->mu);
    m->stop = 1;
    pthread_cond_broadcast(&m->cv);
    pthread_mutex_unlock(&m->mu);
    if (m->web_fd >= 0) shutdown(m->web_fd, SHUT_RDWR);
    if (m->api_fd >= 0) shutdown(m->api_fd, SHUT_RDWR);
    pthread_join(m->web_tid, NULL);
    pthread_join(m->api_tid, NULL);
    if (m->sla_started) { pthread_join(m->sla_tid, NULL); m->sla_started = 0; }
    pthread_mutex_lock(&m->mu);
    long long deadline = now_ms() + 1500;
    while (m->active_conns > 0 && now_ms() < deadline) {
        struct timespec ts; clock_gettime(CLOCK_REALTIME, &ts); ts.tv_nsec += 50 * 1000000L;
        if (ts.tv_nsec >= 1000000000L) { ts.tv_sec++; ts.tv_nsec -= 1000000000L; }
        pthread_cond_timedwait(&m->cv, &m->mu, &ts);
    }
    pthread_mutex_unlock(&m->mu);
    if (m->web_fd >= 0) { close(m->web_fd); m->web_fd = -1; }
    if (m->api_fd >= 0) { close(m->api_fd); m->api_fd = -1; }
    m->started = 0;
}
