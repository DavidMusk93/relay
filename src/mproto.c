/* mproto: thin HTTP/JSON client implementation. */
#define _GNU_SOURCE
#include "mproto.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
#include <ctype.h>

struct mp_client {
    char *base;
    char *token;
    char err[512];
};

static void set_err(mp_client *c, const char *fmt, ...) {
    if (!c) return;
    va_list ap; va_start(ap, fmt);
    vsnprintf(c->err, sizeof(c->err), fmt, ap);
    va_end(ap);
}
const char *mp_last_error(mp_client *c) { return c ? c->err : ""; }

mp_client *mp_new(const char *base_url, const char *token) {
    mp_client *c = xcalloc(1, sizeof(*c));
    size_t n = strlen(base_url);
    while (n > 0 && base_url[n - 1] == '/') n--;
    c->base = xstrndup(base_url, n);
    c->token = token && *token ? xstrdup(token) : NULL;
    return c;
}
void mp_free(mp_client *c) {
    if (!c) return;
    free(c->base); free(c->token); free(c);
}

/* Call http_request with auth header set for this thread. Caller frees body. */
static char *mp_http(mp_client *c, const char *method, const char *path, const char *body, int timeout_ms, int *status_out, size_t *len_out) {
    sb url; sb_init(&url);
    sb_printf(&url, "%s%s", c->base, path);
    sb hdr; sb_init(&hdr);
    if (c->token) sb_printf(&hdr, "Authorization: Bearer %s\n", c->token);
    const char *saved = http_extra_headers;
    http_extra_headers = c->token ? hdr.s : NULL;
    char *resp = http_request(method, url.s, body ? "application/json" : NULL, body, body ? strlen(body) : 0, timeout_ms, status_out, len_out);
    http_extra_headers = saved;
    sb_free(&hdr); sb_free(&url);
    return resp;
}

static void csv_to_json_array(sb *b, const char *csv) {
    sb_putc(b, '[');
    if (csv) {
        const char *p = csv;
        int first = 1;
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

int mp_register(mp_client *c, const char *name, const char *caps_csv, const char *groups_csv, const char *topics_csv) {
    sb b; sb_init(&b);
    sb_puts(&b, "{\"name\":"); sb_json_str(&b, name, strlen(name));
    sb_puts(&b, ",\"caps\":"); csv_to_json_array(&b, caps_csv);
    sb_puts(&b, ",\"groups\":"); csv_to_json_array(&b, groups_csv);
    sb_puts(&b, ",\"topics\":"); csv_to_json_array(&b, topics_csv);
    sb_putc(&b, '}');
    int status = 0; size_t len = 0;
    char *resp = mp_http(c, "POST", "/v1/agents", b.s, 8000, &status, &len);
    sb_free(&b);
    int rc = -1;
    if (resp && status == 200) {
        jval *v = json_parse(resp);
        rc = j_bool(j_get(v, "ok"), 0) ? 0 : -1;
        if (rc != 0) set_err(c, "register not ok: %s", resp);
        json_free(v);
    } else set_err(c, "register failed: status=%d body=%s", status, resp ? resp : "(no response)");
    free(resp);
    return rc;
}

int mp_group_create(mp_client *c, const char *name, const char *members_csv) {
    sb b; sb_init(&b);
    sb_puts(&b, "{\"name\":"); sb_json_str(&b, name, strlen(name));
    sb_puts(&b, ",\"members\":"); csv_to_json_array(&b, members_csv);
    sb_putc(&b, '}');
    int status = 0; size_t len = 0;
    char *resp = mp_http(c, "POST", "/v1/groups", b.s, 8000, &status, &len);
    sb_free(&b);
    int rc = -1;
    if (resp && status == 200) {
        jval *v = json_parse(resp);
        rc = j_bool(j_get(v, "ok"), 0) ? 0 : -1;
        if (rc != 0) set_err(c, "group_create not ok: %s", resp);
        json_free(v);
    } else set_err(c, "group_create failed: status=%d body=%s", status, resp ? resp : "(no response)");
    free(resp);
    return rc;
}

long long mp_send(mp_client *c, const char *from, const char *to_csv, const char *body, const char *kind, long long reply_to) {
    sb b; sb_init(&b);
    sb_puts(&b, "{\"from\":"); sb_json_str(&b, from, strlen(from));
    sb_puts(&b, ",\"to\":"); csv_to_json_array(&b, to_csv);
    sb_puts(&b, ",\"kind\":"); sb_json_str(&b, kind ? kind : "msg", strlen(kind ? kind : "msg"));
    sb_puts(&b, ",\"body\":"); sb_json_str(&b, body, strlen(body));
    sb_printf(&b, ",\"reply_to\":%lld}", reply_to);
    int status = 0; size_t len = 0;
    char *resp = mp_http(c, "POST", "/v1/messages", b.s, 12000, &status, &len);
    sb_free(&b);
    long long id = -1;
    if (resp && status == 200) {
        jval *v = json_parse(resp);
        id = j_int(j_get(v, "id"), -1);
        if (id <= 0) set_err(c, "send not ok: %s", resp);
        json_free(v);
    } else set_err(c, "send failed: status=%d body=%s", status, resp ? resp : "(no response)");
    free(resp);
    return id;
}

int mp_poll(mp_client *c, const char *agent, int wait_ms, int max, mp_msg **out_msgs, int *out_n) {
    if (out_msgs) *out_msgs = NULL;
    if (out_n) *out_n = 0;
    char enc[512];
    size_t j = 0;
    for (const unsigned char *p = (const unsigned char *)agent; *p && j + 4 < sizeof(enc); p++) {
        if (isalnum(*p) || *p == '-' || *p == '_' || *p == '.') enc[j++] = (char)*p;
        else j += (size_t)snprintf(enc + j, sizeof(enc) - j, "%%%02X", *p);
    }
    enc[j] = 0;
    int wait_s = wait_ms <= 0 ? 0 : (wait_ms + 999) / 1000;
    char path[768];
    snprintf(path, sizeof(path), "/v1/agents/%s/poll?wait=%d&max=%d", enc, wait_s, max > 0 ? max : 10);
    int status = 0; size_t len = 0;
    char *resp = mp_http(c, "GET", path, NULL, wait_ms + 10000, &status, &len);
    if (!resp || status != 200) {
        set_err(c, "poll failed: status=%d body=%s", status, resp ? resp : "(no response)");
        free(resp);
        return -1;
    }
    jval *v = json_parse(resp);
    free(resp);
    if (!v) { set_err(c, "poll: bad json"); return -1; }
    const jval *arr = j_get(v, "messages");
    int n = j_len(arr);
    if (n > 0) {
        mp_msg *msgs = xcalloc((size_t)n, sizeof(*msgs));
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
            for (int k = 0; k < j_len(ra); k++) {
                if (k) sb_putc(&rec, ',');
                sb_puts(&rec, j_str(j_at(ra, k), ""));
            }
            msgs[i].recipients = rec.s;
        }
        if (out_msgs) *out_msgs = msgs;
        if (out_n) *out_n = n;
    }
    json_free(v);
    return 0;
}

void mp_msgs_free(mp_msg *msgs, int n) {
    if (!msgs) return;
    for (int i = 0; i < n; i++) { free(msgs[i].from); free(msgs[i].kind); free(msgs[i].body); free(msgs[i].recipients); }
    free(msgs);
}

int mp_ack(mp_client *c, const char *agent, const long long *ids, int n) {
    char enc[512];
    size_t j = 0;
    for (const unsigned char *p = (const unsigned char *)agent; *p && j + 4 < sizeof(enc); p++) {
        if (isalnum(*p) || *p == '-' || *p == '_' || *p == '.') enc[j++] = (char)*p;
        else j += (size_t)snprintf(enc + j, sizeof(enc) - j, "%%%02X", *p);
    }
    enc[j] = 0;
    sb b; sb_init(&b);
    sb_puts(&b, "{\"ids\":[");
    for (int i = 0; i < n; i++) { if (i) sb_putc(&b, ','); sb_printf(&b, "%lld", ids[i]); }
    sb_puts(&b, "]}");
    char path[768];
    snprintf(path, sizeof(path), "/v1/agents/%s/ack", enc);
    int status = 0; size_t len = 0;
    char *resp = mp_http(c, "POST", path, b.s, 8000, &status, &len);
    sb_free(&b);
    int rc = -1;
    if (resp && status == 200) rc = 0;
    else set_err(c, "ack failed: status=%d body=%s", status, resp ? resp : "(no response)");
    free(resp);
    return rc;
}

int mp_health(mp_client *c, int *node, int *leader, char *role, size_t role_len, long long *term, long long *commit) {
    int status = 0; size_t len = 0;
    char *resp = mp_http(c, "GET", "/healthz", NULL, 5000, &status, &len);
    if (!resp || status != 200) { set_err(c, "health failed: status=%d", status); free(resp); return -1; }
    jval *v = json_parse(resp);
    free(resp);
    if (!v) return -1;
    if (node) *node = (int)j_int(j_get(v, "node"), 0);
    if (leader) *leader = (int)j_int(j_get(v, "leader"), 0);
    if (role) snprintf(role, role_len, "%s", j_str(j_get(v, "role"), ""));
    if (term) *term = j_int(j_get(v, "term"), 0);
    if (commit) *commit = j_int(j_get(v, "commit"), 0);
    json_free(v);
    return 0;
}

char *mp_state(mp_client *c) {
    int status = 0; size_t len = 0;
    char *resp = mp_http(c, "GET", "/v1/state", NULL, 8000, &status, &len);
    if (!resp || status != 200) { set_err(c, "state failed: status=%d", status); free(resp); return NULL; }
    return resp;
}
