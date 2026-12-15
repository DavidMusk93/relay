/* relayd — Raft-replicated agent mailbox daemon (mTLS raft + mTLS API + OTP web). */
#define _GNU_SOURCE
#include "raft.h"
#include "mailbox.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#include <unistd.h>
#include <getopt.h>
#include <execinfo.h>

static volatile sig_atomic_t g_stop = 0;
static void on_sig(int sig) { (void)sig; g_stop = 1; }
static void on_crash(int sig) {
    void *bt[40];
    int n = backtrace(bt, 40);
    fprintf(stderr, "[relayd] CRASH signal=%d backtrace:\n", sig);
    backtrace_symbols_fd(bt, n, 2);
    _exit(128 + sig);
}

static void usage(void) {
    fprintf(stderr,
        "usage: relayd --id N --node ID,RAFT_HOST:PORT,API_HOST:PORT [--node ...]\n"
        "  --ca FILE --raft-cert FILE --raft-key FILE --api-cert FILE --api-key FILE\n"
        "  --totp-secret-file FILE [--session-file FILE] [--cookie-secure]\n"
        "  --store file --data-dir DIR | --store ostore --ostore-url URL --ostore-token T --ostore-prefix P\n"
        "  [--web-bind 127.0.0.1:8790] [--api-bind 0.0.0.0:8791] [--base-path /team]\n"
        "  [--web-root /opt/relay/web] [--snapshot-entries 256] [--verbose]\n");
}

int main(int argc, char **argv) {
    int self_id = 0, snapshot_entries = 256, verbose = 0, cookie_secure = 0;
    raft_node nodes[16]; int n_nodes = 0; memset(nodes, 0, sizeof(nodes));
    const char *store_kind = "file", *data_dir = NULL, *ostore_url = NULL, *ostore_token = NULL, *ostore_prefix = "relay/raft";
    const char *ca = NULL, *raft_cert = NULL, *raft_key = NULL, *api_cert = NULL, *api_key = NULL;
    const char *totp_secret_file = NULL, *session_file = NULL;
    const char *web_bind = "127.0.0.1:8790", *api_bind = "0.0.0.0:8791", *base_path = "/team", *web_root = "/opt/relay/web";
    const char *listen = "0.0.0.0:9790";

    static struct option lopts[] = {
        { "id", required_argument, 0, 'i' }, { "node", required_argument, 0, 'n' },
        { "store", required_argument, 0, 's' }, { "data-dir", required_argument, 0, 'd' },
        { "ostore-url", required_argument, 0, 'u' }, { "ostore-token", required_argument, 0, 'k' },
        { "ostore-prefix", required_argument, 0, 'p' }, { "ca", required_argument, 0, 'c' },
        { "raft-cert", required_argument, 0, 'R' }, { "raft-key", required_argument, 0, 'K' },
        { "api-cert", required_argument, 0, 'A' }, { "api-key", required_argument, 0, 'Y' },
        { "totp-secret-file", required_argument, 0, 'T' }, { "session-file", required_argument, 0, 'S' },
        { "cookie-secure", no_argument, 0, 'C' }, { "web-bind", required_argument, 0, 'w' },
        { "api-bind", required_argument, 0, 'a' }, { "base-path", required_argument, 0, 'b' },
        { "web-root", required_argument, 0, 'W' }, { "snapshot-entries", required_argument, 0, 'e' },
        { "raft-bind", required_argument, 0, 'r' }, { "verbose", no_argument, 0, 'v' }, { "help", no_argument, 0, 'h' }, { 0, 0, 0, 0 }
    };
    int o;
    while ((o = getopt_long(argc, argv, "i:n:s:d:u:k:p:c:R:K:A:Y:T:S:Cw:a:b:W:e:r:vh", lopts, NULL)) != -1) {
        switch (o) {
        case 'i': self_id = atoi(optarg); break;
        case 'n': {
            if (n_nodes >= 16) { fprintf(stderr, "too many nodes\n"); return 2; }
            char *spec = xstrdup(optarg);
            char *c1 = strchr(spec, ','), *c2 = c1 ? strchr(c1 + 1, ',') : NULL;
            if (!c1 || !c2) { fprintf(stderr, "bad --node (id,raft_addr,api_addr)\n"); return 2; }
            *c1 = 0; *c2 = 0;
            nodes[n_nodes].id = atoi(spec);
            nodes[n_nodes].raft_addr = xstrdup(c1 + 1);
            nodes[n_nodes].http_addr = xstrdup(c2 + 1);
            n_nodes++;
            break;
        }
        case 's': store_kind = optarg; break;
        case 'd': data_dir = optarg; break;
        case 'u': ostore_url = optarg; break;
        case 'k': ostore_token = optarg; break;
        case 'p': ostore_prefix = optarg; break;
        case 'c': ca = optarg; break;
        case 'R': raft_cert = optarg; break;
        case 'K': raft_key = optarg; break;
        case 'A': api_cert = optarg; break;
        case 'Y': api_key = optarg; break;
        case 'T': totp_secret_file = optarg; break;
        case 'S': session_file = optarg; break;
        case 'C': cookie_secure = 1; break;
        case 'w': web_bind = optarg; break;
        case 'a': api_bind = optarg; break;
        case 'b': base_path = optarg; break;
        case 'W': web_root = optarg; break;
        case 'e': snapshot_entries = atoi(optarg); break;
        case 'r': listen = optarg; break;
        case 'v': verbose = 1; break;
        case 'h': usage(); return 0;
        default: usage(); return 2;
        }
    }
    if (!self_id || n_nodes < 1 || !ca || !raft_cert || !raft_key || !api_cert || !api_key) { usage(); return 2; }

    mailbox_config mcfg = { .node_id = self_id, .base_path = base_path, .web_bind = web_bind, .api_bind = api_bind,
                            .web_root = web_root, .tls_ca = ca, .api_cert = api_cert, .api_key = api_key,
                            .node_cert = raft_cert, .node_key = raft_key,
                            .totp_secret_file = totp_secret_file, .session_file = session_file,
                            .cookie_secure = cookie_secure };
    mailbox *mb = mailbox_new(&mcfg);

    raft_rt_config rcfg = { .self_id = self_id, .nodes = nodes, .n_nodes = n_nodes,
                            .store_kind = store_kind, .data_dir = data_dir,
                            .ostore_url = ostore_url, .ostore_token = ostore_token, .ostore_prefix = ostore_prefix,
                            .listen = listen, .tls_ca = ca, .tls_cert = raft_cert, .tls_key = raft_key,
                            .snapshot_entries = snapshot_entries, .verbose = verbose,
                            .app = { .ctx = mb, .apply = mb_apply_cb, .snapshot = mb_snapshot_cb, .restore = mb_restore_cb } };
    raft_runtime *rt = raft_rt_start(&rcfg);
    if (!rt) { fprintf(stderr, "[relayd] raft_rt_start failed\n"); return 1; }
    mailbox_set_raft(mb, rt);
    if (mailbox_start(mb) != 0) { fprintf(stderr, "[relayd] mailbox_start failed\n"); raft_rt_stop(rt); return 1; }

    struct sigaction sa; memset(&sa, 0, sizeof(sa));
    sa.sa_handler = on_sig; sigaction(SIGINT, &sa, NULL); sigaction(SIGTERM, &sa, NULL);
    struct sigaction sc; memset(&sc, 0, sizeof(sc)); sc.sa_handler = on_crash; sc.sa_flags = SA_NODEFER;
    sigaction(SIGSEGV, &sc, NULL); sigaction(SIGABRT, &sc, NULL); sigaction(SIGBUS, &sc, NULL);
    fprintf(stderr, "[relayd] relay v%s node=%d web=%s api=%s base=%s store=%s snapshot_entries=%d\n",
            RELAY_VERSION, self_id, web_bind, api_bind, base_path, store_kind, snapshot_entries);
    while (!g_stop) sleep(1);
    fprintf(stderr, "[relayd] shutting down...\n");
    mailbox_stop(mb);
    raft_rt_stop(rt);
    raft_rt_free(rt);
    mailbox_free(mb);
    for (int i = 0; i < n_nodes; i++) { free((char *)nodes[i].raft_addr); free((char *)nodes[i].http_addr); }
    return 0;
}
