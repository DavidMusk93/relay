/* Minimal HTTPS + mTLS HTTP/1.1 client (OpenSSL), Connection: close. */
#ifndef RELAY_HTTPC_H
#define RELAY_HTTPC_H
#include <stddef.h>

typedef struct httpc_opts {
    const char *ca_file;
    const char *cert_file;
    const char *key_file;
    const char *server_cn; /* expected peer CN; NULL = any valid chain */
    int timeout_ms;
} httpc_opts;

/* url must be https://host[:port]/path[?query]. Extra headers: "Name: value\n" lines or NULL.
 * Returns 0 on success (status_out, resp_out malloc'd NUL-terminated), -1 on transport error. */
int httpc_request(const httpc_opts *opts, const char *method, const char *url,
                  const char *content_type, const void *body, size_t body_len,
                  const char *extra_headers, int *status_out, char **resp_out, size_t *resp_len_out);
#endif
