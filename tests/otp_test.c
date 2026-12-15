#include "otp.h"
#include <stdio.h>
#include <string.h>
int main(void) {
    const char *sec = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    unsigned long long t[] = { 59, 1111111109ULL, 1111111111ULL, 1234567890ULL, 2000000000ULL };
    unsigned long exp[] = { 287082, 81804, 50471, 5924, 279037 };
    int ok = 1;
    for (int i = 0; i < 5; i++) {
        unsigned got = otp_code(sec, t[i] / 30);
        if (got != exp[i]) { fprintf(stderr, "vector %d got %06u exp %06lu\n", i, got, exp[i]); ok = 0; }
    }
    uint64_t last = 0;
    if (!otp_verify(sec, 287082, 59, 1, &last)) { fprintf(stderr, "verify failed\n"); ok = 0; }
    if (otp_verify(sec, 287082, 59, 1, &last)) { fprintf(stderr, "replay accepted\n"); ok = 0; }
    if (otp_verify("", 0, 59, 1, NULL)) { fprintf(stderr, "empty secret accepted 000000\n"); ok = 0; }
    if (otp_verify("!!!INVALID!!!", 0, 59, 1, NULL)) { fprintf(stderr, "invalid secret accepted 000000\n"); ok = 0; }
    if (otp_verify(sec, 1000000u, 59, 1, NULL)) { fprintf(stderr, "out-of-range code accepted\n"); ok = 0; }
    char s[33]; otp_generate_secret(s);
    unsigned char raw[32];
    int n = otp_base32_decode(s, raw, sizeof(raw));
    if (n != 20) { fprintf(stderr, "base32 decode len %d\n", n); ok = 0; }
    char hex[65]; if (otp_random_hex(hex, 32) != 0 || strlen(hex) != 64) { fprintf(stderr, "random hex\n"); ok = 0; }
    printf(ok ? "OTP: RFC 6238 vectors + replay + base32 OK\n" : "OTP: FAILED\n");
    return ok ? 0 : 1;
}
