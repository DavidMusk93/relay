/* crewd — Raft-replicated agent mailbox daemon (uses oar + mbox). */
#define _GNU_SOURCE
#include "oar.h"
#include "mbox.h"
#include "util.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#include <unistd.h>
#include <getopt.h>
#include <libgen.h>

static volatile sig_atomic_t g_stop = 0;
static void on_sig(int sig) { (void)sig; g_stop = 1; }

static void usage(void) {
    fprintf(stderr,
        "crewd --id N --node ID,RAFT_HOST:PORT,HTTP_HOST:PORT [--node ...]\\n"
        "      --store file --data-dir DIR\\n"
        "      | --store ostore --ostore-url URL --ostore-token TOKEN --ostore-prefix PREFIX\\n"
        "      [--http-bind 0.0.0.0:8790] [--base-path /team] [--token TOKEN]\\n"
        "      [--raft-secret S] [--web-root DIR]\\n");
}

int main(int argc, char **argv) {
    int self_id = 0;
    oar_node nodes[16]; int n_nodes = 0;
    memset(nodes, 0, sizeof(nodes));
    const char *store_kind = "file";
    const char *data_dir = NULL, *ostore_url = NULL, *ostore_token = NULL, *ostore_prefix = "crew/raft";
    const char *http_bind = NULL, *base_path = "/team", *token = getenv("CREW_TOKEN");
    const char *raft_secret = getenv("CREW_RAFT_SECRET");
    const char *web_root = "/root/crew/web";

    static struct option lopts[] = {
        { "id", required_argument, 0, 'i' },
        { "node", required_argument, 0, 'n' },
        { "store", required_argument, 0, 's' },
        { "data-dir", required_argument, 0, 'd' },
        { "ostore-url", required_argument, 0, 'u' },
        { "ostore-token", required_argument, 0, 'k' },
        { "ostore-prefix", required_argument, 0, 'p' },
        { "http-bind", required_argument, 0, 'b' },
        { "base-path", required_argument, 0, 'B' },
        { "token", required_argument, 0, 't' },
        { "raft-secret", required_argument, 0, 'r' },
        { "web-root", required_argument, 0, 'w' },
        { "help", no_argument, 0, 'h' },
        { 0, 0, 0, 0 }
    };
    int o;
    while ((o = getopt_long(argc, argv, "i:n:s:d:u:k:p:b:B:t:r:w:h", lopts, NULL)) != -1) {
        switch (o) {
        case 'i': self_id = atoi(optarg); break;
        case 'n': {
            if (n_nodes >= 16) { fprintf(stderr, "too many nodes\\n"); return 2; }
            char *spec = xstrdup(optarg);
            char *c1 = strchr(spec, ','); if (!c1) { fprintf(stderr, "bad --node (need id,raft,http)\\n"); return 2; }
            *c1 = 0;
            char *c2 = strchr(c1 + 1, ','); if (!c2) { fprintf(stderr, "bad --node (need id,raft,http)\\n"); return 2; }
            *c2 = 0;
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
        case 'b': http_bind = optarg; break;
        case 'B': base_path = optarg; break;
        case 't': token = optarg; break;
        case 'r': raft_secret = optarg; break;
        case 'w': web_root = optarg; break;
        case 'h': usage(); return 0;
        default: usage(); return 2;
        }
    }
    if (!self_id || n_nodes < 1) { usage(); return 2; }
    const char *self_http = NULL, *self_raft = "";
    for (int i = 0; i < n_nodes; i++) if (nodes[i].id == self_id) { self_http = nodes[i].http_addr; self_raft = nodes[i].raft_addr; }
    if (!self_http) { fprintf(stderr, "self id %d not in --node list\\n", self_id); return 2; }

    oar_store *store = NULL;
    if (!strcmp(store_kind, "file")) {
        if (!data_dir) { fprintf(stderr, "--data-dir required for file store\\n"); return 2; }
        store = oar_store_file(data_dir);
    } else if (!strcmp(store_kind, "ostore")) {
        if (!ostore_url || !ostore_token) { fprintf(stderr, "--ostore-url and --ostore-token required\\n"); return 2; }
        store = oar_store_ostore(ostore_url, ostore_token, ostore_prefix);
    } else { fprintf(stderr, "unknown --store %s\\n", store_kind); return 2; }
    if (!store) { fprintf(stderr, "store init failed\\n"); return 1; }

    oar *raft = oar_new(self_id, nodes, n_nodes, store, raft_secret);
    if (!raft) { fprintf(stderr, "oar_new failed\\n"); return 1; }
    mbox *mb = mbox_new();
    mbox_set_node_id(mb, self_id);
    mbox_set_base_path(mb, base_path);
    mbox_set_auth_token(mb, token);
    mbox_set_web_root(mb, web_root);
    mbox_attach(mb, raft);

    if (oar_start(raft) != 0) { fprintf(stderr, "oar_start failed (raft port in use?)\\n"); return 1; }
    char bindbuf[256];
    if (!http_bind) {
        const char *c = strrchr(self_http, ':');
        snprintf(bindbuf, sizeof(bindbuf), "0.0.0.0:%s", c ? c + 1 : "8790");
        http_bind = bindbuf;
    }
    if (mbox_http_start(mb, http_bind) != 0) { fprintf(stderr, "mbox_http_start failed on %s\\n", http_bind); return 1; }

    struct sigaction sa; memset(&sa, 0, sizeof(sa));
    sa.sa_handler = on_sig; sigaction(SIGINT, &sa, NULL); sigaction(SIGTERM, &sa, NULL);
    signal(SIGPIPE, SIG_IGN);

    fprintf(stderr, "[crewd] node=%d raft=%s http=%s base=%s store=%s\\n",
            self_id, nodes[0].raft_addr ? "" : "", http_bind, base_path, store_kind);
    fprintf(stderr, "[crewd] ready (pid %d)\\n", (int)getpid());
    while (!g_stop) sleep(1);
    fprintf(stderr, "[crewd] shutting down...\\n");
    mbox_http_stop(mb);
    oar_stop(raft);
    mbox_free(mb);
    oar_free(raft);
    oar_store_free(store);
    for (int i = 0; i < n_nodes; i++) { free((char *)nodes[i].raft_addr); free((char *)nodes[i].http_addr); }
    return 0;
}
