#ifndef RAFT_INTERNAL_H
#define RAFT_INTERNAL_H
#include <stddef.h>
typedef struct rstore rstore;
rstore *rstore_file(const char *dir);
rstore *rstore_ostore(const char *url, const char *token, const char *prefix);
int rstore_put(rstore *s, const char *key, const void *data, size_t len);
int rstore_get(rstore *s, const char *key, void **out, size_t *out_len);
int rstore_del(rstore *s, const char *key);
void rstore_free(rstore *s);
#endif
