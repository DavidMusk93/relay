#define _GNU_SOURCE
#include "tls.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <arpa/inet.h>
#include <sys/socket.h>
#include <openssl/ssl.h>
#include <openssl/err.h>
#include <openssl/x509.h>
#include <openssl/x509v3.h>

struct tls_ctx { SSL_CTX *ctx; };
struct tls_conn { SSL *ssl; char cn[256]; };

static void tls_err_print(const char *where) {
    unsigned long e = ERR_get_error();
    if (e) {
        char buf[256];
        ERR_error_string_n(e, buf, sizeof(buf));
        fprintf(stderr, "[tls] %s: %s\n", where, buf);
    }
}
static tls_ctx *make_ctx(int server, const char *ca, const char *cert, const char *key) {
    SSL_CTX *c = server ? SSL_CTX_new(TLS_server_method()) : SSL_CTX_new(TLS_client_method());
    if (!c) return NULL;
    SSL_CTX_set_min_proto_version(c, TLS1_2_VERSION);
    if (ca && SSL_CTX_load_verify_locations(c, ca, NULL) != 1) { tls_err_print("load ca"); SSL_CTX_free(c); return NULL; }
    if (cert && SSL_CTX_use_certificate_chain_file(c, cert) != 1) { tls_err_print("use cert"); SSL_CTX_free(c); return NULL; }
    if (key && SSL_CTX_use_PrivateKey_file(c, key, SSL_FILETYPE_PEM) != 1) { tls_err_print("use key"); SSL_CTX_free(c); return NULL; }
    if (cert && key && SSL_CTX_check_private_key(c) != 1) { tls_err_print("check key"); SSL_CTX_free(c); return NULL; }
    if (server) {
        SSL_CTX_set_verify(c, SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT, NULL);
        SSL_CTX_set_options(c, SSL_OP_NO_COMPRESSION);
    } else {
        SSL_CTX_set_verify(c, SSL_VERIFY_PEER, NULL);
    }
    tls_ctx *t = xcalloc(1, sizeof(*t));
    t->ctx = c;
    return t;
}
tls_ctx *tls_ctx_server(const char *ca, const char *cert, const char *key) { return make_ctx(1, ca, cert, key); }
tls_ctx *tls_ctx_client(const char *ca, const char *cert, const char *key) { return make_ctx(0, ca, cert, key); }
void tls_ctx_free(tls_ctx *t) { if (t) { SSL_CTX_free(t->ctx); free(t); } }

static const char *peer_cn_of(SSL *ssl, char *out, size_t n) {
    X509 *cert = SSL_get_peer_certificate(ssl);
    if (!cert) return "";
    X509_NAME *name = X509_get_subject_name(cert);
    int ok = X509_NAME_get_text_by_NID(name, NID_commonName, out, (int)n);
    X509_free(cert);
    if (ok < 0) { out[0] = 0; return ""; }
    return out;
}
tls_conn *tls_accept(tls_ctx *ctx, int fd, char *cn_out, size_t cn_len, int timeout_ms) {
    if (timeout_ms > 0) sock_set_timeout(fd, timeout_ms);
    SSL *ssl = SSL_new(ctx->ctx);
    if (!ssl) return NULL;
    SSL_set_fd(ssl, fd);
    if (SSL_accept(ssl) != 1) { tls_err_print("accept"); SSL_free(ssl); return NULL; }
    if (SSL_get_verify_result(ssl) != X509_V_OK) { tls_err_print("verify"); SSL_free(ssl); return NULL; }
    tls_conn *c = xcalloc(1, sizeof(*c));
    c->ssl = ssl;
    peer_cn_of(ssl, c->cn, sizeof(c->cn));
    if (cn_out) snprintf(cn_out, cn_len, "%s", c->cn);
    return c;
}
static int is_ip_literal(const char *host) {
    unsigned char buf[16];
    return inet_pton(AF_INET, host, buf) == 1 || inet_pton(AF_INET6, host, buf) == 1;
}

/* One connect path; `verify_host` adds name verification on top of chain + CN. */
static tls_conn *connect_common(tls_ctx *ctx, const char *host, int port, const char *expected_cn,
                                int timeout_ms, int verify_host) {
    int fd = sock_connect(host, port, timeout_ms);
    if (fd < 0) return NULL;
    sock_set_timeout(fd, timeout_ms);
    SSL *ssl = SSL_new(ctx->ctx);
    if (!ssl) { close(fd); return NULL; }
    SSL_set_fd(ssl, fd);
    if (host[0]) SSL_set_tlsext_host_name(ssl, host);
    if (verify_host && host[0]) {
        /* A name that resolves to the wrong host is a different failure than a
         * certificate that does not cover the name; both must stop the connect. */
        X509_VERIFY_PARAM *p = SSL_get0_param(ssl);
        X509_VERIFY_PARAM_set_hostflags(p, X509_CHECK_FLAG_NO_PARTIAL_WILDCARDS);
        int ok = is_ip_literal(host) ? X509_VERIFY_PARAM_set1_ip_asc(p, host)
                                     : X509_VERIFY_PARAM_set1_host(p, host, 0);
        if (ok != 1) {
            fprintf(stderr, "[tls] cannot set expected host '%s'\n", host);
            SSL_free(ssl); close(fd); return NULL;
        }
    }
    if (SSL_connect(ssl) != 1) { tls_err_print("connect"); SSL_free(ssl); close(fd); return NULL; }
    if (SSL_get_verify_result(ssl) != X509_V_OK) { tls_err_print("verify"); SSL_free(ssl); close(fd); return NULL; }
    tls_conn *c = xcalloc(1, sizeof(*c));
    c->ssl = ssl;
    peer_cn_of(ssl, c->cn, sizeof(c->cn));
    if (expected_cn && strcmp(c->cn, expected_cn) != 0) {
        fprintf(stderr, "[tls] expected peer CN '%s', got '%s'\n", expected_cn, c->cn);
        tls_close(c);
        return NULL;
    }
    return c;
}

tls_conn *tls_connect(tls_ctx *ctx, const char *host, int port, const char *expected_cn, int timeout_ms) {
    return connect_common(ctx, host, port, expected_cn, timeout_ms, 0);
}

tls_conn *tls_connect_host(tls_ctx *ctx, const char *host, int port, const char *expected_cn, int timeout_ms) {
    return connect_common(ctx, host, port, expected_cn, timeout_ms, 1);
}
ssize_t tls_read(tls_conn *c, void *buf, size_t len) {
    int n = SSL_read(c->ssl, buf, (int)len);
    if (n > 0) return n;
    int e = SSL_get_error(c->ssl, n);
    if (e == SSL_ERROR_ZERO_RETURN) return 0;
    return -1;
}
int tls_write_all(tls_conn *c, const void *buf, size_t len) {
    const char *p = buf;
    while (len > 0) {
        int n = SSL_write(c->ssl, p, (int)(len > 16384 ? 16384 : len));
        if (n <= 0) return -1;
        p += n; len -= (size_t)n;
    }
    return 0;
}
void tls_close(tls_conn *c) {
    if (!c) return;
    if (c->ssl) {
        SSL_shutdown(c->ssl);
        int fd = SSL_get_fd(c->ssl);
        SSL_free(c->ssl);
        if (fd >= 0) close(fd);
    }
    free(c);
}
const char *tls_peer_cn(tls_conn *c) { return c ? c->cn : ""; }
void tls_interrupt(tls_conn *c) {
    if (!c || !c->ssl) return;
    int fd = SSL_get_fd(c->ssl);
    if (fd >= 0) shutdown(fd, SHUT_RDWR);
}
void tls_set_timeout(tls_conn *c, int timeout_ms) {
    if (!c || !c->ssl) return;
    int fd = SSL_get_fd(c->ssl);
    if (fd >= 0) sock_set_timeout(fd, timeout_ms);
}
