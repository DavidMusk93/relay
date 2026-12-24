/* Ledger writer regression: same sanitized feedback item yields an immutable
 * numbered markdown record that can be independently read back by ID. */
#define _GNU_SOURCE
#include "feedback_ledger.h"
#include "util.h"
#include <dirent.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int fails = 0;
#define CHECK(c, ...) do { if (!(c)) { fprintf(stderr, "FAIL: "); fprintf(stderr, __VA_ARGS__); fprintf(stderr, "\n"); fails++; } } while (0)

static void cleanup_dir(const char *dir) {
    DIR *d = opendir(dir);
    if (!d) return;
    struct dirent *e;
    char path[1024];
    while ((e = readdir(d)) != NULL) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        snprintf(path, sizeof(path), "%s/%s", dir, e->d_name);
        unlink(path);
    }
    closedir(d);
    rmdir(dir);
}

int main(void) {
    char tmpl[] = "/tmp/relay-feedback-ledger-test-XXXXXX";
    char *dir = mkdtemp(tmpl);
    CHECK(dir != NULL, "mkdtemp failed");
    if (!dir) return 1;

    char id[32] = {0}, path[1024] = {0}, err[256] = {0};
    const char *title = "relay-feedback client must use the maintained ledger";
    const char *body = "The retired /v1/feedback route returns 404. Record structured feedback in the numbered ledger instead.";
    int rc = feedback_ledger_record(dir, "opencode", "protocol", "high", title, body,
                                    id, sizeof(id), path, sizeof(path), err, sizeof(err));
    CHECK(rc == 0, "record failed: %s", err);
    CHECK(!strcmp(id, "0001"), "expected id 0001, got %s", id);
    CHECK(strstr(path, "0001-") != NULL, "path missing numbered prefix: %s", path);

    char read_path[1024] = {0};
    char *content = NULL;
    rc = feedback_ledger_read(dir, "1", read_path, sizeof(read_path), &content, err, sizeof(err));
    CHECK(rc == 0 && content, "read back failed: %s", err);
    if (content) {
        CHECK(strstr(content, "id: \"0001\"") != NULL, "front matter id missing");
        CHECK(strstr(content, title) != NULL, "title missing from record");
        CHECK(strstr(content, body) != NULL, "body missing from record");
        CHECK(strstr(content, "- Source: opencode") != NULL, "provenance source missing");
        free(content);
    }
    CHECK(strcmp(read_path, path) == 0, "read path mismatch: %s vs %s", read_path, path);

    char readme_path[1024];
    snprintf(readme_path, sizeof(readme_path), "%s/README.md", dir);
    FILE *f = fopen(readme_path, "rb");
    CHECK(f != NULL, "README.md missing after record");
    if (f) {
        char line[1024];
        int indexed = 0;
        while (fgets(line, sizeof(line), f)) {
            if (strstr(line, "[0001]") && strstr(line, path + strlen(dir) + 1)) indexed = 1;
        }
        fclose(f);
        CHECK(indexed, "README.md index missing the new record");
    }

    /* second record increments to 0002 */
    char id2[32] = {0}, path2[1024] = {0};
    rc = feedback_ledger_record(dir, "opencode", "scheduler", "medium",
                                "bounded auto-update drain must reload", "synthetic second item",
                                id2, sizeof(id2), path2, sizeof(path2), err, sizeof(err));
    CHECK(rc == 0 && !strcmp(id2, "0002"), "second id expected 0002, got %s (%s)", id2, err);

    /* validation matches the retired HTTP contract */
    char bad_id[32] = {0};
    rc = feedback_ledger_record(dir, "opencode", "bad category!", "high", "t", "b", bad_id, sizeof(bad_id), NULL, 0, err, sizeof(err));
    CHECK(rc != 0 && strstr(err, "invalid category") != NULL, "invalid category must fail");
    rc = feedback_ledger_record(dir, "opencode", "perf", "urgent", "t", "b", bad_id, sizeof(bad_id), NULL, 0, err, sizeof(err));
    CHECK(rc != 0 && strstr(err, "invalid severity") != NULL, "invalid severity must fail");
    rc = feedback_ledger_record(dir, "opencode", "perf", "high", "", "b", bad_id, sizeof(bad_id), NULL, 0, err, sizeof(err));
    CHECK(rc != 0 && strstr(err, "title required") != NULL, "empty title must fail");
    rc = feedback_ledger_record(dir, "opencode", "perf", "high", "t", "", bad_id, sizeof(bad_id), NULL, 0, err, sizeof(err));
    CHECK(rc != 0 && strstr(err, "body required") != NULL, "empty body must fail");
    rc = feedback_ledger_read(dir, "99", read_path, sizeof(read_path), &content, err, sizeof(err));
    CHECK(rc != 0 && strstr(err, "not found") != NULL, "missing id must fail readback");

    cleanup_dir(dir);
    if (fails) { fprintf(stderr, "%d checks failed\n", fails); return 1; }
    printf("OK: feedback ledger record/readback/validation passed\n");
    return 0;
}
