/* feedback_ledger — append-only numbered feedback records in the repository ledger. */
#ifndef FEEDBACK_LEDGER_H
#define FEEDBACK_LEDGER_H
#include <stddef.h>

/* Validate and write one structured feedback item into ledger_dir as the next
 * immutable numbered markdown record (NNNN-slug.md), then add its row to
 * README.md. Returns 0 on success and fills out_id/out_path when provided. */
int feedback_ledger_record(const char *ledger_dir,
                           const char *from, const char *category,
                           const char *severity, const char *title,
                           const char *body,
                           char *out_id, size_t out_id_sz,
                           char *out_path, size_t out_path_sz,
                           char *err, size_t err_sz);

/* Read an existing record by numeric ID from ledger_dir. Returns 0 on success;
 * *out_content is heap-allocated and must be freed by the caller. */
int feedback_ledger_read(const char *ledger_dir, const char *id,
                         char *out_path, size_t out_path_sz,
                         char **out_content,
                         char *err, size_t err_sz);

#endif
