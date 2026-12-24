/* relay-ctl — CA/cert issuance (mTLS), TOTP enrollment, and feedback ledger helper. */
#define _GNU_SOURCE
#include "feedback_ledger.h"
#include "otp.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <ctype.h>

static int run(const char *cmd) {
    int rc = system(cmd);
    if (rc != 0) fprintf(stderr, "command failed (%d): %s\n", rc, cmd);
    return rc;
}
static int valid_name(const char *s) {
    if (!s || !*s) return 0;
    for (const char *p = s; *p; p++) if (!isalnum((unsigned char)*p) && *p != '-' && *p != '_' && *p != '.') return 0;
    return 1;
}
static void usage(void) {
    fprintf(stderr,
        "usage:\n"
        "  relay-ctl ca --dir DIR\n"
        "  relay-ctl issue-node --dir DIR --name node-1\n"
        "  relay-ctl issue-mailbox --dir DIR --name node-1\n"
        "  relay-ctl issue-agent --dir DIR --name agy-dev\n"
        "  relay-ctl otp-init --secret-file FILE [--account admin]\n"
        "  relay-ctl otp-code --secret-file FILE\n"
        "  relay-ctl feedback --ledger DIR --from NAME --category CAT --severity low|medium|high --title TEXT --body TEXT\n"
        "  relay-ctl feedback --ledger DIR --show ID\n");
    exit(2);
}
static char *read_body_file(const char *path) {
    FILE *f = fopen(path, "rb");
    if (!f) { fprintf(stderr, "cannot read body file: %s\n", path); return NULL; }
    sb b; sb_init(&b);
    char buf[2048]; size_t n;
    while ((n = fread(buf, 1, sizeof(buf), f)) > 0) sb_putn(&b, buf, n);
    fclose(f);
    return b.s;
}
int main(int argc, char **argv) {
    if (argc < 2) usage();
    const char *cmd = argv[1];
    const char *dir = NULL, *name = NULL, *secret_file = NULL, *account = "admin", *san = NULL;
    const char *ledger = NULL, *from = NULL, *category = NULL, *severity = NULL;
    const char *title = NULL, *body = NULL, *body_file = NULL, *show = NULL;
    for (int i = 2; i < argc; i++) {
        if (!strcmp(argv[i], "--dir") && i + 1 < argc) dir = argv[++i];
        else if (!strcmp(argv[i], "--name") && i + 1 < argc) name = argv[++i];
        else if (!strcmp(argv[i], "--secret-file") && i + 1 < argc) secret_file = argv[++i];
        else if (!strcmp(argv[i], "--account") && i + 1 < argc) account = argv[++i];
        else if (!strcmp(argv[i], "--san") && i + 1 < argc) san = argv[++i];
        else if (!strcmp(argv[i], "--ledger") && i + 1 < argc) ledger = argv[++i];
        else if (!strcmp(argv[i], "--from") && i + 1 < argc) from = argv[++i];
        else if (!strcmp(argv[i], "--category") && i + 1 < argc) category = argv[++i];
        else if (!strcmp(argv[i], "--severity") && i + 1 < argc) severity = argv[++i];
        else if (!strcmp(argv[i], "--title") && i + 1 < argc) title = argv[++i];
        else if (!strcmp(argv[i], "--body") && i + 1 < argc) body = argv[++i];
        else if (!strcmp(argv[i], "--body-file") && i + 1 < argc) body_file = argv[++i];
        else if (!strcmp(argv[i], "--show") && i + 1 < argc) show = argv[++i];
        else usage();
    }
    if (!strcmp(cmd, "ca")) {
        if (!dir) usage();
        char c[1024];
        snprintf(c, sizeof(c), "mkdir -p '%s' && chmod 700 '%s'", dir, dir);
        if (run(c)) return 1;
        snprintf(c, sizeof(c),
                 "openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 3650 "
                 "-subj '/CN=relay-ca' -keyout '%s/ca.key' -out '%s/ca.crt' >/dev/null 2>&1", dir, dir);
        if (run(c)) return 1;
        snprintf(c, sizeof(c), "chmod 600 '%s/ca.key'", dir);
        if (run(c)) return 1;
        printf("CA created: %s/ca.crt\n", dir);
        return 0;
    }
    if (!strcmp(cmd, "otp-init")) {
        if (!secret_file) usage();
        char sec[33]; otp_generate_secret(sec);
        char tmp[1024]; snprintf(tmp, sizeof(tmp), "%s.tmp.%d", secret_file, (int)getpid());
        int fd = open(tmp, O_WRONLY | O_CREAT | O_TRUNC, 0600);
        if (fd < 0) { perror("open"); return 1; }
        dprintf(fd, "%s\n", sec);
        close(fd);
        if (rename(tmp, secret_file) != 0) { perror("rename"); return 1; }
        if (run((snprintf(tmp, sizeof(tmp), "chmod 600 '%s'", secret_file), tmp))) return 1;
        char uri[256]; otp_uri(sec, account, uri, sizeof(uri));
        printf("otpauth: %s\nsecret: %s\n", uri, sec);
        return 0;
    }
    if (!strcmp(cmd, "otp-code")) {
        if (!secret_file) usage();
        FILE *f = fopen(secret_file, "r");
        if (!f) { perror("secret"); return 1; }
        char sec[64] = {0};
        if (!fgets(sec, sizeof(sec), f)) { fclose(f); return 1; }
        fclose(f);
        size_t n = strlen(sec); while (n > 0 && isspace((unsigned char)sec[n - 1])) sec[--n] = 0;
        printf("%06u\n", otp_code(sec, (uint64_t)time(NULL) / 30));
        return 0;
    }
    if (!strcmp(cmd, "feedback")) {
        if (!ledger) usage();
        if (show) {
            char path[2048] = {0};
            char err[512] = {0};
            char *content = NULL;
            if (feedback_ledger_read(ledger, show, path, sizeof(path), &content, err, sizeof(err)) != 0) {
                fprintf(stderr, "feedback: %s\n", err[0] ? err : "read failed");
                return 1;
            }
            fputs(content, stdout);
            free(content);
            return 0;
        }
        if (!from || !category || !severity || !title) usage();
        if (!body && !body_file) usage();
        char *owned_body = NULL;
        if (body_file) {
            owned_body = read_body_file(body_file);
            if (!owned_body) return 1;
            body = owned_body;
        }
        char id[32] = {0}, path[2048] = {0}, err[512] = {0};
        int rc = feedback_ledger_record(ledger, from, category, severity, title, body,
                                        id, sizeof(id), path, sizeof(path), err, sizeof(err));
        free(owned_body);
        if (rc != 0) {
            fprintf(stderr, "feedback: %s\n", err[0] ? err : "record failed");
            return 1;
        }
        sb out; sb_init(&out);
        sb_puts(&out, "{\"ok\":true,\"id\":");
        sb_json_str(&out, id, strlen(id));
        sb_puts(&out, ",\"path\":");
        sb_json_str(&out, path, strlen(path));
        sb_putc(&out, '}');
        puts(out.s);
        sb_free(&out);
        return 0;
    }
    if (!strcmp(cmd, "issue-node") || !strcmp(cmd, "issue-mailbox") || !strcmp(cmd, "issue-agent")) {
        if (!dir || !name || !valid_name(name)) usage();
        if (!strcmp(cmd, "issue-agent") && (!strcmp(name, "mailbox") || !strncmp(name, "node-", 5))) {
            fprintf(stderr, "reserved agent name: %s (cannot be 'mailbox' or start with 'node-')\n", name);
            return 2;
        }
        char cn[128];
        if (!strcmp(cmd, "issue-node")) snprintf(cn, sizeof(cn), "%s", name);
        else if (!strcmp(cmd, "issue-mailbox")) snprintf(cn, sizeof(cn), "mailbox");
        else snprintf(cn, sizeof(cn), "%s", name);
        char file_cn[128];
        snprintf(file_cn, sizeof(file_cn), "%s%s", name, !strcmp(cmd, "issue-mailbox") ? "-api" : "");
        char c[2048];
        char key[512], crt[512], csr[512], ext[512];
        snprintf(key, sizeof(key), "%s/%s.key", dir, file_cn);
        snprintf(crt, sizeof(crt), "%s/%s.crt", dir, file_cn);
        snprintf(csr, sizeof(csr), "%s/%s.csr", dir, file_cn);
        snprintf(ext, sizeof(ext), "%s/%s.ext", dir, file_cn);
        snprintf(c, sizeof(c),
                 "openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -subj '/CN=%s' "
                 "-keyout '%s' -out '%s' >/dev/null 2>&1", cn, key, csr);
        if (run(c)) return 1;
        FILE *f = fopen(ext, "w");
        if (!f) return 1;
        fprintf(f, "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=serverAuth,clientAuth\n");
        if (!strcmp(cmd, "issue-mailbox"))
            fprintf(f, "subjectAltName=%s\n", san && *san ? san : "DNS:mailbox,DNS:localhost,IP:127.0.0.1");
        fclose(f);
        snprintf(c, sizeof(c),
                 "openssl x509 -req -in '%s' -CA '%s/ca.crt' -CAkey '%s/ca.key' -CAcreateserial "
                 "-out '%s' -days 3650 -sha256 -extfile '%s' >/dev/null 2>&1", csr, dir, dir, crt, ext);
        if (run(c)) return 1;
        unlink(csr); unlink(ext);
        snprintf(c, sizeof(c), "chmod 600 '%s'", key);
        if (run(c)) return 1;
        printf("issued: %s (CN=%s)\n", crt, cn);
        return 0;
    }
    usage();
    return 2;
}
