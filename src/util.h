/* relay shared helpers: string buffer, JSON parser, sockets, tiny HTTP client. */
#ifndef RELAY_UTIL_H
#define RELAY_UTIL_H

#include <stddef.h>
#include <stdint.h>
#include <sys/types.h>

#define RELAY_VERSION "2.2.0"

void *xmalloc(size_t n);
void *xcalloc(size_t n, size_t sz);
void *xrealloc(void *p, size_t n);
char *xstrdup(const char *s);
char *xstrndup(const char *s, size_t n);

long long now_wall_ms(void);
long long now_mono_ms(void);

/* ---- string buffer ---- */
typedef struct sb {
    char *s;
    size_t len, cap;
} sb;

void sb_init(sb *b);
void sb_free(sb *b);
void sb_putc(sb *b, char c);
void sb_putn(sb *b, const char *p, size_t n);
void sb_puts(sb *b, const char *s);
void sb_printf(sb *b, const char *fmt, ...);
void sb_clear(sb *b);
void sb_json_str(sb *b, const char *s, size_t len); /* writes quoted escaped JSON string */

/* ---- JSON ---- */
typedef enum { J_NULL, J_BOOL, J_INT, J_NUM, J_STR, J_ARR, J_OBJ } jtype;
typedef struct jval jval;

jval *json_parse(const char *s);
void json_free(jval *v);
/* Serialize a parsed JSON value back to compact JSON text. */
void json_serialize(sb *b, const jval *v);
jtype j_type(const jval *v);
long long j_int(const jval *v, long long def);
const char *j_str(const jval *v, const char *def);
int j_bool(const jval *v, int def);
const jval *j_get(const jval *v, const char *key);
int j_len(const jval *v);
const jval *j_at(const jval *v, int i);

/* ---- sockets / HTTP ---- */
int sock_connect(const char *host, int port, int timeout_ms);
void sock_set_timeout(int fd, int timeout_ms);
int sock_write_all(int fd, const void *buf, size_t len);
/* Read one '\n'-terminated line (strips \r\n). Returns malloc'd string or NULL on EOF/err. */
char *sock_read_line(int fd, size_t maxlen);
/* Read until EOF. Returns malloc'd buffer, NUL-terminated; *len set. */
char *sock_read_all(int fd, size_t max_read, size_t *len);
/* Simple HTTP/1.1 client for http:// only. Returns malloc'd response body (NUL-terminated)
 * or NULL on transport failure. *status_out = HTTP status, *len_out = body length. */
char *http_request(const char *method, const char *url, const char *content_type,
                   const char *body, size_t body_len, int timeout_ms,
                   int *status_out, size_t *len_out);
/* Add common headers (newline separated "Name: value\n") to http_request. NULL = none. */
extern __thread const char *http_extra_headers;
char *url_encode(const char *s);
char *base64_encode(const unsigned char *data, size_t len);
unsigned char *base64_decode(const char *s, size_t *out_len);

/* SHA-256 of `data`, lowercase hex (65 bytes including NUL). */
void sha256_hex(const void *data, size_t len, char out[65]);

#endif
