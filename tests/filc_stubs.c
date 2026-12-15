/* Fil-C validation links the pure-C mailbox model without the OpenSSL
 * transport; these stubs satisfy link-time symbols that Fil-C tests never call.
 * Real TLS transport is covered by the Zig release build + live mTLS tests. */
#include "tls.h"
#include "httpc.h"
#include <stddef.h>
#include <stdint.h>
tls_ctx *tls_ctx_server(const char *a, const char *b, const char *c) { (void)a; (void)b; (void)c; return NULL; }
tls_ctx *tls_ctx_client(const char *a, const char *b, const char *c) { (void)a; (void)b; (void)c; return NULL; }
void tls_ctx_free(tls_ctx *c) { (void)c; }
tls_conn *tls_accept(tls_ctx *c, int fd, char *cn, size_t n, int t) { (void)c; (void)fd; (void)cn; (void)n; (void)t; return NULL; }
tls_conn *tls_connect(tls_ctx *c, const char *h, int p, const char *e, int t) { (void)c; (void)h; (void)p; (void)e; (void)t; return NULL; }
ssize_t tls_read(tls_conn *c, void *b, size_t n) { (void)c; (void)b; (void)n; return -1; }
int tls_write_all(tls_conn *c, const void *b, size_t n) { (void)c; (void)b; (void)n; return -1; }
void tls_close(tls_conn *c) { (void)c; }
const char *tls_peer_cn(tls_conn *c) { (void)c; return ""; }
void tls_set_timeout(tls_conn *c, int t) { (void)c; (void)t; }
void tls_interrupt(tls_conn *c) { (void)c; }
int httpc_request(const httpc_opts *o, const char *m, const char *u, const char *ct, const void *b, size_t bl, const char *h, int *st, char **r, size_t *rl) {
    (void)o; (void)m; (void)u; (void)ct; (void)b; (void)bl; (void)h; (void)st; (void)r; (void)rl; return -1;
}
