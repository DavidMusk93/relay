/* oar storage backends: local filesystem and ostore (HTTP object store). */
#define _GNU_SOURCE
#include "oar_internal.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <sys/stat.h>
#include <sys/types.h>

oar_store *oar_store_new(const oar_store_ops *ops, void *ctx) {
    oar_store *s = xcalloc(1, sizeof(*s));
    s->ops = *ops; s->ctx = ctx;
    return s;
}
void oar_store_free(oar_store *s) {
    if (!s) return;
    if (s->ops.destroy) s->ops.destroy(s->ctx);
    free(s);
}

/* ---------------- file backend ---------------- */
typedef struct { char *dir; } file_ctx;

static int file_mkparents(const char *path) {
    char *p = xstrdup(path);
    for (char *q = p + 1; *q; q++) {
        if (*q == '/') { *q = 0; mkdir(p, 0755); *q = '/'; }
    }
    free(p);
    return 0;
}
static int file_put(void *vctx, const char *key, const void *data, size_t len) {
    file_ctx *c = vctx;
    sb path; sb_init(&path);
    sb_printf(&path, "%s/%s", c->dir, key);
    file_mkparents(path.s);
    sb tmp; sb_init(&tmp);
    sb_printf(&tmp, "%s.tmp.%d.%lld", path.s, (int)getpid(), now_mono_ms());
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
static int file_get(void *vctx, const char *key, void **out, size_t *out_len) {
    file_ctx *c = vctx;
    sb path; sb_init(&path);
    sb_printf(&path, "%s/%s", c->dir, key);
    FILE *f = fopen(path.s, "rb");
    sb_free(&path);
    if (!f) return errno == ENOENT ? 0 : -1;
    sb b; sb_init(&b);
    char buf[8192];
    for (;;) {
        size_t n = fread(buf, 1, sizeof(buf), f);
        if (n > 0) sb_putn(&b, buf, n);
        if (n < sizeof(buf)) { if (ferror(f)) { fclose(f); sb_free(&b); return -1; } break; }
    }
    fclose(f);
    *out = b.s; if (out_len) *out_len = b.len;
    return 1;
}
static int file_del(void *vctx, const char *key) {
    file_ctx *c = vctx;
    sb path; sb_init(&path);
    sb_printf(&path, "%s/%s", c->dir, key);
    int rc = unlink(path.s);
    sb_free(&path);
    return (rc == 0 || errno == ENOENT) ? 0 : -1;
}
static void file_destroy(void *vctx) {
    file_ctx *c = vctx;
    free(c->dir); free(c);
}
oar_store *oar_store_file(const char *dir) {
    file_ctx *c = xcalloc(1, sizeof(*c));
    c->dir = xstrdup(dir);
    char cmd[1024]; snprintf(cmd, sizeof(cmd), "mkdir -p '%s'", dir);
    if (system(cmd) != 0) { /* ignore; put creates parents */ }
    oar_store_ops ops = { file_put, file_get, file_del, file_destroy };
    return oar_store_new(&ops, c);
}

/* ---------------- ostore backend ---------------- */
typedef struct { char *base; char *token; char *prefix; } os_ctx;

static char *os_url(os_ctx *c, const char *key) {
    sb b; sb_init(&b);
    sb_printf(&b, "%s/api/files/%s/%s", c->base, c->prefix, key);
    return b.s;
}
static int os_put(void *vctx, const char *key, const void *data, size_t len) {
    os_ctx *c = vctx;
    char *url = os_url(c, key);
    sb hdr; sb_init(&hdr);
    sb_printf(&hdr, "Authorization: Bearer %s\n", c->token);
    const char *saved = http_extra_headers;
    http_extra_headers = hdr.s;
    int status = 0;
    char *resp = http_request("PUT", url, "application/octet-stream", data, len, 10000, &status, NULL);
    http_extra_headers = saved;
    int rc = (resp && status >= 200 && status < 300) ? 0 : -1;
    free(resp); free(url); sb_free(&hdr);
    return rc;
}
static int os_get(void *vctx, const char *key, void **out, size_t *out_len) {
    os_ctx *c = vctx;
    char *url = os_url(c, key);
    sb hdr; sb_init(&hdr);
    sb_printf(&hdr, "Authorization: Bearer %s\n", c->token);
    const char *saved = http_extra_headers;
    http_extra_headers = hdr.s;
    int status = 0; size_t len = 0;
    char *resp = http_request("GET", url, NULL, NULL, 0, 10000, &status, &len);
    http_extra_headers = saved;
    int rc;
    if (!resp) rc = -1;
    else if (status == 200) { *out = resp; if (out_len) *out_len = len; resp = NULL; rc = 1; }
    else if (status == 404) rc = 0;
    else rc = -1;
    free(resp); free(url); sb_free(&hdr);
    return rc;
}
static int os_del(void *vctx, const char *key) {
    os_ctx *c = vctx;
    char *url = os_url(c, key);
    sb hdr; sb_init(&hdr);
    sb_printf(&hdr, "Authorization: Bearer %s\n", c->token);
    const char *saved = http_extra_headers;
    http_extra_headers = hdr.s;
    int status = 0;
    char *resp = http_request("DELETE", url, NULL, NULL, 0, 10000, &status, NULL);
    http_extra_headers = saved;
    int rc = (status == 200 || status == 204 || status == 404) ? 0 : -1;
    free(resp); free(url); sb_free(&hdr);
    return rc;
}
static void os_destroy(void *vctx) {
    os_ctx *c = vctx;
    free(c->base); free(c->token); free(c->prefix); free(c);
}
oar_store *oar_store_ostore(const char *base_url, const char *token, const char *prefix) {
    os_ctx *c = xcalloc(1, sizeof(*c));
    c->base = xstrdup(base_url);
    c->token = xstrdup(token ? token : "");
    c->prefix = xstrdup(prefix ? prefix : "oar");
    oar_store_ops ops = { os_put, os_get, os_del, os_destroy };
    return oar_store_new(&ops, c);
}
