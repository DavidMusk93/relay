/* RFC 6238 TOTP (HMAC-SHA1, 30s, 6 digits) + base32 + random tokens. */
#ifndef RELAY_OTP_H
#define RELAY_OTP_H
#include <stddef.h>
#include <stdint.h>
#include <time.h>

int otp_random_bytes(void *out, size_t n);
int otp_random_hex(char *out, size_t bytes); /* out needs 2*bytes+1 */
void otp_generate_secret(char out[33]);       /* 20 random bytes base32, 32 chars */
int otp_base32_decode(const char *in, unsigned char *out, size_t out_cap);
uint32_t otp_code(const char *secret_b32, uint64_t counter); /* 6 digits */
/* Verify step +-window; rejects replay with counter <= *last_counter (updated). */
int otp_verify(const char *secret_b32, uint32_t code, time_t now, int window, uint64_t *last_counter);
void otp_uri(const char *secret_b32, const char *account, char *out, size_t out_len);
#endif
