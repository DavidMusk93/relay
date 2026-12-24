/* feedback_ledger: numbered markdown feedback records for the maintained
 * repository ledger. There is no HTTP transport; callers with a ledger
 * checkout record through this module (relay-ctl feedback / relay-loop FFI). */
#define _GNU_SOURCE
#include "feedback_ledger.h"
#include "util.h"
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define MAX_TITLE_BYTES 160u
#define MAX_BODY_BYTES 4096u

static void fl_err(char *err, size_t err_sz, const char *fmt, ...) {
    if (!err || err_sz == 0) return;
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(err, err_sz, fmt, ap);
    va_end(ap);
}

static int valid_token(const char *s, size_t max) {
    if (!s || !*s) return 0;
    size_t n = strlen(s);
    if (n > max) return 0;
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        if (!isalnum(*p) && *p != '-' && *p != '_' && *p != '.') return 0;
    }
    return 1;
}

static int valid_severity(const char *s) {
    return s && (!strcmp(s, "low") || !strcmp(s, "medium") || !strcmp(s, "high"));
}

static void sanitize_line(sb *out, const char *s) {
    for (const unsigned char *p = (const unsigned char *)s; p && *p; p++) {
        if (*p == '\n' || *p == '\r' || *p == '\t' || *p < 0x20) sb_putc(out, ' ');
        else if (*p == '|') sb_puts(out, "\\|");
        else if (*p == '`') sb_putc(out, '\'');
        else sb_putc(out, (char)*p);
    }
}

static void yaml_quoted(sb *out, const char *s) {
    sb_putc(out, '"');
    for (const unsigned char *p = (const unsigned char *)s; p && *p; p++) {
        unsigned char c = *p;
        if (c == '"' || c == '\\') { sb_putc(out, '\\'); sb_putc(out, (char)c); }
        else if (c == '\n' || c == '\r' || c == '\t' || c < 0x20) sb_putc(out, ' ');
        else sb_putc(out, (char)c);
    }
    sb_putc(out, '"');
}

static void slugify(sb *out, const char *title) {
    int dash = 0;
    size_t limit = 48;
    for (const unsigned char *p = (const unsigned char *)title; p && *p && out->len < limit; p++) {
        unsigned char c = *p;
        if (isalnum(c)) {
            sb_putc(out, (char)tolower(c));
            dash = 0;
        } else if (!dash && out->len > 0) {
            sb_putc(out, '-');
            dash = 1;
        }
    }
    while (out->len > 0 && out->s[out->len - 1] == '-') out->s[--out->len] = 0;
    if (out->len == 0) sb_puts(out, "feedback");
}

static int write_fd_all(int fd, const char *p, size_t n) {
    while (n > 0) {
        ssize_t w = write(fd, p, n);
        if (w < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        p += w;
        n -= (size_t)w;
    }
    return 0;
}

static int next_record_id(const char *ledger_dir, long long *next_id) {
    DIR *d = opendir(ledger_dir);
    if (!d) return -1;
    long long max_id = 0;
    struct dirent *e;
    while ((e = readdir(d)) != NULL) {
        if (!isdigit((unsigned char)e->d_name[0])) continue;
        const char *p = e->d_name;
        long long v = 0;
        int digits = 0;
        while (isdigit((unsigned char)*p)) {
            if (v > 999999) break;
            v = v * 10 + (*p - '0');
            p++;
            digits++;
        }
        if (digits >= 4 && *p == '-' && v > max_id) max_id = v;
    }
    closedir(d);
    *next_id = max_id + 1;
    return 0;
}

static char *read_file_text(const char *path, size_t *len_out, int *missing) {
    *missing = 0;
    FILE *f = fopen(path, "rb");
    if (!f) {
        if (errno == ENOENT) { *missing = 1; return NULL; }
        return NULL;
    }
    sb b;
    sb_init(&b);
    char buf[4096];
    size_t n;
    while ((n = fread(buf, 1, sizeof(buf), f)) > 0) sb_putn(&b, buf, n);
    fclose(f);
    if (len_out) *len_out = b.len;
    return b.s;
}

static int update_readme(const char *ledger_dir, const char *record_id,
                         const char *filename, const char *title,
                         const char *severity, char *err, size_t err_sz) {
    char readme[2048];
    if (snprintf(readme, sizeof(readme), "%s/README.md", ledger_dir) >= (int)sizeof(readme)) {
        fl_err(err, err_sz, "ledger path too long");
        return -1;
    }
    size_t old_len = 0;
    int missing = 0;
    char *old = read_file_text(readme, &old_len, &missing);
    if (!old && !missing) {
        fl_err(err, err_sz, "cannot read %s: %s", readme, strerror(errno));
        return -1;
    }
    const char *default_header =
        "# Relay Feedback Ledger\n\n"
        "Inspired by `ai-gen/feedback/`, every operator correction or architectural defect becomes an immutable numbered record bound to concrete verification (unit tests, `tla-ts` specs, and commits).\n\n"
        "| ID | Title | Status | Gate / Verification | Commit |\n"
        "| --- | --- | --- | --- | --- |\n";
    sb base;
    sb_init(&base);
    if (old) {
        sb_putn(&base, old, old_len);
        free(old);
    } else {
        sb_puts(&base, default_header);
    }
    sb row;
    sb_init(&row);
    sb_printf(&row, "| [%s](%s) | ", record_id, filename);
    sanitize_line(&row, title);
    sb_printf(&row, " | open | relay-ctl feedback (record %s) | pending |\n", record_id);

    sb merged;
    sb_init(&merged);
    size_t insert_at = base.len;
    size_t pos = 0;
    while (pos < base.len) {
        size_t line_end = pos;
        while (line_end < base.len && base.s[line_end] != '\n') line_end++;
        if (base.s[pos] == '|' && line_end < base.len) insert_at = line_end + 1;
        pos = line_end < base.len ? line_end + 1 : base.len;
    }
    if (insert_at == base.len && base.len > 0 && base.s[base.len - 1] != '\n') {
        sb_putc(&merged, '\n');
        insert_at = base.len;
    }
    if (insert_at < base.len) {
        sb_putn(&merged, base.s, insert_at);
        sb_putn(&merged, row.s, row.len);
        sb_putn(&merged, base.s + insert_at, base.len - insert_at);
    } else {
        if (base.len > 0 && strstr(base.s, "| ID |") == NULL) {
            sb_puts(&merged, "\n| ID | Title | Status | Gate / Verification | Commit |\n| --- | --- | --- | --- | --- |\n");
        }
        sb_putn(&merged, base.s, base.len);
        sb_putn(&merged, row.s, row.len);
    }
    if (merged.len == 0 || merged.s[merged.len - 1] != '\n') sb_putc(&merged, '\n');

    char tmp[2048];
    if (snprintf(tmp, sizeof(tmp), "%s/README.md.tmp.%d", ledger_dir, (int)getpid()) >= (int)sizeof(tmp)) {
        sb_free(&base); sb_free(&row); sb_free(&merged);
        fl_err(err, err_sz, "ledger path too long");
        return -1;
    }
    int fd = open(tmp, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        fl_err(err, err_sz, "cannot open %s: %s", tmp, strerror(errno));
        sb_free(&base); sb_free(&row); sb_free(&merged);
        return -1;
    }
    int write_rc = write_fd_all(fd, merged.s, merged.len);
    if (write_rc == 0) (void)fsync(fd);
    close(fd);
    if (write_rc != 0 || rename(tmp, readme) != 0) {
        unlink(tmp);
        fl_err(err, err_sz, "cannot update %s: %s", readme, strerror(errno));
        sb_free(&base); sb_free(&row); sb_free(&merged);
        return -1;
    }
    sb_free(&base);
    sb_free(&row);
    sb_free(&merged);
    return 0;
}

int feedback_ledger_record(const char *ledger_dir,
                           const char *from, const char *category,
                           const char *severity, const char *title,
                           const char *body,
                           char *out_id, size_t out_id_sz,
                           char *out_path, size_t out_path_sz,
                           char *err, size_t err_sz) {
    if (!ledger_dir || !*ledger_dir) { fl_err(err, err_sz, "ledger directory required"); return -1; }
    struct stat st;
    if (stat(ledger_dir, &st) != 0 || !S_ISDIR(st.st_mode)) {
        fl_err(err, err_sz, "ledger directory not found: %s", ledger_dir);
        return -1;
    }
    if (!valid_token(category, 32)) {
        fl_err(err, err_sz, "invalid category (1-32 chars of A-Za-z0-9._-)");
        return -1;
    }
    if (!valid_severity(severity)) {
        fl_err(err, err_sz, "invalid severity (low, medium, high)");
        return -1;
    }
    if (!title || !*title || strlen(title) > MAX_TITLE_BYTES) {
        fl_err(err, err_sz, "title required (max %u bytes)", MAX_TITLE_BYTES);
        return -1;
    }
    if (!body || !*body || strlen(body) > MAX_BODY_BYTES) {
        fl_err(err, err_sz, "body required (max %u bytes)", MAX_BODY_BYTES);
        return -1;
    }
    if (!from || !*from) from = "unknown";

    char lock_path[256];
    char resolved[4096];
    const char *key = realpath(ledger_dir, resolved) ? resolved : ledger_dir;
    unsigned long long hash = 1469598103934665603ULL;
    for (const unsigned char *p = (const unsigned char *)key; *p; p++) {
        hash ^= *p;
        hash *= 1099511628211ULL;
    }
    snprintf(lock_path, sizeof(lock_path), "/tmp/relay-feedback-ledger-%016llx.lock", hash);
    int lock_fd = open(lock_path, O_WRONLY | O_CREAT, 0644);
    if (lock_fd < 0) {
        fl_err(err, err_sz, "cannot open ledger lock: %s", strerror(errno));
        return -1;
    }
    if (flock(lock_fd, LOCK_EX) != 0) {
        fl_err(err, err_sz, "cannot lock ledger: %s", strerror(errno));
        close(lock_fd);
        return -1;
    }

    long long next_id = 1;
    if (next_record_id(ledger_dir, &next_id) != 0) {
        fl_err(err, err_sz, "cannot scan ledger directory: %s", strerror(errno));
        flock(lock_fd, LOCK_UN);
        close(lock_fd);
        return -1;
    }
    sb slug;
    sb_init(&slug);
    slugify(&slug, title);

    int rc = -1;
    int record_fd = -1;
    char record_id[32] = {0};
    char filename[256] = {0};
    char record_path[2048] = {0};
    for (int attempt = 0; attempt < 1000; attempt++) {
        long long cand = next_id + attempt;
        snprintf(record_id, sizeof(record_id), "%04lld", cand);
        snprintf(filename, sizeof(filename), "%s-%s.md", record_id, slug.s);
        if (snprintf(record_path, sizeof(record_path), "%s/%s", ledger_dir, filename) >= (int)sizeof(record_path)) {
            fl_err(err, err_sz, "ledger path too long");
            goto out;
        }
        record_fd = open(record_path, O_WRONLY | O_CREAT | O_EXCL, 0644);
        if (record_fd >= 0) break;
        if (errno != EEXIST) {
            fl_err(err, err_sz, "cannot create record: %s", strerror(errno));
            goto out;
        }
    }
    if (record_fd < 0) {
        fl_err(err, err_sz, "cannot allocate free record id");
        goto out;
    }

    char date[32];
    time_t now = time(NULL);
    struct tm tmv;
    if (localtime_r(&now, &tmv)) strftime(date, sizeof(date), "%Y-%m-%d", &tmv);
    else snprintf(date, sizeof(date), "unknown");

    sb content;
    sb_init(&content);
    sb_puts(&content, "---\nid: ");
    yaml_quoted(&content, record_id);
    sb_puts(&content, "\ntitle: ");
    yaml_quoted(&content, title);
    sb_puts(&content, "\nstatus: open\npriority: ");
    sb_puts(&content, !strcmp(severity, "high") ? "P1" : "P2");
    sb_puts(&content, "\narea: [feedback]\ncreated: ");
    sb_puts(&content, date);
    sb_puts(&content, "\ntarget_gain: \"Durable structured feedback record in the maintained numbered ledger\"\n---\n\n## Problem\n\n");
    sb_putn(&content, body, strlen(body));
    if (content.len > 0 && content.s[content.len - 1] != '\n') sb_putc(&content, '\n');
    sb_puts(&content, "\n## Provenance\n\n");
    sb_puts(&content, "- Source: ");
    sanitize_line(&content, from);
    sb_puts(&content, "\n- Category: ");
    sb_puts(&content, category);
    sb_puts(&content, "\n- Severity: ");
    sb_puts(&content, severity);
    sb_puts(&content, "\n- Transport: maintained `feedback/` ledger (`feedback_ledger_record`)\n\n## Verification\n\n");
    sb_printf(&content, "- Read back the immutable record by ID: `relay-ctl feedback --ledger <dir> --show %s`.\n", record_id);

    if (write_fd_all(record_fd, content.s, content.len) != 0) {
        fl_err(err, err_sz, "cannot write record: %s", strerror(errno));
        sb_free(&content);
        close(record_fd);
        unlink(record_path);
        record_fd = -1;
        goto out;
    }
    (void)fsync(record_fd);
    close(record_fd);
    record_fd = -1;
    sb_free(&content);

    if (update_readme(ledger_dir, record_id, filename, title, severity, err, err_sz) != 0) {
        unlink(record_path);
        goto out;
    }
    if (out_id && out_id_sz > 0) snprintf(out_id, out_id_sz, "%s", record_id);
    if (out_path && out_path_sz > 0) snprintf(out_path, out_path_sz, "%s", record_path);
    rc = 0;
out:
    if (record_fd >= 0) close(record_fd);
    sb_free(&slug);
    flock(lock_fd, LOCK_UN);
    close(lock_fd);
    return rc;
}

int feedback_ledger_read(const char *ledger_dir, const char *id,
                         char *out_path, size_t out_path_sz,
                         char **out_content,
                         char *err, size_t err_sz) {
    if (out_content) *out_content = NULL;
    if (!ledger_dir || !*ledger_dir || !id || !*id) {
        fl_err(err, err_sz, "ledger directory and record id required");
        return -1;
    }
    char *endp = NULL;
    long long want = strtoll(id, &endp, 10);
    if (endp == id || *endp != 0 || want < 0) {
        fl_err(err, err_sz, "invalid record id: %s", id);
        return -1;
    }
    DIR *d = opendir(ledger_dir);
    if (!d) {
        fl_err(err, err_sz, "cannot open ledger directory: %s", strerror(errno));
        return -1;
    }
    char found[2048] = {0};
    struct dirent *e;
    while ((e = readdir(d)) != NULL) {
        if (!isdigit((unsigned char)e->d_name[0])) continue;
        char *ep = NULL;
        long long v = strtoll(e->d_name, &ep, 10);
        if (ep != e->d_name && *ep == '-' && v == want) {
            if (snprintf(found, sizeof(found), "%s/%s", ledger_dir, e->d_name) >= (int)sizeof(found)) {
                found[0] = 0;
                break;
            }
            break;
        }
    }
    closedir(d);
    if (!found[0]) {
        fl_err(err, err_sz, "record %04lld not found in ledger", want);
        return -1;
    }
    size_t len = 0;
    int missing = 0;
    char *content = read_file_text(found, &len, &missing);
    if (!content) {
        fl_err(err, err_sz, "cannot read record %s: %s", found, missing ? "missing" : strerror(errno));
        return -1;
    }
    if (out_path && out_path_sz > 0) snprintf(out_path, out_path_sz, "%s", found);
    if (out_content) *out_content = content;
    else free(content);
    return 0;
}
