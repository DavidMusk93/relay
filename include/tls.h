/* OpenSSL helpers: mTLS contexts, server accept with peer CN, client connect. */
#ifndef RELAY_TLS_H
#define RELAY_TLS_H
#include <stddef.h>
#include <sys/types.h>

typedef struct tls_ctx tls_ctx;
typedef struct tls_conn tls_conn;

tls_ctx *tls_ctx_server(const char *ca_file, const char *cert_file, const char *key_file);
tls_ctx *tls_ctx_client(const char *ca_file, const char *cert_file, const char *key_file);
void tls_ctx_free(tls_ctx *ctx);

/* Accepts a TLS connection on an established TCP fd and verifies the client
 * certificate chain. On success copies peer CN into cn_out. */
tls_conn *tls_accept(tls_ctx *ctx, int fd, char *cn_out, size_t cn_len, int timeout_ms);
/* Connects to host:port with mTLS; verifies chain + expected_cn (NULL = any). */
tls_conn *tls_connect(tls_ctx *ctx, const char *host, int port, const char *expected_cn, int timeout_ms);
/* Same, plus the certificate must cover `host` (DNS SAN, or IP SAN for a
 * literal address). Use this for every client that talks to a named service. */
tls_conn *tls_connect_host(tls_ctx *ctx, const char *host, int port, const char *expected_cn, int timeout_ms);
ssize_t tls_read(tls_conn *c, void *buf, size_t len);
int tls_write_all(tls_conn *c, const void *buf, size_t len);
void tls_close(tls_conn *c);
const char *tls_peer_cn(tls_conn *c);
void tls_set_timeout(tls_conn *c, int timeout_ms);
/* Cross-thread interrupt: shutdown underlying fd (unblocks read/write). */
void tls_interrupt(tls_conn *c);
#endif
