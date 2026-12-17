#define _GNU_SOURCE
#include "httpc.h"
#include "tls.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int httpc_request(const httpc_opts *opts, const char *method, const char *url,
                  const char *content_type, const void *body, size_t body_len,
                  const char *extra_headers, int *status_out, char **resp_out, size_t *resp_len_out) {
    if (status_out) *status_out = 0;
    if (resp_out) *resp_out = NULL;
    if (resp_len_out) *resp_len_out = 0;
    if (strncmp(url, "https://", 8) != 0) return -1;
    const char *p = url + 8;
    const char *slash = strchr(p, '/');
    char *hostport; const char *path;
    if (slash) { hostport = xstrndup(p, (size_t)(slash - p)); path = slash; }
    else { hostport = xstrdup(p); path = "/"; }
    char *host = hostport; int port = 443;
    char *colon = strrchr(hostport, ':');
    if (colon) { *colon = 0; port = atoi(colon + 1); }
    tls_ctx *ctx = tls_ctx_client(opts->ca_file, opts->cert_file, opts->key_file);
    if (!ctx) { free(hostport); return -1; }
    int timeout = opts->timeout_ms > 0 ? opts->timeout_ms : 10000;
    tls_conn *c = tls_connect_host(ctx, host, port, opts->server_cn, timeout);
    if (!c) { tls_ctx_free(ctx); free(hostport); return -1; }
    sb req; sb_init(&req);
    sb_printf(&req, "%s %s HTTP/1.1\r\nHost: %s\r\nUser-Agent: relay/2.0\r\nConnection: close\r\n", method, path, host);
    if (extra_headers) {
        for (const char *q = extra_headers; *q; q++) {
            if (*q == '\n' && (q == extra_headers || q[-1] != '\r')) sb_puts(&req, "\r\n");
            else sb_putc(&req, *q);
        }
    }
    if (body && body_len > 0) {
        sb_printf(&req, "Content-Type: %s\r\nContent-Length: %zu\r\n", content_type ? content_type : "application/json", body_len);
    } else {
        sb_puts(&req, "Content-Length: 0\r\n");
    }
    sb_puts(&req, "\r\n");
    int ok = tls_write_all(c, req.s, req.len) == 0;
    if (ok && body && body_len > 0) ok = tls_write_all(c, body, body_len) == 0;
    sb_free(&req);
    free(hostport);
    tls_conn *keep = c;
    if (!ok) { tls_close(c); tls_ctx_free(ctx); return -1; }
    sb raw; sb_init(&raw);
    char buf[8192];
    for (;;) {
        ssize_t n = tls_read(keep, buf, sizeof(buf));
        if (n <= 0) break;
        if (raw.len + (size_t)n > 64u * 1024u * 1024u) { sb_free(&raw); tls_close(c); tls_ctx_free(ctx); return -1; }
        sb_putn(&raw, buf, (size_t)n);
    }
    tls_close(c);
    tls_ctx_free(ctx);
    int status = 0;
    if (raw.len > 5 && !strncmp(raw.s, "HTTP/", 5)) {
        const char *sp = strchr(raw.s, ' ');
        if (sp) status = atoi(sp + 1);
    }
    char *hend = strstr(raw.s, "\r\n\r\n");
    if (!hend) { sb_free(&raw); return -1; }
    size_t hdrlen = (size_t)(hend - raw.s) + 4;
    size_t blen = raw.len - hdrlen;
    char *out = xmalloc(blen + 1);
    memcpy(out, raw.s + hdrlen, blen); out[blen] = 0;
    sb_free(&raw);
    if (status_out) *status_out = status;
    if (resp_out) *resp_out = out; else free(out);
    if (resp_len_out) *resp_len_out = blen;
    return 0;
}
