/* Object store backends for raft runtime: local filesystem and ostore HTTP. */
#define _GNU_SOURCE
#include "raft_internal.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <sys/stat.h>
#include <sys/types.h>

struct rstore {
    int kind; /* 0 file, 1 ostore */
    char *dir;
    char *base, *token, *prefix;
};

int rstore_put(rstore *s, const char *key, const void *data, size_t len);
int rstore_get(rstore *s, const char *key, void **out, size_t *out_len);
int rstore_del(rstore *s, const char *key);

static int mkparents(const char *path) {
    char *p = xstrdup(path);
    for (char *q = p + 1; *q; q++) if (*q == '/') { *q = 0; mkdir(p, 0755); *q = '/'; }
    free(p);
    return 0;
}
rstore *rstore_file(const char *dir) {
    rstore *s = xcalloc(1, sizeof(*s));
    s->kind = 0; s->dir = xstrdup(dir);
    char cmd[1024]; snprintf(cmd, sizeof(cmd), "mkdir -p '%s'", dir);
    if (system(cmd) != 0) { /* put creates parents */ }
    return s;
}
rstore *rstore_ostore(const char *url, const char *token, const char *prefix) {
    rstore *s = xcalloc(1, sizeof(*s));
    s->kind = 1;
    s->base = xstrdup(url);
    s->token = xstrdup(token ? token : "");
    s->prefix = xstrdup(prefix ? prefix : "raft");
    return s;
}
void rstore_free(rstore *s) {
    if (!s) return;
    free(s->dir); free(s->base); free(s->token); free(s->prefix); free(s);
}
int rstore_put(rstore *s, const char *key, const void *data, size_t len) {
    if (s->kind == 0) {
        sb path; sb_init(&path); sb_printf(&path, "%s/%s", s->dir, key);
        mkparents(path.s);
        sb tmp; sb_init(&tmp); sb_printf(&tmp, "%s.tmp.%d.%lld", path.s, (int)getpid(), now_mono_ms());
        FILE *f = fopen(tmp.s, "wb");
        if (!f) { sb_free(&path); sb_free(&tmp); return -1; }
        int rc = 0;
        if (len && fwrite(data, 1, len, f) != len) rc = -1;
        if (fflush(f) != 0) rc = -1;
        if (rc == 0) fsync(fileno(f));
        fclose(f);
        if (rc == 0 && rename(tmp.s, path.s) != 0) rc = -1;
        if (rc != 0) unlink(tmp.s);
        sb_free(&path); sb_free(&tmp);
        return rc;
    }
    sb url; sb_init(&url); sb_printf(&url, "%s/api/files/%s/%s", s->base, s->prefix, key);
    sb hdr; sb_init(&hdr); sb_printf(&hdr, "Authorization: Bearer %s\n", s->token);
    const char *saved = http_extra_headers; http_extra_headers = hdr.s;
    int status = 0;
    char *resp = http_request("PUT", url.s, "application/octet-stream", data, len, 10000, &status, NULL);
    http_extra_headers = saved;
    int rc = (resp && status >= 200 && status < 300) ? 0 : -1;
    free(resp); sb_free(&url); sb_free(&hdr);
    return rc;
}
int rstore_get(rstore *s, const char *key, void **out, size_t *out_len) {
    if (s->kind == 0) {
        sb path; sb_init(&path); sb_printf(&path, "%s/%s", s->dir, key);
        FILE *f = fopen(path.s, "rb"); sb_free(&path);
        if (!f) return errno == ENOENT ? 0 : -1;
        sb b; sb_init(&b); char buf[8192];
        for (;;) {
            size_t n = fread(buf, 1, sizeof(buf), f);
            if (n > 0) sb_putn(&b, buf, n);
            if (n < sizeof(buf)) { if (ferror(f)) { fclose(f); sb_free(&b); return -1; } break; }
        }
        fclose(f);
        *out = b.s; if (out_len) *out_len = b.len;
        return 1;
    }
    sb url; sb_init(&url); sb_printf(&url, "%s/api/files/%s/%s", s->base, s->prefix, key);
    sb hdr; sb_init(&hdr); sb_printf(&hdr, "Authorization: Bearer %s\n", s->token);
    const char *saved = http_extra_headers; http_extra_headers = hdr.s;
    int status = 0; size_t len = 0;
    char *resp = http_request("GET", url.s, NULL, NULL, 0, 10000, &status, &len);
    http_extra_headers = saved;
    int rc;
    if (!resp) rc = -1;
    else if (status == 200) { *out = resp; if (out_len) *out_len = len; resp = NULL; rc = 1; }
    else if (status == 404) rc = 0;
    else rc = -1;
    free(resp); sb_free(&url); sb_free(&hdr);
    return rc;
}
int rstore_del(rstore *s, const char *key) {
    if (s->kind == 0) {
        sb path; sb_init(&path); sb_printf(&path, "%s/%s", s->dir, key);
        int rc = unlink(path.s); sb_free(&path);
        return (rc == 0 || errno == ENOENT) ? 0 : -1;
    }
    sb url; sb_init(&url); sb_printf(&url, "%s/api/files/%s/%s", s->base, s->prefix, key);
    sb hdr; sb_init(&hdr); sb_printf(&hdr, "Authorization: Bearer %s\n", s->token);
    const char *saved = http_extra_headers; http_extra_headers = hdr.s;
    int status = 0;
    char *resp = http_request("DELETE", url.s, NULL, NULL, 0, 10000, &status, NULL);
    http_extra_headers = saved;
    int rc = (status == 200 || status == 204 || status == 404) ? 0 : -1;
    free(resp); sb_free(&url); sb_free(&hdr);
    return rc;
}
