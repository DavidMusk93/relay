#define _GNU_SOURCE
#include "otp.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <fcntl.h>
#include <unistd.h>

/* ---- SHA-1 ---- */
typedef struct { uint32_t h[5]; uint64_t len; unsigned char buf[64]; size_t n; } sha1_t;
static uint32_t rol32(uint32_t x, int n) { return (x << n) | (x >> (32 - n)); }
static void sha1_block(sha1_t *s, const unsigned char *p) {
    uint32_t w[80];
    for (int i = 0; i < 16; i++) w[i] = ((uint32_t)p[i*4] << 24) | ((uint32_t)p[i*4+1] << 16) | ((uint32_t)p[i*4+2] << 8) | p[i*4+3];
    for (int i = 16; i < 80; i++) w[i] = rol32(w[i-3] ^ w[i-8] ^ w[i-14] ^ w[i-16], 1);
    uint32_t a = s->h[0], b = s->h[1], c = s->h[2], d = s->h[3], e = s->h[4];
    for (int i = 0; i < 80; i++) {
        uint32_t f, k;
        if (i < 20) { f = (b & c) | ((~b) & d); k = 0x5A827999; }
        else if (i < 40) { f = b ^ c ^ d; k = 0x6ED9EBA1; }
        else if (i < 60) { f = (b & c) | (b & d) | (c & d); k = 0x8F1BBCDC; }
        else { f = b ^ c ^ d; k = 0xCA62C1D6; }
        uint32_t t = rol32(a, 5) + f + e + k + w[i];
        e = d; d = c; c = rol32(b, 30); b = a; a = t;
    }
    s->h[0] += a; s->h[1] += b; s->h[2] += c; s->h[3] += d; s->h[4] += e;
}
static void sha1_init(sha1_t *s) { s->h[0]=0x67452301; s->h[1]=0xEFCDAB89; s->h[2]=0x98BADCFE; s->h[3]=0x10325476; s->h[4]=0xC3D2E1F0; s->len=0; s->n=0; }
static void sha1_update(sha1_t *s, const void *data, size_t len) {
    const unsigned char *p = data; s->len += len;
    while (len > 0) {
        size_t take = 64 - s->n; if (take > len) take = len;
        memcpy(s->buf + s->n, p, take); s->n += take; p += take; len -= take;
        if (s->n == 64) { sha1_block(s, s->buf); s->n = 0; }
    }
}
static void sha1_final(sha1_t *s, unsigned char out[20]) {
    uint64_t bits = s->len * 8;
    unsigned char pad = 0x80;
    sha1_update(s, &pad, 1);
    unsigned char zero = 0;
    while (s->n != 56) sha1_update(s, &zero, 1);
    unsigned char lenb[8];
    for (int i = 0; i < 8; i++) lenb[i] = (unsigned char)(bits >> (56 - 8 * i));
    sha1_update(s, lenb, 8);
    for (int i = 0; i < 5; i++) {
        out[i*4] = (unsigned char)(s->h[i] >> 24); out[i*4+1] = (unsigned char)(s->h[i] >> 16);
        out[i*4+2] = (unsigned char)(s->h[i] >> 8); out[i*4+3] = (unsigned char)s->h[i];
    }
}
static void hmac_sha1(const unsigned char *key, size_t klen, const unsigned char *msg, size_t mlen, unsigned char out[20]) {
    unsigned char k[64]; memset(k, 0, 64);
    if (klen > 64) { sha1_t t; sha1_init(&t); sha1_update(&t, key, klen); sha1_final(&t, k); }
    else memcpy(k, key, klen);
    unsigned char ipad[64], opad[64];
    for (int i = 0; i < 64; i++) { ipad[i] = k[i] ^ 0x36; opad[i] = k[i] ^ 0x5c; }
    sha1_t inner; sha1_init(&inner); sha1_update(&inner, ipad, 64); sha1_update(&inner, msg, mlen);
    unsigned char ih[20]; sha1_final(&inner, ih);
    sha1_t outer; sha1_init(&outer); sha1_update(&outer, opad, 64); sha1_update(&outer, ih, 20);
    sha1_final(&outer, out);
}

/* ---- base32 (RFC 4648, case-insensitive, ignores '=' and spaces) ---- */
static const char b32[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
static int b32val(char c) {
    if (c >= 'A' && c <= 'Z') return c - 'A';
    if (c >= 'a' && c <= 'z') return c - 'a';
    if (c >= '2' && c <= '7') return c - '2' + 26;
    return -1;
}
int otp_base32_decode(const char *in, unsigned char *out, size_t out_cap) {
    uint32_t buf = 0; int bits = 0; size_t n = 0;
    for (const char *p = in; *p; p++) {
        if (*p == '=' || *p == ' ' || *p == '-') continue;
        int v = b32val(*p); if (v < 0) return -1;
        buf = (buf << 5) | (uint32_t)v; bits += 5;
        if (bits >= 8) {
            bits -= 8;
            if (n >= out_cap) return -1;
            out[n++] = (unsigned char)((buf >> bits) & 0xFF);
        }
    }
    return (int)n;
}
static void base32_encode(const unsigned char *in, size_t len, char *out, size_t out_cap) {
    uint32_t buf = 0; int bits = 0; size_t j = 0;
    for (size_t i = 0; i < len; i++) {
        buf = (buf << 8) | in[i]; bits += 8;
        while (bits >= 5 && j + 1 < out_cap) { out[j++] = b32[(buf >> (bits - 5)) & 31]; bits -= 5; }
    }
    if (bits > 0 && j + 1 < out_cap) out[j++] = b32[(buf << (5 - bits)) & 31];
    out[j] = 0;
}

int otp_random_bytes(void *out, size_t n) {
    int fd = open("/dev/urandom", O_RDONLY);
    if (fd < 0) return -1;
    unsigned char *p = out;
    size_t got = 0;
    while (got < n) { ssize_t r = read(fd, p + got, n - got); if (r <= 0) { close(fd); return -1; } got += (size_t)r; }
    close(fd);
    return 0;
}
int otp_random_hex(char *out, size_t bytes) {
    unsigned char buf[64];
    if (bytes > sizeof(buf)) bytes = sizeof(buf);
    if (otp_random_bytes(buf, bytes) != 0) return -1;
    static const char hex[] = "0123456789abcdef";
    for (size_t i = 0; i < bytes; i++) { out[i*2] = hex[buf[i] >> 4]; out[i*2+1] = hex[buf[i] & 15]; }
    out[bytes*2] = 0;
    return 0;
}
void otp_generate_secret(char out[33]) {
    unsigned char key[20];
    if (otp_random_bytes(key, sizeof(key)) != 0) {
        fprintf(stderr, "otp: failed to read /dev/urandom\n");
        abort();
    }
    base32_encode(key, sizeof(key), out, 33);
}
uint32_t otp_code(const char *secret_b32, uint64_t counter) {
    unsigned char key[64];
    int klen = otp_base32_decode(secret_b32, key, sizeof(key));
    if (klen <= 0) return 0;
    unsigned char msg[8];
    for (int i = 0; i < 8; i++) msg[i] = (unsigned char)(counter >> (56 - 8 * i));
    unsigned char mac[20];
    hmac_sha1(key, (size_t)klen, msg, 8, mac);
    int off = mac[19] & 0x0f;
    uint32_t bin = ((uint32_t)(mac[off] & 0x7f) << 24) | ((uint32_t)mac[off+1] << 16) | ((uint32_t)mac[off+2] << 8) | mac[off+3];
    return bin % 1000000u;
}
int otp_verify(const char *secret_b32, uint32_t code, time_t now, int window, uint64_t *last_counter) {
    if (!secret_b32 || code >= 1000000u || window < 0) return 0;
    unsigned char key[64];
    if (otp_base32_decode(secret_b32, key, sizeof(key)) <= 0) return 0;
    uint64_t base = (uint64_t)now / 30;
    for (int d = -window; d <= window; d++) {
        long long c = (long long)base + d;
        if (c < 0) continue;
        if (otp_code(secret_b32, (uint64_t)c) == code) {
            if (last_counter && (uint64_t)c <= *last_counter) return 0; /* replay */
            if (last_counter) *last_counter = (uint64_t)c;
            return 1;
        }
    }
    return 0;
}
void otp_uri(const char *secret_b32, const char *account, char *out, size_t out_len) {
    snprintf(out, out_len, "otpauth://totp/relay:%s?secret=%s&issuer=relay&algorithm=SHA1&digits=6&period=30", account, secret_b32);
}
