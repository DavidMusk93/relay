/* mbox: mailbox model + embedded HTTP server. */
#define _GNU_SOURCE
#include "mbox.h"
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
#include <netinet/in.h>
#include <arpa/inet.h>

#define MAX_BODY (4u * 1024 * 1024)

typedef struct { char **v; int n; } strlist;

typedef struct {
    char *name;
    strlist caps, groups, topics;
    long long *q;
    int qn, qcap;
    long long reg_idx;
} agent_t;

typedef struct {
    char *name;
    strlist members;
    long long idx;
} group_t;

typedef struct {
    long long id;
    char *from;
    strlist to, recipients;
    char *kind;
    char *body;
    long long ts;
    long long reply_to;
} message_t;

struct mbox {
    pthread_mutex_t mu;
    pthread_cond_t cv;
    oar *raft;
    int node_id;
    agent_t *agents; int n_agents;
    group_t *groups; int n_groups;
    message_t **msgs; int n_msgs, cap_msgs;
    char *auth_token;
    char *web_root;
    char *base_path;
    int http_fd;
    pthread_t http_tid;
    int stop;
    int active_conns;
    int started;
};

/* ---------- small helpers ---------- */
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
static void sl_set_from_jval(strlist *l, const jval *v) {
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
    for (int i = 0; i < l->n; i++) {
        if (i) sb_putc(b, ',');
        sb_json_str(b, l->v[i], strlen(l->v[i]));
    }
    sb_putc(b, ']');
}

/* ---------- state lookup / mutation (mu held) ---------- */
static agent_t *find_agent(mbox *m, const char *name) {
    for (int i = 0; i < m->n_agents; i++) if (!strcmp(m->agents[i].name, name)) return &m->agents[i];
    return NULL;
}
static agent_t *ensure_agent(mbox *m, const char *name) {
    agent_t *a = find_agent(m, name);
    if (a) return a;
    m->agents = xrealloc(m->agents, sizeof(agent_t) * (size_t)(m->n_agents + 1));
    a = &m->agents[m->n_agents++];
    memset(a, 0, sizeof(*a));
    a->name = xstrdup(name);
    return a;
}
static group_t *find_group(mbox *m, const char *name) {
    for (int i = 0; i < m->n_groups; i++) if (!strcmp(m->groups[i].name, name)) return &m->groups[i];
    return NULL;
}
static group_t *ensure_group(mbox *m, const char *name) {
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
    for (int i = 0; i < a->qn; i++) {
        if (a->q[i] != id) a->q[j++] = a->q[i];
    }
    a->qn = j;
}
static message_t *find_msg(mbox *m, long long id) {
    for (int i = m->n_msgs - 1; i >= 0; i--) if (m->msgs[i]->id == id) return m->msgs[i];
    return NULL;
}
static void add_recipient(strlist *rec, const char *name) {
    if (!name || !*name) return;
    if (!sl_has(rec, name)) sl_push(rec, name);
}

/* ---------- apply (called under raft mu; we take mbox mu) ---------- */
static void mbox_apply_locked(mbox *m, long long index, const char *data, int len) {
    (void)len;
    jval *cmd = json_parse(data);
    if (!cmd) return;
    const char *op = j_str(j_get(cmd, "op"), "");
    if (!strcmp(op, "agent")) {
        const char *name = j_str(j_get(cmd, "name"), "");
        if (*name) {
            agent_t *a = ensure_agent(m, name);
            sl_set_from_jval(&a->caps, j_get(cmd, "caps"));
            sl_set_from_jval(&a->groups, j_get(cmd, "groups"));
            sl_set_from_jval(&a->topics, j_get(cmd, "topics"));
            a->reg_idx = index;
        }
    } else if (!strcmp(op, "group")) {
        const char *name = j_str(j_get(cmd, "name"), "");
        if (*name) {
            group_t *g = ensure_group(m, name);
            sl_set_from_jval(&g->members, j_get(cmd, "members"));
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
        sl_set_from_jval(&msg->to, j_get(cmd, "to"));
        for (int i = 0; i < msg->to.n; i++) {
            const char *t = msg->to.v[i];
            if (t[0] == '#') {
                group_t *g = find_group(m, t + 1);
                if (g) {
                    for (int k = 0; k < g->members.n; k++)
                        if (strcmp(g->members.v[k], from) != 0) add_recipient(&msg->recipients, g->members.v[k]);
                } else {
                    /* group not declared yet: fall back to self-registered group members */
                    for (int ai = 0; ai < m->n_agents; ai++) {
                        agent_t *a = &m->agents[ai];
                        if (strcmp(a->name, from) != 0 && sl_has(&a->groups, t + 1)) add_recipient(&msg->recipients, a->name);
                    }
                }
            } else if (!strncmp(t, "topic:", 6)) {
                const char *topic = t + 6;
                for (int ai = 0; ai < m->n_agents; ai++) {
                    agent_t *a = &m->agents[ai];
                    if (strcmp(a->name, from) != 0 && sl_has(&a->topics, topic)) add_recipient(&msg->recipients, a->name);
                }
            } else if (!strcmp(t, "*") || !strcmp(t, "all")) {
                for (int ai = 0; ai < m->n_agents; ai++)
                    if (strcmp(m->agents[ai].name, from) != 0) add_recipient(&msg->recipients, m->agents[ai].name);
            } else {
                const char *name = t[0] == '@' ? t + 1 : t;
                add_recipient(&msg->recipients, name);
            }
        }
        if (m->n_msgs == m->cap_msgs) {
            m->cap_msgs = m->cap_msgs ? m->cap_msgs * 2 : 64;
            m->msgs = xrealloc(m->msgs, sizeof(message_t *) * (size_t)m->cap_msgs);
        }
        m->msgs[m->n_msgs++] = msg;
        for (int i = 0; i < msg->recipients.n; i++) {
            agent_t *a = ensure_agent(m, msg->recipients.v[i]);
            agent_queue_push(a, msg->id);
        }
        pthread_cond_broadcast(&m->cv);
    } else if (!strcmp(op, "ack")) {
        const char *name = j_str(j_get(cmd, "agent"), "");
        agent_t *a = find_agent(m, name);
        if (a) {
            const jval *ids = j_get(cmd, "ids");
            for (int i = 0; i < j_len(ids); i++) {
                long long id = j_int(j_at(ids, i), 0);
                if (id > 0) agent_queue_remove(a, id);
            }
        }
    }
    json_free(cmd);
    pthread_cond_broadcast(&m->cv);
}

void mbox_on_apply(void *arg, long long index, long long term, const char *data, int len) {
    (void)term;
    mbox *m = arg;
    pthread_mutex_lock(&m->mu);
    mbox_apply_locked(m, index, data, len);
    pthread_mutex_unlock(&m->mu);
}

/* ---------- JSON builders ---------- */
static void sb_message(sb *b, const message_t *msg) {
    sb_printf(b, "{\"id\":%lld,\"from\":", msg->id);
    sb_json_str(b, msg->from, strlen(msg->from));
    sb_puts(b, ",\"kind\":"); sb_json_str(b, msg->kind, strlen(msg->kind));
    sb_puts(b, ",\"to\":"); sb_strlist(b, &msg->to);
    sb_puts(b, ",\"recipients\":"); sb_strlist(b, &msg->recipients);
    sb_puts(b, ",\"body\":"); sb_json_str(b, msg->body, strlen(msg->body));
    sb_printf(b, ",\"ts\":%lld,\"reply_to\":%lld}", msg->ts, msg->reply_to);
}
static void sb_agent(sb *b, const agent_t *a) {
    sb_puts(b, "{\"name\":"); sb_json_str(b, a->name, strlen(a->name));
    sb_puts(b, ",\"caps\":"); sb_strlist(b, &a->caps);
    sb_puts(b, ",\"groups\":"); sb_strlist(b, &a->groups);
    sb_puts(b, ",\"topics\":"); sb_strlist(b, &a->topics);
    sb_printf(b, ",\"pending\":%d,\"reg_idx\":%lld}", a->qn, a->reg_idx);
}
static void sb_group(sb *b, const group_t *g) {
    sb_puts(b, "{\"name\":"); sb_json_str(b, g->name, strlen(g->name));
    sb_puts(b, ",\"members\":"); sb_strlist(b, &g->members);
    sb_printf(b, ",\"idx\":%lld}", g->idx);
}

/* ---------- HTTP plumbing ---------- */
typedef struct {
    char method[16];
    char target[4096];
    char path[2048];
    char query[1024];
    char *body;
    size_t body_len;
    char content_type[128];
    char auth[256];
    char xtoken[128];
} hreq;

static const char *http_reason(int s) {
    switch (s) {
    case 200: return "OK"; case 204: return "No Content"; case 400: return "Bad Request";
    case 401: return "Unauthorized"; case 404: return "Not Found"; case 405: return "Method Not Allowed";
    case 413: return "Payload Too Large"; case 500: return "Internal Server Error";
    case 502: return "Bad Gateway"; case 503: return "Service Unavailable"; case 307: return "Temporary Redirect";
    default: return "Status";
    }
}
static void http_headers(sb *b, int status, const char *ctype, size_t blen) {
    sb_printf(b, "HTTP/1.1 %d %s\r\n", status, http_reason(status));
    sb_printf(b, "Content-Type: %s\r\n", ctype);
    sb_printf(b, "Content-Length: %zu\r\n", blen);
    sb_puts(b, "Connection: close\r\n");
    sb_puts(b, "Access-Control-Allow-Origin: *\r\n");
    sb_puts(b, "Access-Control-Allow-Headers: Authorization, Content-Type, X-Crew-Token\r\n");
    sb_puts(b, "Access-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\n");
    sb_puts(b, "\r\n");
}
static void send_full(int fd, int status, const char *ctype, const char *body, size_t blen) {
    sb h; sb_init(&h);
    http_headers(&h, status, ctype, blen);
    sock_write_all(fd, h.s, h.len);
    if (blen) sock_write_all(fd, body, blen);
    sb_free(&h);
}
static void send_json(int fd, int status, const char *json) { send_full(fd, status, "application/json; charset=utf-8", json, json ? strlen(json) : 0); }
static void send_err(int fd, int status, const char *msg) {
    sb b; sb_init(&b); sb_puts(&b, "{\"error\":"); sb_json_str(&b, msg, strlen(msg)); sb_puts(&b, "}");
    send_json(fd, status, b.s); sb_free(&b);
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
static int read_http_request(int fd, hreq *r) {
    memset(r, 0, sizeof(*r));
    sb hdr; sb_init(&hdr);
    char buf[8192];
    char *hdrend = NULL;
    while (!(hdrend = strstr(hdr.s ? hdr.s : "", "\r\n\r\n"))) {
        if (hdr.len > 65536) { sb_free(&hdr); return -2; }
        ssize_t n = recv(fd, buf, sizeof(buf), 0);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) { sb_free(&hdr); return -1; }
        sb_putn(&hdr, buf, (size_t)n);
    }
    size_t hdrlen = (size_t)(hdrend - hdr.s) + 4;
    /* request line */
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
        size_t plen = (size_t)(q - r->target);
        if (plen >= sizeof(r->path)) plen = sizeof(r->path) - 1;
        memcpy(r->path, r->target, plen); r->path[plen] = 0;
        snprintf(r->query, sizeof(r->query), "%s", q + 1);
    } else {
        snprintf(r->path, sizeof(r->path), "%s", r->target);
    }
    header_value(hdr.s, "Content-Type", r->content_type, sizeof(r->content_type));
    header_value(hdr.s, "Authorization", r->auth, sizeof(r->auth));
    header_value(hdr.s, "X-Crew-Token", r->xtoken, sizeof(r->xtoken));
    char clbuf[64] = {0};
    header_value(hdr.s, "Content-Length", clbuf, sizeof(clbuf));
    size_t clen = clbuf[0] ? (size_t)strtoull(clbuf, NULL, 10) : 0;
    if (clen > MAX_BODY) { sb_free(&hdr); return -3; }
    r->body = xmalloc(clen + 1);
    size_t have = hdr.len - hdrlen;
    if (have > clen) have = clen;
    memcpy(r->body, hdr.s + hdrlen, have);
    sb_free(&hdr);
    while (have < clen) {
        ssize_t n = recv(fd, r->body + have, clen - have, 0);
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

/* ---------- propose helper ---------- */
static int propose_local(mbox *m, sb *cmd, long long *idx_out) {
    for (int attempt = 0; attempt < 3; attempt++) {
        long long rc = oar_propose(m->raft, cmd->s, (int)cmd->len, 5000);
        if (rc > 0) { if (idx_out) *idx_out = rc; return 0; }
        if (rc == -1 || rc == -3) {
            if (!oar_wait_leader(m->raft, 800)) return rc;
            if (oar_is_leader(m->raft)) continue;
            return -1;
        }
        return (int)rc;
    }
    return -4;
}

/* ---------- request handlers ---------- */
static void handle_register(mbox *m, int fd, const jval *b) {
    const char *name = j_str(j_get(b, "name"), "");
    if (!*name) { send_err(fd, 400, "name required"); return; }
    sb cmd; sb_init(&cmd);
    sb_puts(&cmd, "{\"op\":\"agent\",\"name\":"); sb_json_str(&cmd, name, strlen(name));
    sb_puts(&cmd, ",\"caps\":"); strlist tmp = {0}; sl_set_from_jval(&tmp, j_get(b, "caps")); sb_strlist(&cmd, &tmp); sl_free(&tmp);
    sb_puts(&cmd, ",\"groups\":"); sl_set_from_jval(&tmp, j_get(b, "groups")); sb_strlist(&cmd, &tmp); sl_free(&tmp);
    sb_puts(&cmd, ",\"topics\":"); sl_set_from_jval(&tmp, j_get(b, "topics")); sb_strlist(&cmd, &tmp); sl_free(&tmp);
    sb_putc(&cmd, '}');
    long long idx = 0;
    int rc = propose_local(m, &cmd, &idx);
    if (rc == 0) {
        sb out; sb_init(&out);
        sb_puts(&out, "{\"ok\":true,\"name\":"); sb_json_str(&out, name, strlen(name));
        sb_printf(&out, ",\"index\":%lld}", idx);
        send_json(fd, 200, out.s); sb_free(&out);
    } else if (rc == -1) send_err(fd, 503, "not leader");
    else send_err(fd, 500, "propose failed");
    sb_free(&cmd);
}
static void handle_group(mbox *m, int fd, const jval *b) {
    const char *name = j_str(j_get(b, "name"), "");
    if (!*name) { send_err(fd, 400, "name required"); return; }
    sb cmd; sb_init(&cmd);
    sb_puts(&cmd, "{\"op\":\"group\",\"name\":"); sb_json_str(&cmd, name, strlen(name));
    sb_puts(&cmd, ",\"members\":"); strlist tmp = {0}; sl_set_from_jval(&tmp, j_get(b, "members")); sb_strlist(&cmd, &tmp); sl_free(&tmp);
    sb_putc(&cmd, '}');
    long long idx = 0;
    int rc = propose_local(m, &cmd, &idx);
    if (rc == 0) {
        sb out; sb_init(&out);
        sb_puts(&out, "{\"ok\":true,\"name\":"); sb_json_str(&out, name, strlen(name));
        sb_printf(&out, ",\"index\":%lld}", idx);
        send_json(fd, 200, out.s); sb_free(&out);
    } else if (rc == -1) send_err(fd, 503, "not leader");
    else send_err(fd, 500, "propose failed");
    sb_free(&cmd);
}
static void handle_send(mbox *m, int fd, const jval *b) {
    const char *from = j_str(j_get(b, "from"), "");
    const char *body = j_str(j_get(b, "body"), "");
    const char *kind = j_str(j_get(b, "kind"), "msg");
    long long reply_to = j_int(j_get(b, "reply_to"), 0);
    if (!*from) { send_err(fd, 400, "from required"); return; }
    if (!*body) { send_err(fd, 400, "body required"); return; }
    strlist to = {0}; sl_set_from_jval(&to, j_get(b, "to"));
    if (to.n == 0) { sl_free(&to); send_err(fd, 400, "to required"); return; }
    sb cmd; sb_init(&cmd);
    sb_puts(&cmd, "{\"op\":\"send\",\"from\":"); sb_json_str(&cmd, from, strlen(from));
    sb_puts(&cmd, ",\"to\":"); sb_strlist(&cmd, &to);
    sb_puts(&cmd, ",\"kind\":"); sb_json_str(&cmd, kind, strlen(kind));
    sb_puts(&cmd, ",\"body\":"); sb_json_str(&cmd, body, strlen(body));
    sb_printf(&cmd, ",\"ts\":%lld,\"reply_to\":%lld}", now_wall_ms(), reply_to);
    sl_free(&to);
    long long idx = 0;
    int rc = propose_local(m, &cmd, &idx);
    if (rc == 0) {
        sb out; sb_init(&out); sb_printf(&out, "{\"ok\":true,\"id\":%lld}", idx);
        send_json(fd, 200, out.s); sb_free(&out);
    } else if (rc == -1) send_err(fd, 503, "not leader");
    else send_err(fd, 500, "propose failed");
    sb_free(&cmd);
}
static void handle_ack(mbox *m, int fd, const char *agent_name, const jval *ids) {
    if (!*agent_name || !ids || j_type(ids) != J_ARR) { send_err(fd, 400, "agent and ids required"); return; }
    sb cmd; sb_init(&cmd);
    sb_puts(&cmd, "{\"op\":\"ack\",\"agent\":"); sb_json_str(&cmd, agent_name, strlen(agent_name));
    sb_puts(&cmd, ",\"ids\":[");
    for (int i = 0; i < j_len(ids); i++) {
        if (i) sb_putc(&cmd, ',');
        sb_printf(&cmd, "%lld", j_int(j_at(ids, i), 0));
    }
    sb_puts(&cmd, "]}");
    long long idx = 0;
    int rc = propose_local(m, &cmd, &idx);
    if (rc == 0) send_json(fd, 200, "{\"ok\":true}");
    else if (rc == -1) send_err(fd, 503, "not leader");
    else send_err(fd, 500, "propose failed");
    sb_free(&cmd);
}

static void handle_state(mbox *m, int fd) {
    /* prefetch raft fields BEFORE taking mbox lock (lock order: raft -> mbox) */
    int node_id = m->node_id;
    oar_role role = oar_role_of(m->raft);
    int leader_id = oar_leader_id(m->raft);
    long long term = oar_term(m->raft);
    long long commit = oar_commit_index(m->raft);
    long long last = oar_last_index(m->raft);
    sb out; sb_init(&out);
    sb_printf(&out, "{\"cluster\":{\"node\":%d,\"role\":\"%s\",\"leader\":%d,\"term\":%lld,\"commit\":%lld,\"last_index\":%lld}",
              node_id, oar_role_name(role), leader_id, term, commit, last);
    pthread_mutex_lock(&m->mu);
    sb_puts(&out, ",\"agents\":[");
    for (int i = 0; i < m->n_agents; i++) { if (i) sb_putc(&out, ','); sb_agent(&out, &m->agents[i]); }
    sb_puts(&out, "],\"groups\":[");
    for (int i = 0; i < m->n_groups; i++) { if (i) sb_putc(&out, ','); sb_group(&out, &m->groups[i]); }
    sb_puts(&out, "],\"messages\":[");
    int start = m->n_msgs > 300 ? m->n_msgs - 300 : 0;
    for (int i = start; i < m->n_msgs; i++) { if (i > start) sb_putc(&out, ','); sb_message(&out, m->msgs[i]); }
    sb_puts(&out, "]}");
    pthread_mutex_unlock(&m->mu);
    send_json(fd, 200, out.s);
    sb_free(&out);
}
static void handle_agents(mbox *m, int fd) {
    sb out; sb_init(&out); sb_puts(&out, "{\"agents\":[");
    pthread_mutex_lock(&m->mu);
    for (int i = 0; i < m->n_agents; i++) { if (i) sb_putc(&out, ','); sb_agent(&out, &m->agents[i]); }
    pthread_mutex_unlock(&m->mu);
    sb_puts(&out, "]}");
    send_json(fd, 200, out.s); sb_free(&out);
}
static void handle_groups(mbox *m, int fd) {
    sb out; sb_init(&out); sb_puts(&out, "{\"groups\":[");
    pthread_mutex_lock(&m->mu);
    for (int i = 0; i < m->n_groups; i++) { if (i) sb_putc(&out, ','); sb_group(&out, &m->groups[i]); }
    pthread_mutex_unlock(&m->mu);
    sb_puts(&out, "]}");
    send_json(fd, 200, out.s); sb_free(&out);
}
static void handle_log(mbox *m, int fd, const char *qs) {
    char sbuf[32] = {0};
    query_param(qs, "since", sbuf, sizeof(sbuf));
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
    send_json(fd, 200, out.s); sb_free(&out);
}
static void handle_poll(mbox *m, int fd, const char *agent_name, const char *qs) {
    char wbuf[32] = {0}, mbuf[32] = {0};
    query_param(qs, "wait", wbuf, sizeof(wbuf));
    query_param(qs, "max", mbuf, sizeof(mbuf));
    long long wait_ms = wbuf[0] ? strtoll(wbuf, NULL, 10) * 1000 : 25000; /* seconds */
    if (wait_ms < 0) wait_ms = 0;
    if (wait_ms > 60000) wait_ms = 60000;
    int max = mbuf[0] ? atoi(mbuf) : 10;
    if (max < 1) max = 1;
    if (max > 100) max = 100;

    pthread_mutex_lock(&m->mu);
    long long deadline = now_mono_ms() + wait_ms;
    for (;;) {
        agent_t *a = find_agent(m, agent_name);
        if (a && a->qn > 0) break;
        long long now = now_mono_ms();
        if (now >= deadline) break;
        long long left = deadline - now;
        struct timespec ts; clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += left / 1000; ts.tv_nsec += (long)((left % 1000) * 1000000L);
        if (ts.tv_nsec >= 1000000000L) { ts.tv_sec++; ts.tv_nsec -= 1000000000L; }
        pthread_cond_timedwait(&m->cv, &m->mu, &ts);
    }
    sb out; sb_init(&out);
    sb_puts(&out, "{\"agent\":"); sb_json_str(&out, agent_name, strlen(agent_name));
    sb_puts(&out, ",\"messages\":[");
    agent_t *a = find_agent(m, agent_name);
    int cnt = 0;
    if (a) {
        for (int i = 0; i < a->qn && cnt < max; i++) {
            message_t *msg = find_msg(m, a->q[i]);
            if (!msg) continue;
            if (cnt) sb_putc(&out, ',');
            sb_message(&out, msg);
            cnt++;
        }
    }
    sb_puts(&out, "]}");
    pthread_mutex_unlock(&m->mu);
    send_json(fd, 200, out.s); sb_free(&out);
}

static void handle_health(mbox *m, int fd) {
    int node_id = m->node_id;
    oar_role role = oar_role_of(m->raft);
    int leader_id = oar_leader_id(m->raft);
    long long term = oar_term(m->raft);
    long long commit = oar_commit_index(m->raft);
    sb out; sb_init(&out);
    sb_printf(&out, "{\"status\":\"ok\",\"node\":%d,\"role\":\"%s\",\"leader\":%d,\"term\":%lld,\"commit\":%lld}",
              node_id, oar_role_name(role), leader_id, term, commit);
    send_json(fd, 200, out.s); sb_free(&out);
}

static void serve_static(mbox *m, int fd) {
    const char *root = m->web_root ? m->web_root : "web";
    sb path; sb_init(&path);
    sb_printf(&path, "%s/index.html", root);
    FILE *f = fopen(path.s, "rb");
    sb_free(&path);
    if (!f) { send_full(fd, 404, "text/plain", "not found\n", 10); return; }
    sb b; sb_init(&b);
    char buf[8192]; size_t n;
    while ((n = fread(buf, 1, sizeof(buf), f)) > 0) sb_putn(&b, buf, n);
    fclose(f);
    send_full(fd, 200, "text/html; charset=utf-8", b.s, b.len);
    sb_free(&b);
}

/* Forward the request to the current leader. Returns 1 if response sent. */
static int forward_to_leader(mbox *m, int fd, hreq *r, const char *rest) {
    if (!oar_wait_leader(m->raft, 1500)) return 0;
    const char *lh = oar_leader_http(m->raft);
    if (!lh || !*lh) return 0;
    if (oar_is_leader(m->raft)) return 0;
    char *url = NULL;
    const char *base = m->base_path ? m->base_path : "";
    if (r->query[0]) {
        sb u; sb_init(&u);
        sb_printf(&u, "http://%s%s%s?%s", lh, base, rest, r->query);
        url = u.s;
    } else {
        sb u; sb_init(&u);
        sb_printf(&u, "http://%s%s%s", lh, base, rest);
        url = u.s;
    }
    int timeout = 30000;
    char wbuf[32];
    if (query_param(r->query, "wait", wbuf, sizeof(wbuf))) timeout = (atoi(wbuf) + 15) * 1000;
    sb hdr; sb_init(&hdr);
    sb_printf(&hdr, "X-Crew-Forwarded: 1\nX-Crew-Token: %s\n", m->auth_token ? m->auth_token : "");
    const char *saved = http_extra_headers;
    http_extra_headers = hdr.s;
    int status = 0; size_t blen = 0;
    char *body = http_request(r->method, url, r->content_type[0] ? r->content_type : (r->body_len ? "application/json" : NULL),
                              r->body_len ? r->body : NULL, r->body_len, timeout, &status, &blen);
    http_extra_headers = saved;
    free(url); sb_free(&hdr);
    if (!body) return 0;
    send_full(fd, status ? status : 502, "application/json; charset=utf-8", body, blen);
    free(body);
    return 1;
}

static int path_matches_prefix(const char *path, const char *base, const char **rest) {
    size_t bl = strlen(base);
    if (bl == 0) { *rest = path; return 1; }
    if (strncmp(path, base, bl) != 0) return 0;
    if (path[bl] != 0 && path[bl] != '/') return 0;
    *rest = path + bl;
    return 1;
}

static int auth_ok(mbox *m, const hreq *r) {
    if (!m->auth_token || !m->auth_token[0]) return 1;
    if (r->auth[0] && !strncmp(r->auth, "Bearer ", 7) && !strcmp(r->auth + 7, m->auth_token)) return 1;
    if (r->xtoken[0] && !strcmp(r->xtoken, m->auth_token)) return 1;
    char tok[256] = {0};
    if (query_param(r->query, "token", tok, sizeof(tok)) && !strcmp(tok, m->auth_token)) return 1;
    return 0;
}

static void route_request(mbox *m, int fd, hreq *r) {
    if (!strcmp(r->method, "OPTIONS")) { send_full(fd, 204, "text/plain", "", 0); return; }
    const char *rest = NULL;
    const char *base = m->base_path ? m->base_path : "";
    if (!path_matches_prefix(r->path, base, &rest)) { send_err(fd, 404, "not found"); return; }
    if (!*rest) rest = "/";

    if (!strcmp(r->method, "GET") && !strcmp(rest, "/healthz")) { handle_health(m, fd); return; }
    if (!strcmp(r->method, "GET") && (!strcmp(rest, "/") || !strcmp(rest, "/ui") || !strcmp(rest, "/index.html"))) { serve_static(m, fd); return; }

    int is_v1 = !strncmp(rest, "/v1/", 4);
    if (is_v1 && !auth_ok(m, r)) { send_err(fd, 401, "unauthorized"); return; }

    if (is_v1 && !oar_is_leader(m->raft)) {
        if (forward_to_leader(m, fd, r, rest)) return;
        send_err(fd, 503, "no leader");
        return;
    }

    if (is_v1 && !strcmp(r->method, "GET") && !strcmp(rest, "/v1/state")) { handle_state(m, fd); return; }
    if (is_v1 && !strcmp(r->method, "GET") && !strcmp(rest, "/v1/agents")) { handle_agents(m, fd); return; }
    if (is_v1 && !strcmp(r->method, "GET") && !strcmp(rest, "/v1/groups")) { handle_groups(m, fd); return; }
    if (is_v1 && !strcmp(r->method, "GET") && !strcmp(rest, "/v1/log")) { handle_log(m, fd, r->query); return; }
    if (is_v1 && !strcmp(r->method, "POST") && !strcmp(rest, "/v1/agents")) {
        jval *b = json_parse(r->body ? r->body : "");
        if (!b) { send_err(fd, 400, "bad json"); return; }
        handle_register(m, fd, b); json_free(b); return;
    }
    if (is_v1 && !strcmp(r->method, "POST") && !strcmp(rest, "/v1/groups")) {
        jval *b = json_parse(r->body ? r->body : "");
        if (!b) { send_err(fd, 400, "bad json"); return; }
        handle_group(m, fd, b); json_free(b); return;
    }
    if (is_v1 && !strcmp(r->method, "POST") && !strcmp(rest, "/v1/messages")) {
        jval *b = json_parse(r->body ? r->body : "");
        if (!b) { send_err(fd, 400, "bad json"); return; }
        handle_send(m, fd, b); json_free(b); return;
    }
    /* /v1/agents/{name}/poll and /ack */
    if (is_v1 && !strncmp(rest, "/v1/agents/", 11)) {
        const char *p = rest + 11;
        const char *slash = strchr(p, '/');
        if (slash) {
            char name[128]; size_t n = (size_t)(slash - p);
            if (n >= sizeof(name)) n = sizeof(name) - 1;
            memcpy(name, p, n); name[n] = 0;
            url_decode(name, name, sizeof(name));
            if (!strcmp(slash, "/poll") && !strcmp(r->method, "GET")) { handle_poll(m, fd, name, r->query); return; }
            if (!strcmp(slash, "/ack") && !strcmp(r->method, "POST")) {
                jval *b = json_parse(r->body ? r->body : "");
                if (!b) { send_err(fd, 400, "bad json"); return; }
                handle_ack(m, fd, name, j_get(b, "ids"));
                json_free(b); return;
            }
        }
    }
    /* /v1/messages/{id}/ack */
    if (is_v1 && !strncmp(rest, "/v1/messages/", 13) && !strcmp(r->method, "POST")) {
        const char *p = rest + 13;
        char *slash = strchr(p, '/');
        if (slash && !strcmp(slash, "/ack")) {
            long long id = strtoll(p, NULL, 10);
            jval *b = json_parse(r->body ? r->body : "");
            if (!b) { send_err(fd, 400, "bad json"); return; }
            const char *agent = j_str(j_get(b, "agent"), "");
            sb ids; sb_init(&ids); sb_printf(&ids, "[%lld]", id);
            jval *idsv = json_parse(ids.s);
            handle_ack(m, fd, agent, idsv);
            json_free(idsv); sb_free(&ids); json_free(b);
            return;
        }
    }
    send_err(fd, 404, "not found");
}

typedef struct { mbox *m; int fd; } mconn_t;
static void *mbox_conn_thread(void *varg) {
    mconn_t *c = varg;
    mbox *m = c->m; int fd = c->fd; free(c);
    sock_set_timeout(fd, 30000);
    hreq r;
    int rc = read_http_request(fd, &r);
    if (rc == 0) {
        route_request(m, fd, &r);
    } else if (rc == -2) send_err(fd, 400, "bad request");
    else if (rc == -3) send_err(fd, 413, "body too large");
    free(r.body);
    close(fd);
    pthread_mutex_lock(&m->mu);
    m->active_conns--;
    pthread_cond_broadcast(&m->cv);
    pthread_mutex_unlock(&m->mu);
    return NULL;
}
static void *mbox_accept_thread(void *arg) {
    mbox *m = arg;
    for (;;) {
        int fd = accept(m->http_fd, NULL, NULL);
        if (fd < 0) { if (errno == EINTR) continue; break; }
        mconn_t *c = xmalloc(sizeof(*c));
        c->m = m; c->fd = fd;
        pthread_mutex_lock(&m->mu);
        m->active_conns++;
        pthread_mutex_unlock(&m->mu);
        pthread_t t;
        if (pthread_create(&t, NULL, mbox_conn_thread, c) != 0) {
            close(fd); free(c);
            pthread_mutex_lock(&m->mu); m->active_conns--; pthread_mutex_unlock(&m->mu);
        } else pthread_detach(t);
    }
    return NULL;
}

/* ---------- public API ---------- */
mbox *mbox_new(void) {
    mbox *m = xcalloc(1, sizeof(*m));
    pthread_mutex_init(&m->mu, NULL);
    pthread_cond_init(&m->cv, NULL);
    m->http_fd = -1;
    return m;
}
void mbox_free(mbox *m) {
    if (!m) return;
    for (int i = 0; i < m->n_agents; i++) {
        free(m->agents[i].name);
        sl_free(&m->agents[i].caps); sl_free(&m->agents[i].groups); sl_free(&m->agents[i].topics);
        free(m->agents[i].q);
    }
    free(m->agents);
    for (int i = 0; i < m->n_groups; i++) { free(m->groups[i].name); sl_free(&m->groups[i].members); }
    free(m->groups);
    for (int i = 0; i < m->n_msgs; i++) {
        free(m->msgs[i]->from); free(m->msgs[i]->kind); free(m->msgs[i]->body);
        sl_free(&m->msgs[i]->to); sl_free(&m->msgs[i]->recipients);
        free(m->msgs[i]);
    }
    free(m->msgs);
    free(m->auth_token); free(m->web_root); free(m->base_path);
    pthread_mutex_destroy(&m->mu);
    pthread_cond_destroy(&m->cv);
    free(m);
}
void mbox_set_node_id(mbox *m, int node_id) { m->node_id = node_id; }
void mbox_set_auth_token(mbox *m, const char *token) { free(m->auth_token); m->auth_token = token && *token ? xstrdup(token) : NULL; }
void mbox_set_web_root(mbox *m, const char *dir) { free(m->web_root); m->web_root = dir && *dir ? xstrdup(dir) : NULL; }
void mbox_set_base_path(mbox *m, const char *base) {
    free(m->base_path);
    if (!base || !*base || !strcmp(base, "/")) { m->base_path = NULL; return; }
    char *b = xstrdup(base);
    size_t n = strlen(b);
    while (n > 1 && b[n - 1] == '/') b[--n] = 0;
    m->base_path = b;
}
void mbox_attach(mbox *m, oar *raft) {
    m->raft = raft;
    oar_set_apply(raft, mbox_on_apply, m);
}

int mbox_http_start(mbox *m, const char *listen_addr) {
    const char *c = strrchr(listen_addr, ':');
    if (!c) return -1;
    int port = atoi(c + 1);
    int s = socket(AF_INET, SOCK_STREAM, 0);
    if (s < 0) return -1;
    int one = 1; setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));
    struct sockaddr_in a; memset(&a, 0, sizeof(a));
    a.sin_family = AF_INET;
    a.sin_addr.s_addr = htonl(INADDR_ANY); /* bind all interfaces; filtered by firewall */
    a.sin_port = htons((uint16_t)port);
    if (bind(s, (struct sockaddr *)&a, sizeof(a)) != 0) { close(s); return -1; }
    if (listen(s, 128) != 0) { close(s); return -1; }
    m->http_fd = s;
    m->stop = 0;
    m->started = 1;
    signal(SIGPIPE, SIG_IGN);
    if (pthread_create(&m->http_tid, NULL, mbox_accept_thread, m) != 0) { close(s); m->started = 0; return -1; }
    return 0;
}
void mbox_http_stop(mbox *m) {
    if (!m || !m->started) return;
    m->stop = 1;
    if (m->http_fd >= 0) shutdown(m->http_fd, SHUT_RDWR);
    pthread_join(m->http_tid, NULL);
    pthread_mutex_lock(&m->mu);
    long long deadline = now_mono_ms() + 1000;
    while (m->active_conns > 0 && now_mono_ms() < deadline) {
        struct timespec ts; clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += 0; ts.tv_nsec += 100 * 1000000L;
        if (ts.tv_nsec >= 1000000000L) { ts.tv_sec++; ts.tv_nsec -= 1000000000L; }
        pthread_cond_timedwait(&m->cv, &m->mu, &ts);
    }
    pthread_mutex_unlock(&m->mu);
    if (m->http_fd >= 0) { close(m->http_fd); m->http_fd = -1; }
    m->started = 0;
}
