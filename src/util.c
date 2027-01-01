#define _GNU_SOURCE
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
#include <ctype.h>
#include <time.h>
#include <errno.h>
#include <unistd.h>
#include <fcntl.h>
#include <poll.h>
#include <netdb.h>
#include <sys/socket.h>
#include <arpa/inet.h>

__thread const char *http_extra_headers = NULL;

void *xmalloc(size_t n) { void *p = malloc(n ? n : 1); if (!p) { fprintf(stderr, "oom\n"); abort(); } return p; }
void *xcalloc(size_t n, size_t sz) { void *p = calloc(n ? n : 1, sz ? sz : 1); if (!p) { fprintf(stderr, "oom\n"); abort(); } return p; }
void *xrealloc(void *p, size_t n) { void *q = realloc(p, n ? n : 1); if (!q) { fprintf(stderr, "oom\n"); abort(); } return q; }
char *xstrdup(const char *s) { size_t n = strlen(s ? s : ""); char *p = xmalloc(n + 1); if (s) memcpy(p, s, n); p[n] = 0; return p; }
char *xstrndup(const char *s, size_t n) { char *p = xmalloc(n + 1); memcpy(p, s, n); p[n] = 0; return p; }

long long now_wall_ms(void) {
    struct timespec ts; clock_gettime(CLOCK_REALTIME, &ts);
    return (long long)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}
long long now_mono_ms(void) {
    struct timespec ts; clock_gettime(CLOCK_MONOTONIC, &ts);
    return (long long)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

/* ---------------- sb ---------------- */
void sb_init(sb *b) { b->cap = 64; b->len = 0; b->s = xmalloc(b->cap); b->s[0] = 0; }
void sb_free(sb *b) { free(b->s); b->s = NULL; b->len = b->cap = 0; }
void sb_clear(sb *b) { b->len = 0; if (b->s) b->s[0] = 0; }
static void sb_reserve(sb *b, size_t extra) {
    if (b->len + extra + 1 <= b->cap) return;
    while (b->len + extra + 1 > b->cap) b->cap *= 2;
    b->s = xrealloc(b->s, b->cap);
}
void sb_putn(sb *b, const char *p, size_t n) { sb_reserve(b, n); memcpy(b->s + b->len, p, n); b->len += n; b->s[b->len] = 0; }
void sb_putc(sb *b, char c) { sb_reserve(b, 1); b->s[b->len++] = c; b->s[b->len] = 0; }
void sb_puts(sb *b, const char *s) { if (s) sb_putn(b, s, strlen(s)); }
void sb_printf(sb *b, const char *fmt, ...) {
    va_list ap, ap2; va_start(ap, fmt); va_copy(ap2, ap);
    int n = vsnprintf(NULL, 0, fmt, ap); va_end(ap);
    if (n < 0) { va_end(ap2); return; }
    sb_reserve(b, (size_t)n);
    vsnprintf(b->s + b->len, (size_t)n + 1, fmt, ap2); va_end(ap2);
    b->len += (size_t)n;
}
void sb_json_str(sb *b, const char *s, size_t len) {
    static const char hex[] = "0123456789abcdef";
    sb_putc(b, '"');
    size_t i = 0;
    while (i < len) {
        size_t start = i;
        while (i < len) {
            unsigned char c = (unsigned char)s[i];
            if (c < 0x20 || c == '"' || c == '\\') break;
            i++;
        }
        if (i > start) sb_putn(b, s + start, i - start);
        if (i >= len) break;
        unsigned char c = (unsigned char)s[i++];
        switch (c) {
        case '"': sb_putn(b, "\\\"", 2); break;
        case '\\': sb_putn(b, "\\\\", 2); break;
        case '\n': sb_putn(b, "\\n", 2); break;
        case '\r': sb_putn(b, "\\r", 2); break;
        case '\t': sb_putn(b, "\\t", 2); break;
        case '\b': sb_putn(b, "\\b", 2); break;
        case '\f': sb_putn(b, "\\f", 2); break;
        default: {
            char esc[6] = { '\\', 'u', '0', '0', 0, 0 };
            esc[4] = hex[c >> 4];
            esc[5] = hex[c & 15];
            sb_putn(b, esc, 6);
            break;
        }
        }
    }
    sb_putc(b, '"');
}

/* ---------------- JSON parser ---------------- */
struct jval {
    jtype type;
    union {
        int b;
        long long i;
        double d;
        struct { char *s; size_t len; } str;
        struct { jval **items; int n, cap; } arr;
        struct { char **keys; jval **vals; int n, cap; } obj;
    } u;
};

typedef struct { const char *p; int depth; } jp;

static void jp_ws(jp *p) { while (*p->p == ' ' || *p->p == '\t' || *p->p == '\n' || *p->p == '\r') p->p++; }
static jval *jp_value(jp *p);
static void jval_free_inner(jval *v) {
    if (!v) return;
    if (v->type == J_STR) free(v->u.str.s);
    else if (v->type == J_ARR) { for (int i = 0; i < v->u.arr.n; i++) jval_free_inner(v->u.arr.items[i]); free(v->u.arr.items); }
    else if (v->type == J_OBJ) {
        for (int i = 0; i < v->u.obj.n; i++) { free(v->u.obj.keys[i]); jval_free_inner(v->u.obj.vals[i]); }
        free(v->u.obj.keys); free(v->u.obj.vals);
    }
    free(v);
}
static int hexval(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}
static int jp_hex4(jp *p, unsigned *out) {
    unsigned v = 0;
    for (int i = 0; i < 4; i++) {
        int h = hexval(p->p[i]); if (h < 0) return -1;
        v = (v << 4) | (unsigned)h;
    }
    p->p += 4; *out = v; return 0;
}
static char *jp_string(jp *p, size_t *len_out) {
    if (*p->p != '"') return NULL;
    p->p++;
    sb b; sb_init(&b);
    while (*p->p && *p->p != '"') {
        unsigned char c = (unsigned char)*p->p++;
        if (c == '\\') {
            char e = *p->p++;
            switch (e) {
            case '"': sb_putc(&b, '"'); break;
            case '\\': sb_putc(&b, '\\'); break;
            case '/': sb_putc(&b, '/'); break;
            case 'b': sb_putc(&b, '\b'); break;
            case 'f': sb_putc(&b, '\f'); break;
            case 'n': sb_putc(&b, '\n'); break;
            case 'r': sb_putc(&b, '\r'); break;
            case 't': sb_putc(&b, '\t'); break;
            case 'u': {
                unsigned cp;
                if (jp_hex4(p, &cp)) { sb_free(&b); return NULL; }
                if (cp >= 0xD800 && cp <= 0xDBFF && p->p[0] == '\\' && p->p[1] == 'u') {
                    jp p2 = *p; p2.p += 2; unsigned lo;
                    if (jp_hex4(&p2, &lo) == 0 && lo >= 0xDC00 && lo <= 0xDFFF) {
                        cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                        p->p = p2.p;
                    }
                }
                if (cp == 0) cp = ' ';
                if (cp < 0x80) sb_putc(&b, (char)cp);
                else if (cp < 0x800) { sb_putc(&b, (char)(0xC0 | (cp >> 6))); sb_putc(&b, (char)(0x80 | (cp & 0x3F))); }
                else if (cp < 0x10000) { sb_putc(&b, (char)(0xE0 | (cp >> 12))); sb_putc(&b, (char)(0x80 | ((cp >> 6) & 0x3F))); sb_putc(&b, (char)(0x80 | (cp & 0x3F))); }
                else { sb_putc(&b, (char)(0xF0 | (cp >> 18))); sb_putc(&b, (char)(0x80 | ((cp >> 12) & 0x3F))); sb_putc(&b, (char)(0x80 | ((cp >> 6) & 0x3F))); sb_putc(&b, (char)(0x80 | (cp & 0x3F))); }
                break;
            }
            default: sb_free(&b); return NULL;
            }
        } else {
            sb_putc(&b, (char)c);
        }
    }
    if (*p->p != '"') { sb_free(&b); return NULL; }
    p->p++;
    if (len_out) *len_out = b.len;
    return b.s;
}
static jval *jp_value(jp *p) {
    jp_ws(p);
    if (p->depth > 64) return NULL;
    char c = *p->p;
    if (c == '"') {
        size_t n = 0; char *s = jp_string(p, &n);
        if (!s) return NULL;
        jval *v = xcalloc(1, sizeof(*v)); v->type = J_STR; v->u.str.s = s; v->u.str.len = n; return v;
    }
    if (c == '{') {
        p->p++; p->depth++;
        jval *v = xcalloc(1, sizeof(*v)); v->type = J_OBJ;
        jp_ws(p);
        if (*p->p == '}') { p->p++; p->depth--; return v; }
        for (;;) {
            jp_ws(p);
            size_t klen = 0; char *k = jp_string(p, &klen);
            if (!k) { jval_free_inner(v); p->depth--; return NULL; }
            jp_ws(p);
            if (*p->p != ':') { free(k); jval_free_inner(v); p->depth--; return NULL; }
            p->p++;
            jval *val = jp_value(p);
            if (!val) { free(k); jval_free_inner(v); p->depth--; return NULL; }
            if (v->u.obj.n == v->u.obj.cap) {
                v->u.obj.cap = v->u.obj.cap ? v->u.obj.cap * 2 : 8;
                v->u.obj.keys = xrealloc(v->u.obj.keys, sizeof(char *) * (size_t)v->u.obj.cap);
                v->u.obj.vals = xrealloc(v->u.obj.vals, sizeof(jval *) * (size_t)v->u.obj.cap);
            }
            v->u.obj.keys[v->u.obj.n] = k; v->u.obj.vals[v->u.obj.n] = val; v->u.obj.n++;
            jp_ws(p);
            if (*p->p == ',') { p->p++; continue; }
            if (*p->p == '}') { p->p++; p->depth--; return v; }
            jval_free_inner(v); p->depth--; return NULL;
        }
    }
    if (c == '[') {
        p->p++; p->depth++;
        jval *v = xcalloc(1, sizeof(*v)); v->type = J_ARR;
        jp_ws(p);
        if (*p->p == ']') { p->p++; p->depth--; return v; }
        for (;;) {
            jval *item = jp_value(p);
            if (!item) { jval_free_inner(v); p->depth--; return NULL; }
            if (v->u.arr.n == v->u.arr.cap) {
                v->u.arr.cap = v->u.arr.cap ? v->u.arr.cap * 2 : 8;
                v->u.arr.items = xrealloc(v->u.arr.items, sizeof(jval *) * (size_t)v->u.arr.cap);
            }
            v->u.arr.items[v->u.arr.n++] = item;
            jp_ws(p);
            if (*p->p == ',') { p->p++; continue; }
            if (*p->p == ']') { p->p++; p->depth--; return v; }
            jval_free_inner(v); p->depth--; return NULL;
        }
    }
    if (!strncmp(p->p, "true", 4)) { p->p += 4; jval *v = xcalloc(1, sizeof(*v)); v->type = J_BOOL; v->u.b = 1; return v; }
    if (!strncmp(p->p, "false", 5)) { p->p += 5; jval *v = xcalloc(1, sizeof(*v)); v->type = J_BOOL; v->u.b = 0; return v; }
    if (!strncmp(p->p, "null", 4)) { p->p += 4; jval *v = xcalloc(1, sizeof(*v)); v->type = J_NULL; return v; }
    if (c == '-' || (c >= '0' && c <= '9')) {
        const char *start = p->p;
        if (*p->p == '-') p->p++;
        while (*p->p >= '0' && *p->p <= '9') p->p++;
        int is_float = 0;
        if (*p->p == '.') { is_float = 1; p->p++; while (*p->p >= '0' && *p->p <= '9') p->p++; }
        if (*p->p == 'e' || *p->p == 'E') { is_float = 1; p->p++; if (*p->p == '+' || *p->p == '-') p->p++; while (*p->p >= '0' && *p->p <= '9') p->p++; }
        char *end = NULL;
        jval *v = xcalloc(1, sizeof(*v));
        if (is_float) { v->type = J_NUM; v->u.d = strtod(start, &end); }
        else { v->type = J_INT; v->u.i = strtoll(start, &end, 10); }
        if (end != p->p) { free(v); return NULL; }
        return v;
    }
    return NULL;
}
jval *json_parse(const char *s) {
    if (!s) return NULL;
    jp p = { s, 0 };
    jval *v = jp_value(&p);
    if (!v) return NULL;
    jp_ws(&p);
    if (*p.p != 0) { jval_free_inner(v); return NULL; }
    return v;
}
void json_free(jval *v) { jval_free_inner(v); }
void json_serialize(sb *b, const jval *v) {
    if (!v) { sb_puts(b, "null"); return; }
    switch (v->type) {
    case J_NULL: sb_puts(b, "null"); break;
    case J_BOOL: sb_puts(b, v->u.b ? "true" : "false"); break;
    case J_INT: sb_printf(b, "%lld", v->u.i); break;
    case J_NUM: sb_printf(b, "%.17g", v->u.d); break;
    case J_STR: sb_json_str(b, v->u.str.s, v->u.str.len); break;
    case J_ARR:
        sb_putc(b, '[');
        for (int i = 0; i < v->u.arr.n; i++) {
            if (i) sb_putc(b, ',');
            json_serialize(b, v->u.arr.items[i]);
        }
        sb_putc(b, ']');
        break;
    case J_OBJ:
        sb_putc(b, '{');
        for (int i = 0; i < v->u.obj.n; i++) {
            if (i) sb_putc(b, ',');
            sb_json_str(b, v->u.obj.keys[i], strlen(v->u.obj.keys[i]));
            sb_putc(b, ':');
            json_serialize(b, v->u.obj.vals[i]);
        }
        sb_putc(b, '}');
        break;
    }
}
jtype j_type(const jval *v) { return v ? v->type : J_NULL; }
long long j_int(const jval *v, long long def) {
    if (!v) return def;
    if (v->type == J_INT) return v->u.i;
    if (v->type == J_NUM) return (long long)v->u.d;
    return def;
}
const char *j_str(const jval *v, const char *def) { return (v && v->type == J_STR) ? v->u.str.s : def; }
int j_bool(const jval *v, int def) {
    if (!v) return def;
    if (v->type == J_BOOL) return v->u.b;
    if (v->type == J_INT) return v->u.i != 0;
    return def;
}
const jval *j_get(const jval *v, const char *key) {
    if (!v || v->type != J_OBJ) return NULL;
    for (int i = 0; i < v->u.obj.n; i++) if (!strcmp(v->u.obj.keys[i], key)) return v->u.obj.vals[i];
    return NULL;
}
int j_len(const jval *v) {
    if (!v) return 0;
    if (v->type == J_ARR) return v->u.arr.n;
    if (v->type == J_OBJ) return v->u.obj.n;
    if (v->type == J_STR) return (int)v->u.str.len;
    return 0;
}
const jval *j_at(const jval *v, int i) {
    if (!v || v->type != J_ARR || i < 0 || i >= v->u.arr.n) return NULL;
    return v->u.arr.items[i];
}

/* ---------------- sockets ---------------- */
int sock_connect(const char *host, int port, int timeout_ms) {
    char portstr[16]; snprintf(portstr, sizeof(portstr), "%d", port);
    struct addrinfo hints, *res = NULL;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_UNSPEC; hints.ai_socktype = SOCK_STREAM;
    if (getaddrinfo(host, portstr, &hints, &res) != 0 || !res) return -1;
    int fd = -1;
    for (struct addrinfo *ai = res; ai; ai = ai->ai_next) {
        int s = socket(ai->ai_family, ai->ai_socktype, ai->ai_protocol);
        if (s < 0) continue;
        int fl = fcntl(s, F_GETFL, 0);
        fcntl(s, F_SETFL, fl | O_NONBLOCK);
        int rc = connect(s, ai->ai_addr, ai->ai_addrlen);
        if (rc < 0 && errno == EINPROGRESS) {
            struct pollfd pfd = { .fd = s, .events = POLLOUT };
            rc = poll(&pfd, 1, timeout_ms);
            if (rc > 0) {
                int soerr = 0; socklen_t sl = sizeof(soerr);
                getsockopt(s, SOL_SOCKET, SO_ERROR, &soerr, &sl);
                rc = soerr == 0 ? 0 : -1;
            } else rc = -1;
        }
        if (rc == 0) { fcntl(s, F_SETFL, fl); fd = s; break; }
        close(s);
    }
    freeaddrinfo(res);
    if (fd >= 0) sock_set_timeout(fd, timeout_ms);
    return fd;
}
void sock_set_timeout(int fd, int timeout_ms) {
    struct timeval tv;
    tv.tv_sec = timeout_ms / 1000; tv.tv_usec = (timeout_ms % 1000) * 1000;
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));
}
int sock_write_all(int fd, const void *buf, size_t len) {
    const char *p = buf;
    while (len > 0) {
        ssize_t n = send(fd, p, len, MSG_NOSIGNAL);
        if (n <= 0) { if (n < 0 && errno == EINTR) continue; return -1; }
        p += n; len -= (size_t)n;
    }
    return 0;
}
char *sock_read_line(int fd, size_t maxlen) {
    sb b; sb_init(&b);
    char c;
    while (b.len < maxlen) {
        ssize_t n = recv(fd, &c, 1, 0);
        if (n == 0) break;
        if (n < 0) { if (errno == EINTR) continue; sb_free(&b); return NULL; }
        if (c == '\n') break;
        sb_putc(&b, c);
    }
    if (b.len == 0) { sb_free(&b); return NULL; }
    if (b.len && b.s[b.len - 1] == '\r') { b.s[--b.len] = 0; }
    return b.s;
}
char *sock_read_all(int fd, size_t max_read, size_t *len) {
    sb b; sb_init(&b);
    char buf[8192];
    for (;;) {
        ssize_t n = recv(fd, buf, sizeof(buf), 0);
        if (n == 0) break;
        if (n < 0) { if (errno == EINTR) continue; sb_free(&b); return NULL; }
        if (b.len + (size_t)n > max_read) { sb_free(&b); return NULL; }
        sb_putn(&b, buf, (size_t)n);
    }
    if (len) *len = b.len;
    return b.s;
}

char *url_encode(const char *s) {
    sb b; sb_init(&b);
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        if (isalnum(*p) || *p == '-' || *p == '_' || *p == '.' || *p == '~' || *p == '/') sb_putc(&b, (char)*p);
        else sb_printf(&b, "%%%02X", *p);
    }
    return b.s;
}

char *http_request(const char *method, const char *url, const char *content_type,
                   const char *body, size_t body_len, int timeout_ms,
                   int *status_out, size_t *len_out) {
    if (status_out) *status_out = 0;
    if (len_out) *len_out = 0;
    if (strncmp(url, "http://", 7) != 0) return NULL;
    const char *p = url + 7;
    const char *slash = strchr(p, '/');
    char *hostport; const char *path;
    if (slash) { hostport = xstrndup(p, (size_t)(slash - p)); path = slash; }
    else { hostport = xstrdup(p); path = "/"; }
    char *host = hostport; int port = 80;
    char *colon = strrchr(hostport, ':');
    if (colon) { *colon = 0; port = atoi(colon + 1); }
    int fd = sock_connect(host, port, timeout_ms);
    if (fd < 0) { free(hostport); return NULL; }
    sb req; sb_init(&req);
    sb_printf(&req, "%s %s HTTP/1.1\r\nHost: %s\r\nUser-Agent: relay/1.0\r\nConnection: close\r\n",
              method, path, host);
    if (http_extra_headers) {
        for (const char *q = http_extra_headers; *q; q++) {
            if (*q == '\n' && (q == http_extra_headers || q[-1] != '\r')) sb_puts(&req, "\r\n");
            else sb_putc(&req, *q);
        }
    }
    if (body && body_len > 0) {
        sb_printf(&req, "Content-Type: %s\r\nContent-Length: %zu\r\n", content_type ? content_type : "application/octet-stream", body_len);
    } else if (content_type) {
        sb_printf(&req, "Content-Type: %s\r\nContent-Length: 0\r\n", content_type);
    } else {
        sb_puts(&req, "Content-Length: 0\r\n");
    }
    sb_puts(&req, "\r\n");
    int ok = sock_write_all(fd, req.s, req.len) == 0;
    if (ok && body && body_len > 0) ok = sock_write_all(fd, body, body_len) == 0;
    sb_free(&req);
    free(hostport);
    if (!ok) { close(fd); return NULL; }
    size_t rawlen = 0;
    char *raw = sock_read_all(fd, 256u * 1024 * 1024, &rawlen);
    close(fd);
    if (!raw) return NULL;
    /* parse status line */
    int status = 0;
    if (strncmp(raw, "HTTP/", 5) == 0) {
        const char *sp = strchr(raw, ' ');
        if (sp) status = atoi(sp + 1);
    }
    char *hdr_end = strstr(raw, "\r\n\r\n");
    if (!hdr_end) { free(raw); return NULL; }
    char *bstart = hdr_end + 4;
    size_t blen = rawlen - (size_t)(bstart - raw);
    char *out = xmalloc(blen + 1);
    memcpy(out, bstart, blen); out[blen] = 0;
    free(raw);
    if (status_out) *status_out = status;
    if (len_out) *len_out = blen;
    return out;
}

/* ---------------- base64 ---------------- */
static const char b64t[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
char *base64_encode(const unsigned char *data, size_t len) {
    size_t olen = ((len + 2) / 3) * 4;
    char *out = xmalloc(olen + 1);
    size_t j = 0;
    for (size_t i = 0; i < len; i += 3) {
        unsigned v = (unsigned)data[i] << 16;
        if (i + 1 < len) v |= (unsigned)data[i + 1] << 8;
        if (i + 2 < len) v |= (unsigned)data[i + 2];
        out[j++] = b64t[(v >> 18) & 63];
        out[j++] = b64t[(v >> 12) & 63];
        out[j++] = (i + 1 < len) ? b64t[(v >> 6) & 63] : '=';
        out[j++] = (i + 2 < len) ? b64t[v & 63] : '=';
        (void)olen;
    }
    out[j] = 0;
    return out;
}
unsigned char *base64_decode(const char *s, size_t *out_len) {
    size_t n = strlen(s);
    if (n % 4) return NULL;
    unsigned char *out = xmalloc(n / 4 * 3 + 1);
    size_t j = 0;
    int vals[4];
    for (size_t i = 0; i < n; i += 4) {
        for (int k = 0; k < 4; k++) {
            char c = s[i + k];
            if (c == '=') vals[k] = -1;
            else {
                const char *q = strchr(b64t, c);
                if (!q || c == 0) { free(out); return NULL; }
                vals[k] = (int)(q - b64t);
            }
        }
        unsigned v = ((unsigned)vals[0] << 18);
        if (vals[1] >= 0) v |= (unsigned)vals[1] << 12;
        if (vals[2] >= 0) v |= (unsigned)vals[2] << 6;
        if (vals[3] >= 0) v |= (unsigned)vals[3];
        out[j++] = (unsigned char)((v >> 16) & 0xFF);
        if (vals[2] >= 0) out[j++] = (unsigned char)((v >> 8) & 0xFF);
        if (vals[3] >= 0) out[j++] = (unsigned char)(v & 0xFF);
    }
    if (out_len) *out_len = j;
    return out;
}

/* ---- SHA-256 (self-contained so the Fil-C gate needs no OpenSSL) ---- */
typedef struct { uint32_t h[8]; uint64_t bits; unsigned char buf[64]; size_t n; } sha256_ctx;
static const uint32_t sha256_k[64] = {
    0x428a2f98u,0x71374491u,0xb5c0fbcfu,0xe9b5dba5u,0x3956c25bu,0x59f111f1u,0x923f82a4u,0xab1c5ed5u,
    0xd807aa98u,0x12835b01u,0x243185beu,0x550c7dc3u,0x72be5d74u,0x80deb1feu,0x9bdc06a7u,0xc19bf174u,
    0xe49b69c1u,0xefbe4786u,0x0fc19dc6u,0x240ca1ccu,0x2de92c6fu,0x4a7484aau,0x5cb0a9dcu,0x76f988dau,
    0x983e5152u,0xa831c66du,0xb00327c8u,0xbf597fc7u,0xc6e00bf3u,0xd5a79147u,0x06ca6351u,0x14292967u,
    0x27b70a85u,0x2e1b2138u,0x4d2c6dfcu,0x53380d13u,0x650a7354u,0x766a0abbu,0x81c2c92eu,0x92722c85u,
    0xa2bfe8a1u,0xa81a664bu,0xc24b8b70u,0xc76c51a3u,0xd192e819u,0xd6990624u,0xf40e3585u,0x106aa070u,
    0x19a4c116u,0x1e376c08u,0x2748774cu,0x34b0bcb5u,0x391c0cb3u,0x4ed8aa4au,0x5b9cca4fu,0x682e6ff3u,
    0x748f82eeu,0x78a5636fu,0x84c87814u,0x8cc70208u,0x90befffau,0xa4506cebu,0xbef9a3f7u,0xc67178f2u
};
static uint32_t sha_rotr(uint32_t x, unsigned n) { return (x >> n) | (x << (32 - n)); }
static void sha256_block(sha256_ctx *c, const unsigned char *p) {
    uint32_t w[64];
    for (int i = 0; i < 16; i++) {
        w[i] = ((uint32_t)p[i*4] << 24) | ((uint32_t)p[i*4+1] << 16)
             | ((uint32_t)p[i*4+2] << 8) | (uint32_t)p[i*4+3];
    }
    for (int i = 16; i < 64; i++) {
        uint32_t s0 = sha_rotr(w[i-15], 7) ^ sha_rotr(w[i-15], 18) ^ (w[i-15] >> 3);
        uint32_t s1 = sha_rotr(w[i-2], 17) ^ sha_rotr(w[i-2], 19) ^ (w[i-2] >> 10);
        w[i] = w[i-16] + s0 + w[i-7] + s1;
    }
    uint32_t a=c->h[0], b=c->h[1], cc=c->h[2], d=c->h[3], e=c->h[4], f=c->h[5], g=c->h[6], h=c->h[7];
    for (int i = 0; i < 64; i++) {
        uint32_t S1 = sha_rotr(e, 6) ^ sha_rotr(e, 11) ^ sha_rotr(e, 25);
        uint32_t ch = (e & f) ^ (~e & g);
        uint32_t t1 = h + S1 + ch + sha256_k[i] + w[i];
        uint32_t S0 = sha_rotr(a, 2) ^ sha_rotr(a, 13) ^ sha_rotr(a, 22);
        uint32_t maj = (a & b) ^ (a & cc) ^ (b & cc);
        uint32_t t2 = S0 + maj;
        h = g; g = f; f = e; e = d + t1;
        d = cc; cc = b; b = a; a = t1 + t2;
    }
    c->h[0]+=a; c->h[1]+=b; c->h[2]+=cc; c->h[3]+=d;
    c->h[4]+=e; c->h[5]+=f; c->h[6]+=g; c->h[7]+=h;
}
void sha256_hex(const void *data, size_t len, char out[65]) {
    sha256_ctx c;
    c.h[0]=0x6a09e667u; c.h[1]=0xbb67ae85u; c.h[2]=0x3c6ef372u; c.h[3]=0xa54ff53au;
    c.h[4]=0x510e527fu; c.h[5]=0x9b05688cu; c.h[6]=0x1f83d9abu; c.h[7]=0x5be0cd19u;
    c.bits = 0; c.n = 0;
    const unsigned char *p = data;
    while (len) {
        size_t take = 64 - c.n;
        if (take > len) take = len;
        memcpy(c.buf + c.n, p, take);
        c.n += take; p += take; len -= take; c.bits += (uint64_t)take * 8;
        if (c.n == 64) { sha256_block(&c, c.buf); c.n = 0; }
    }
    c.buf[c.n++] = 0x80;
    if (c.n > 56) {
        while (c.n < 64) c.buf[c.n++] = 0;
        sha256_block(&c, c.buf);
        c.n = 0;
    }
    while (c.n < 56) c.buf[c.n++] = 0;
    for (int i = 7; i >= 0; i--) c.buf[c.n++] = (unsigned char)(c.bits >> (i * 8));
    sha256_block(&c, c.buf);
    static const char hex[] = "0123456789abcdef";
    for (int i = 0; i < 8; i++) {
        uint32_t v = c.h[i];
        for (int j = 0; j < 4; j++) {
            unsigned char b = (unsigned char)(v >> ((3 - j) * 8));
            out[i*8 + j*2] = hex[b >> 4];
            out[i*8 + j*2 + 1] = hex[b & 15];
        }
    }
    out[64] = 0;
}
