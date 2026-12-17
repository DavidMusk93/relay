/* mbproto: HTTPS + mTLS JSON client for the relay mailbox. */
#define _GNU_SOURCE
#include "mbproto.h"
#include "httpc.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
#include <ctype.h>

struct mbp_client {
    char *base;
    char *ca, *cert, *key, *server_cn;
    char err[512];
};
static void set_err(mbp_client *c, const char *fmt, ...) {
    if (!c) return;
    va_list ap; va_start(ap, fmt); vsnprintf(c->err, sizeof(c->err), fmt, ap); va_end(ap);
}
const char *mbp_last_error(mbp_client *c) { return c ? c->err : ""; }

mbp_client *mbp_new(const char *base_url, const char *ca, const char *cert, const char *key, const char *server_cn) {
    mbp_client *c = xcalloc(1, sizeof(*c));
    size_t n = strlen(base_url);
    while (n > 0 && base_url[n - 1] == '/') n--;
    c->base = xstrndup(base_url, n);
    c->ca = ca ? xstrdup(ca) : NULL;
    c->cert = cert ? xstrdup(cert) : NULL;
    c->key = key ? xstrdup(key) : NULL;
    c->server_cn = xstrdup(server_cn && *server_cn ? server_cn : "mailbox");
    return c;
}
void mbp_free(mbp_client *c) {
    if (!c) return;
    free(c->base); free(c->ca); free(c->cert); free(c->key); free(c->server_cn); free(c);
}
static int mp_http(mbp_client *c, const char *method, const char *path, const char *body, int timeout_ms, int *status_out, char **resp_out, size_t *len_out) {
    sb url; sb_init(&url); sb_printf(&url, "%s%s", c->base, path);
    httpc_opts opts = { .ca_file = c->ca, .cert_file = c->cert, .key_file = c->key, .server_cn = c->server_cn, .timeout_ms = timeout_ms };
    int rc = httpc_request(&opts, method, url.s, body ? "application/json" : NULL, body, body ? strlen(body) : 0, NULL, status_out, resp_out, len_out);
    sb_free(&url);
    return rc;
}
static void csv_to_json(sb *b, const char *csv) {
    sb_putc(b, '[');
    if (csv) {
        const char *p = csv; int first = 1;
        while (*p) {
            const char *c = strchr(p, ',');
            size_t n = c ? (size_t)(c - p) : strlen(p);
            while (n > 0 && isspace((unsigned char)*p)) { p++; n--; }
            while (n > 0 && isspace((unsigned char)p[n - 1])) n--;
            if (n > 0) {
                if (!first) sb_putc(b, ',');
                first = 0;
                sb_json_str(b, p, n);
            }
            if (!c) break;
            p = c + 1;
        }
    }
    sb_putc(b, ']');
}
static char *enc_path(const char *s) {
    sb b; sb_init(&b);
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        if (isalnum(*p) || *p == '-' || *p == '_' || *p == '.') sb_putc(&b, (char)*p);
        else sb_printf(&b, "%%%02X", *p);
    }
    return b.s;
}
int mbp_register(mbp_client *c, const char *name, const char *harness, const char *caps_csv, const char *groups_csv, const char *topics_csv) {
    return mbp_register_slots(c, name, harness, caps_csv, groups_csv, topics_csv, 1);
}
int mbp_register_slots(mbp_client *c, const char *name, const char *harness, const char *caps_csv, const char *groups_csv, const char *topics_csv, int slots) {
    sb b; sb_init(&b);
    sb_puts(&b, "{\"name\":"); sb_json_str(&b, name, strlen(name));
    sb_puts(&b, ",\"harness\":"); sb_json_str(&b, harness ? harness : "", strlen(harness ? harness : ""));
    sb_puts(&b, ",\"caps\":"); csv_to_json(&b, caps_csv);
    sb_puts(&b, ",\"groups\":"); csv_to_json(&b, groups_csv);
    sb_puts(&b, ",\"topics\":"); csv_to_json(&b, topics_csv);
    sb_printf(&b, ",\"slots\":%d}", slots < 1 ? 1 : (slots > 16 ? 16 : slots));
    int status = 0; char *resp = NULL; size_t len = 0;
    int rc = mp_http(c, "POST", "/v1/agents", b.s, 8000, &status, &resp, &len);
    sb_free(&b);
    int out = -1;
    if (rc == 0 && status == 200) {
        jval *v = json_parse(resp);
        out = j_bool(j_get(v, "ok"), 0) ? 0 : -1;
        if (out != 0) set_err(c, "register not ok: %s", resp);
        json_free(v);
    } else set_err(c, "register failed: status=%d resp=%s", status, resp ? resp : (rc ? "transport error" : "(empty)"));
    free(resp);
    return out;
}
int mbp_group_create(mbp_client *c, const char *name, const char *members_csv) {
    sb b; sb_init(&b);
    sb_puts(&b, "{\"name\":"); sb_json_str(&b, name, strlen(name));
    sb_puts(&b, ",\"members\":"); csv_to_json(&b, members_csv);
    sb_putc(&b, '}');
    int status = 0; char *resp = NULL; size_t len = 0;
    int rc = mp_http(c, "POST", "/v1/groups", b.s, 8000, &status, &resp, &len);
    sb_free(&b);
    int out = -1;
    if (rc == 0 && status == 200) {
        jval *v = json_parse(resp);
        out = j_bool(j_get(v, "ok"), 0) ? 0 : -1;
        json_free(v);
    } else set_err(c, "group_create failed: status=%d resp=%s", status, resp ? resp : "(none)");
    free(resp);
    return out;
}
long long mbp_send(mbp_client *c, const char *from, const char *to_csv, const char *body, const char *kind, long long reply_to) {
    return mbp_send_ex(c, from, to_csv, body, kind, reply_to, 0, NULL);
}
long long mbp_send_ex(mbp_client *c, const char *from, const char *to_csv, const char *body, const char *kind, long long reply_to, int depth, const char *chain_csv) {
    sb b; sb_init(&b);
    sb_puts(&b, "{\"from\":"); sb_json_str(&b, from, strlen(from));
    sb_puts(&b, ",\"to\":"); csv_to_json(&b, to_csv);
    sb_puts(&b, ",\"kind\":"); sb_json_str(&b, kind ? kind : "msg", strlen(kind ? kind : "msg"));
    sb_puts(&b, ",\"body\":"); sb_json_str(&b, body, strlen(body));
    sb_printf(&b, ",\"reply_to\":%lld,\"depth\":%d", reply_to, depth);
    if (chain_csv && *chain_csv) { sb_puts(&b, ",\"chain\":"); csv_to_json(&b, chain_csv); }
    sb_putc(&b, '}');
    int status = 0; char *resp = NULL; size_t len = 0;
    int rc = mp_http(c, "POST", "/v1/messages", b.s, 12000, &status, &resp, &len);
    sb_free(&b);
    long long id = -1;
    if (rc == 0 && status == 200) {
        jval *v = json_parse(resp);
        id = j_int(j_get(v, "id"), -1);
        if (id <= 0) set_err(c, "send not ok: %s", resp);
        json_free(v);
    } else set_err(c, "send failed: status=%d resp=%s", status, resp ? resp : "(none)");
    free(resp);
    return id;
}
int mbp_poll(mbp_client *c, const char *agent, int wait_ms, int max, mbp_msg **out_msgs, int *out_n) {
    if (out_msgs) *out_msgs = NULL;
    if (out_n) *out_n = 0;
    char *enc = enc_path(agent);
    int wait_s = wait_ms <= 0 ? 0 : (wait_ms + 999) / 1000;
    char path[768];
    snprintf(path, sizeof(path), "/v1/agents/%s/poll?wait=%d&max=%d", enc, wait_s, max >= 0 ? max : 10);
    free(enc);
    int status = 0; char *resp = NULL; size_t len = 0;
    int rc = mp_http(c, "GET", path, NULL, wait_ms + 10000, &status, &resp, &len);
    if (rc != 0) { set_err(c, "poll transport error"); free(resp); return -1; }
    if (status == 410) { set_err(c, "agent closed"); free(resp); return -2; }
    if (status != 200) { set_err(c, "poll failed: status=%d resp=%s", status, resp ? resp : ""); free(resp); return -1; }
    jval *v = json_parse(resp);
    free(resp);
    if (!v) { set_err(c, "poll bad json"); return -1; }
    const jval *arr = j_get(v, "messages");
    int n = j_len(arr);
    if (n > 0) {
        mbp_msg *msgs = xcalloc((size_t)n, sizeof(*msgs));
        for (int i = 0; i < n; i++) {
            const jval *m = j_at(arr, i);
            msgs[i].id = j_int(j_get(m, "id"), 0);
            msgs[i].from = xstrdup(j_str(j_get(m, "from"), ""));
            msgs[i].kind = xstrdup(j_str(j_get(m, "kind"), ""));
            msgs[i].body = xstrdup(j_str(j_get(m, "body"), ""));
            msgs[i].ts = j_int(j_get(m, "ts"), 0);
            msgs[i].reply_to = j_int(j_get(m, "reply_to"), 0);
            sb rec; sb_init(&rec);
            const jval *ra = j_get(m, "recipients");
            for (int k = 0; k < j_len(ra); k++) { if (k) sb_putc(&rec, ','); sb_puts(&rec, j_str(j_at(ra, k), "")); }
            msgs[i].recipients = rec.s;
            msgs[i].depth = (int)j_int(j_get(m, "depth"), 0);
            sb ch; sb_init(&ch);
            const jval *ca = j_get(m, "chain");
            for (int k = 0; k < j_len(ca); k++) { if (k) sb_putc(&ch, ','); sb_puts(&ch, j_str(j_at(ca, k), "")); }
            msgs[i].chain = ch.s;
        }
        if (out_msgs) *out_msgs = msgs;
        if (out_n) *out_n = n;
    }
    json_free(v);
    return 0;
}
void mbp_msgs_free(mbp_msg *msgs, int n) {
    if (!msgs) return;
    for (int i = 0; i < n; i++) { free(msgs[i].from); free(msgs[i].kind); free(msgs[i].body); free(msgs[i].recipients); free(msgs[i].chain); }
    free(msgs);
}
/* Claim a task under a lease. Returns 1 when this agent holds the lease, 0 when
 * somebody else does (or the task is terminal), -1 on a transport/API error. */
int mbp_claim(mbp_client *c, const char *agent, long long id, long long lease_ms) {
    char *enc = enc_path(agent);
    char body[192];
    snprintf(body, sizeof(body), "{\"id\":%lld,\"lease_ms\":%lld}", id, lease_ms);
    char path[768];
    snprintf(path, sizeof(path), "/v1/agents/%s/claim", enc);
    free(enc);
    int status = 0; char *resp = NULL; size_t len = 0;
    int rc = mp_http(c, "POST", path, body, 8000, &status, &resp, &len);
    if (rc != 0 || status != 200) {
        set_err(c, "claim failed: status=%d resp=%s", status, resp ? resp : "(none)");
        free(resp);
        return -1;
    }
    /* The leader answers {"ok":true,"claimed":true|false,...}: parse the flag. */
    int claimed = (resp && strstr(resp, "\"claimed\":true")) ? 1 : 0;
    free(resp);
    return claimed;
}

/* Finish a claimed task: done on success, failed otherwise. */
int mbp_finish(mbp_client *c, const char *agent, long long id, int ok) {
    char *enc = enc_path(agent);
    char body[192];
    snprintf(body, sizeof(body), "{\"id\":%lld,\"status\":\"%s\"}", id, ok ? "done" : "failed");
    char path[768];
    snprintf(path, sizeof(path), "/v1/agents/%s/finish", enc);
    free(enc);
    int status = 0; char *resp = NULL; size_t len = 0;
    int rc = mp_http(c, "POST", path, body, 8000, &status, &resp, &len);
    int out = -1;
    if (rc == 0 && status == 200) out = 0;
    else set_err(c, "finish failed: status=%d resp=%s", status, resp ? resp : "(none)");
    free(resp);
    return out;
}

/* Give a claimed task back so it can be claimed again (operator stop). */
int mbp_release(mbp_client *c, const char *agent, long long id) {
    char *enc = enc_path(agent);
    char body[128];
    snprintf(body, sizeof(body), "{\"id\":%lld}", id);
    char path[768];
    snprintf(path, sizeof(path), "/v1/agents/%s/release", enc);
    free(enc);
    int status = 0; char *resp = NULL; size_t len = 0;
    int rc = mp_http(c, "POST", path, body, 8000, &status, &resp, &len);
    int out = -1;
    if (rc == 0 && status == 200) out = 0;
    else set_err(c, "release failed: status=%d resp=%s", status, resp ? resp : "(none)");
    free(resp);
    return out;
}
long long mbp_feedback(mbp_client *c, const char *from, const char *category, const char *severity, const char *title, const char *body) {
    sb b; sb_init(&b);
    sb_puts(&b, "{\"from\":"); sb_json_str(&b, from, strlen(from));
    sb_puts(&b, ",\"category\":"); sb_json_str(&b, category ? category : "general", strlen(category ? category : "general"));
    sb_puts(&b, ",\"severity\":"); sb_json_str(&b, severity ? severity : "medium", strlen(severity ? severity : "medium"));
    sb_puts(&b, ",\"title\":"); sb_json_str(&b, title, strlen(title));
    sb_puts(&b, ",\"body\":"); sb_json_str(&b, body, strlen(body));
    sb_putc(&b, '}');
    int status = 0; char *resp = NULL; size_t len = 0;
    int rc = mp_http(c, "POST", "/v1/feedback", b.s, 8000, &status, &resp, &len);
    sb_free(&b);
    long long id = -1;
    if (rc == 0 && status == 200) {
        jval *v = json_parse(resp);
        id = j_int(j_get(v, "id"), -1);
        if (id <= 0) set_err(c, "feedback not ok: %s", resp);
        json_free(v);
    } else set_err(c, "feedback failed: status=%d resp=%s", status, resp ? resp : "(none)");
    free(resp);
    return id;
}
