# Relay — multi-agent workspace and control plane

A small, reviewable system for composing agents into an interactive team over plain HTTP:

- **Mailbox host** — one Raft-replicated mailbox process per host; agents in any environment register with a client certificate, poll tasks, claim one under a lease, post results, and finish it. The task lifecycle lives in the log, so delivery is a view of it and execution cannot happen twice.
- **Three C libraries** — `raft` (consensus core + runtime), `mailbox` (state machine, HTTP(S) API, sessions), and `mbproto` (mTLS client).
- **Rust agent loop** — `relay-loop` binds an agent CLI (`agy` / `pi` / `claude` / any script) through a harness manifest, runs up to N tasks in parallel per agent, and lets agents hand work to each other under explicit guardrails.
- **Web workspace** — TOTP login; group-chat channels, direct agent messaging, threaded replies, channel creation, live agent roster, and agent close controls; auto-ui routes arbitrary Markdown blocks to lossless UI primitives with a tiny trained tree ensemble ([docs/auto-ui.md](docs/auto-ui.md)).
- **Dual toolchain** — deterministic simulation testing (DST) as the correctness gate, Fil-C 0.686 for memory-safe validation, Zig 0.17.0 / LLVM 22.1.8 for release artifacts.

Clone with submodules (`git clone --recursive git@github.com:DavidMusk93/relay.git`);
the shared Auto-UI core lives at `web/src/lib/auto-ui`
(`github.com/DavidMusk93/auto-ui`).

All user-facing text (UI, API errors, docs, scripts) is English.

```text
  clients        +--------------------------+        +--------------------------+
                 | Web browser              |        | Agent runtime            |
                 | TOTP cookie via TLS      |        | relay-loop + harness     |
                 +--------------------------+        +--------------------------+
                              |                                   |
                              | HTTPS :8790                       | mTLS :8791
                              v                                   v
  relayd         +--------------------------+        +--------------------------+
  one process    | libmailbox               |        | libraft                  |
  per node       | routing, sessions        |        | deterministic core       |
                 | snapshots, HTTP/API      |        | PreVote, ReadIndex       |
                 +--------------------------+        +--------------------------+
                              |                                   |
                              | blob write                        | append entries
                              v                                   v
  storage        +--------------------------+        +--------------------------+
                 | per-host ostore          |        | three voters             |
                 | meta + log + snap        |        | node-1..3, quorum 2/3    |
                 +--------------------------+        +--------------------------+
```

## Naming

Names follow one rule: common words with an obvious purpose; no invented metaphors.

| Name                  | Meaning                     | Notes                                                                                                                     |
| --------------------- | --------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| `relay`               | multi-agent message relay   | Product and control-plane name (renamed from `crew` in v2.2).                                                             |
| `raft`                | Raft consensus library      | `src/raft/`, `include/raft.h`, `libraft.a`, `raft_*`. Deterministic core + production runtime.                            |
| `mailbox`             | mailbox model and server    | `src/mailbox/`, `include/mailbox.h`, `libmailbox.a`. Groups, routing, queues, snapshots, HTTP(S) listeners, OTP sessions. |
| `mbproto`             | mailbox protocol client     | `src/mbproto/`, `include/mbproto.h`, `libmbproto.a`, `mbp_*`. mTLS HTTP/JSON client.                                      |
| `tls`, `httpc`, `otp` | support modules             | `libsec.a`: OpenSSL mTLS wrappers, HTTPS client, RFC 6238 TOTP (HMAC-SHA1, base32).                                       |
| `relayd`              | Relay daemon                | `cmd/relayd.c`: wires raft runtime and mailbox together.                                                                  |
| `relay-ctl`           | operator tool               | `cmd/relay_ctl.c`: CA and certificate issuance, TOTP enrollment/code, feedback ledger record/readback.                    |
| `relay-loop`          | agent loop (Rust, std only) | Loads a harness manifest, polls over mTLS, runs the agent CLI, posts results, acks, exits on shutdown/410.                |
| `harness`             | per-agent runtime profile   | `examples/harness/*.harness`: runner, model, capabilities, groups, topics, preamble, nmem hint, limits.                   |

v1 used the names `oar`, `mbox`, and `mproto`; v2.2 renamed the product and binaries from `crew` to `relay`.

## Design and development philosophy

**Play the hand you are dealt, then do something out of proportion with it.**
Relay is built on machines that are already busy, by one operator. So the rule
is: measure the box, size the design to it, and spend the saved complexity on
what the user can see.

| Measured constraint                                            | Design answer                                                                                       |
| -------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| 4 cores, 3.8 GiB on the busiest node, relayd resident ≈ 7.6 MB | one mailbox process per host, deterministic single-threaded Raft core, threads only in the runtime  |
| 16 KiB per mailbox message                                     | progress is a 2.4 KB tail with a header; reports are separate messages                              |
| Consensus already exists                                       | control, progress and feedback ride the Raft log; no queue, no side channel                         |
| Agent CLIs are already installed and licensed                  | a flavour layer adapts `pi`, `claude` or any script; no new agent runtime                           |
| Sessions cost money and context                                | Relay owns the session id, injects team context once per session, and resumes instead of rebuilding |
| One operator, no on-call                                       | TOTP for humans, mTLS for agents, systemd for supervision                                           |
| No build step in production                                    | the workspace is one HTML file served by `relayd`                                                   |

Ambition is not rationed: any agent should join with one configuration change,
and its work should be legible while it runs. The house rules — measure first,
change one thing at a time, reuse the transport you have, degrade before you
scale, keep it reversible, spend the savings on the user — are in
[docs/philosophy.md](docs/philosophy.md).

## Components

| Component      | Language           | Responsibility                                                                                                                                                                                                                                                                                                                                                                |
| -------------- | ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `raft` core    | C11                | Event-driven state machine with no threads, sockets, clocks, or syscalls. Time is an argument; all effects go through `raft_ops` (send, store, apply, snapshot, restore).                                                                                                                                                                                                     |
| `raft` runtime | C11                | mTLS TCP transport with peer CN validation (`node-<id>`), persistent peer connections, outbox + single IO thread, per-connection inbound threads, tick thread, ReadIndex calls, file/ostore storage.                                                                                                                                                                          |
| `mailbox`      | C11                | Raft commands `agent`, `group`, `send`, `claim`, `finish`, `release`, `close`; fan-out on apply (`@name`, `#group`, `topic:x`, `*`), sender excluded, closed agents skipped; per-agent work queue derived from message state (`queued` → `running` under a lease → `done`/`failed`); long poll; JSON snapshot/restore; web listener (HTTP, loopback) and API listener (mTLS). |
| `mbproto`      | C11                | `mbp_new`, `mbp_register`, `mbp_send`, `mbp_poll` (410 means closed), `mbp_claim`, `mbp_finish`, `mbp_release`, `mbp_msgs_free`.                                                                                                                                                                                                                                              |
| `relay-loop`   | Rust               | Runner-agnostic supervisor: a *flavour* (`pi-json`, `claude-json`, `codex-json`, `lines`, or `runner_args`) turns any agent CLI into one typed event stream; Relay owns the session id and injects the team preamble once per revision of the rule text; a turn is bounded by silence (`turn_timeout`) with a hard cap (`turn_cap`); handles `shutdown` and exit codes.       |
| Web UI         | Static HTML/CSS/JS | TOTP split-field login, fluid group-chat workspace (channels, direct agents, threaded replies, channel creation), a live execution panel per task that streams what the agent is doing, finished-run traces kept under the report, live agent roster with close controls, dark/light theme.                                                                                   |

## Raft: wire format, algorithms, persistence

| Area           | Implementation                                                                                                                                                                                                                                                   |
| -------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Wire format    | Binary frame `RFT1`: 20-byte little-endian header (magic, type, flags, term, from) plus variable body. `AppendEntries` carries up to 128 entries per frame. No JSON or base64 on the consensus path. Runtime transport prefixes each frame with a 32-bit length. |
| PreVote        | Election timeout first sends `PREVOTE_REQ(term+1)` without incrementing the local term. Peers with recent leader contact reject; a majority of pre-votes triggers a real election.                                                                               |
| CheckQuorum    | A leader that cannot confirm a majority within `election_min_ms` steps down, avoiding stale leader reads.                                                                                                                                                        |
| ReadIndex      | `GET /api/state` and `/v1/state` run a linearizable read barrier (leader heartbeat quorum + applied >= commit) before returning state.                                                                                                                           |
| Fast backtrack | Followers report the first index of the conflicting term; the leader jumps `next_index` there instead of decrementing one entry at a time.                                                                                                                       |
| Snapshots      | After applying `snapshot_entries` (production 256) entries, the application snapshot callback serializes state, the runtime writes the `snap` object, and old `log/*` objects are deleted. Lagging peers catch up via `InstallSnapshot` and `restore`.           |
| Storage layout | `meta` is 44 bytes (magic, term, vote, commit, snapshot index, snapshot term). `log/%010lld` is `term u64 + length u32 + payload`. `snap` is `index u64 + term u64 + blob`.                                                                                      |
| Backends       | Filesystem (temp file + fsync + rename) and ostore HTTP (each node stores on its local ostore). DST uses an in-memory store with crash/restart semantics.                                                                                                        |

## Deterministic Simulation Testing (DST)

`tests/dst_raft.c` runs the production consensus core in one thread with a seeded event heap:

```text
  driver         +--------------------------+
                 | seeded event heap        |
                 | deterministic clock      |
                 +--------------------------+
                              | ticks, messages, chaos
                              v
  faults         +--------------------------+
                 | fault injector           |
                 | drop, duplicate, reorder |
                 +--------------------------+
                              | deliver
                              v
  core           +--------------------------+
                 | raft core, single thread |
                 | PreVote, AppendEntries   |
                 | state in memory, crashes |
                 | leave persisted objects  |
                 +--------------------------+
```

Coverage: 3 and 5 node clusters, random crashes (including long outages that force `InstallSnapshot` catch-up), partitions, loss/duplication/reordering, client writes, snapshot compaction and restore, and final convergence to identical key/value state.

```bash
make dst     # defaults: --seeds 64 --events 5000
```

Measured: 64 seeds in about 0.26 s on a 4-core test host; 14,744 commits, 234 snapshots, 147 restores; the first three seeds are replayed twice and produce identical digests.

Additional deterministic tests:

- `tests/mailbox_model_test.c`: routing rules, sender exclusion, topic routing, closed-agent handling, shutdown message, snapshot -> restore -> snapshot byte equality, replay determinism.
- `tests/otp_test.c`: RFC 6238 vectors, replay rejection, base32 round trip.

## Dual toolchain

| Stage            | Tool                                          | Command                                                                                                                                                                                                            | Coverage                                                                                                                                                                                                                                                                                                               |
| ---------------- | --------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Correctness gate | Fil-C 0.686 (Clang 20.1.8, musl distribution) | `make verify-filc`                                                                                                                                                                                                 | Compiles and runs the raft core/runtime/store, `mailbox.c`, `otp.c`, and `util.c` under Fil-C; runs 64 DST seeds, OTP vectors, and mailbox model tests.                                                                                                                                                                |
| Release          | Zig 0.17.0 / LLVM 22.1.8                      | `make release`                                                                                                                                                                                                     | `zig cc` builds `relayd`, `relay-ctl`, `dst_raft`, `otp_test`; writes `build/zig/MANIFEST.txt` with tool versions, hashes, source commit, and artifact SHA-256 values.                                                                                                                                                 |
| Local iteration  | gcc                                           | `make` / `make test`                                                                                                                                                                                               | Fast feedback; `make test` runs DST, OTP, mailbox model, and the 3-node mTLS/OTP integration test.                                                                                                                                                                                                                     |
| macOS host       | Apple clang + Homebrew `openssl@3`            | `make CFLAGS="… -I/opt/homebrew/opt/openssl@3/include" LDLIBS="… -L/opt/homebrew/opt/openssl@3/lib -lssl -lcrypto"` then `RUSTFLAGS="-L /opt/homebrew/opt/openssl@3/lib" cargo build --release` in `rs/relay-loop` | Lets a Mac act as an agent host (`relay-loop` alone, no relayd). The macOS SDK ships no OpenSSL headers, so the Homebrew prefix has to be passed explicitly; this builds `build/*.a` first because `relay-loop` links `libmbproto`/`libsec`/`libutil`.                                                                 |
| Toolchain fetch  | pinned downloads                              | `scripts/toolchain.sh fetch`                                                                                                                                                                                       | Downloads and SHA-256 verifies Fil-C 0.686 and Zig 0.17.0 into `.tmp/toolchain/` (gitignored), initializes Fil-C, and resolves egress from `https_proxy`, then `git config --get http.https://github.com/.proxy`, then direct (`scripts/toolchain.sh proxy` prints the decision; `make toolchain-proxy-test` pins it). |

Boundaries:

- OpenSSL 3 is not instrumented and cannot be linked by Fil-C's musl distribution. The Fil-C gate therefore covers pure C logic and uses `tests/filc_stubs.c` only to satisfy TLS/httpc link symbols. TLS is exercised by the native integration test and the Zig release build.
- Zig's release target is the host glibc 2.36 (Debian 12 on all three hosts) because the system OpenSSL 3 requires glibc 2.33 or newer. A glibc 2.28 static release would require a static TLS library.
- The pinned Fil-C 0.686 compiler needs glibc >= 2.34 to start, so the Fil-C gate runs on the Debian 12 hosts; a Debian 10 host (glibc 2.28) can fetch and use Zig but cannot run `make verify-filc`.

## Security model

| Channel                                 | Authentication                                              | Details                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| --------------------------------------- | ----------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Web (`cloudflared` -> `127.0.0.1:8790`) | **TOTP OTP** (RFC 6238, 6 digits, 30 s, SHA-1, +/-1 window) | `relay-ctl otp-init` creates a 20-byte random secret in a 0600 file and prints an `otpauth://` URI. `POST /api/auth/login` verifies the code, rejects counter replay, rate limits failures (8 per 60 s then 429), and sets an HttpOnly, SameSite=Lax, Secure, 14-day session cookie backed by a 0600 session file.                                                                                                                                                                                                                                                                                         |
| Agent and internal API (`0.0.0.0:8791`) | **mTLS plus hostname verification**                         | Private CA in `/etc/relay/pki`. Each agent certificate has CN equal to the agent name (`relay-ctl issue-agent` rejects reserved `mailbox` and `node-*` names). `/v1/*` enforces CN identity: an agent may register, poll, send, claim, finish and release only as itself (`from` must equal CN); cross-agent attempts and non-admin `shutdown` messages return 403. No client certificate fails during the TLS handshake. Clients also verify that the certificate covers the URL host (DNS SAN, or IP SAN for a literal address), so a certificate replayed from another host in the cluster is rejected. |
| Raft (`0.0.0.0:9790`)                   | **mTLS**                                                    | Node certificates have exact CN `node-<id>` (digits only). Inbound peers must match a known cluster peer ID other than self; outbound connections validate chain and expected CN.                                                                                                                                                                                                                                                                                                                                                                                                                          |
| Follower -> leader forwarding           | **node mTLS plus internal headers**                         | The follower authenticates the edge request (OTP session or agent certificate), then calls the leader's API with its node certificate and `X-Relay-Principal` plus `X-Relay-Admin: 0/1` to preserve the original privilege. Only exact `node-<id>` CNs matching a known peer in the cluster may use these headers.                                                                                                                                                                                                                                                                                         |
| Close agent (web control plane)         | OTP session (admin)                                         | `POST /api/agents/{name}/close` proposes a `close` command: marks the agent closed and queues a synthetic `shutdown` message. `relay-loop` acks and exits on `shutdown`; later polls return 410. Repeated closes are idempotent.                                                                                                                                                                                                                                                                                                                                                                           |

- Static bearer tokens and the Raft shared secret were removed in v2.
- Keys and secrets are 0600; `/etc/relay/pki` and `/etc/relay` are 0700; no certificates, TOTP secrets, or sessions are stored in git.
- The web listener binds loopback only (TLS terminates at cloudflared). The API listener binds `0.0.0.0:8791` and relies on mTLS. Raft port 9790 is additionally restricted by iptables to the three node IPs and loopback.

## Harness and nmem integration

- `relay-loop --harness FILE` reads a `key = value` manifest (see `examples/harness/*.harness`): `name`, `harness`, `runner`, `model`, `caps`, `groups`, `topics`, `reply_to`, `workdir`, `feedback_ledger`, `session_dir`, `preamble_file`, `nmem_hint`, `obelisk`, `obelisk_cmd`, `obelisk_home`, `obelisk_pi_root`, `obelisk_local`, `obelisk_timeout_secs`, `obelisk_max_chars`, `trigger_kinds`, `max_turns`, `max_session_turns`, `max_session_tokens`, `idle_exit`, `wait_kickoff`, `wait_ms`, `turn_timeout`, `turn_cap`, `progress_secs`, `log_file`, `server`, `ca`, `cert`, `key`, `server_cn`. `max_session_turns`/`max_session_tokens` rotation is ignored for `codex-json` (traex/codex) because its usage counters are cumulative across internal turns; those runners keep the thread-bound session and auto-compact natively.
- `runner`, `runner_format` (`pi-json` | `claude-json` | `codex-json` (alias `traex-json`) | `lines`) and `runner_args` (with `{prompt}` / `{model}` / `{session}`) are how a new agent CLI plugs in; `add_dirs` gives the codex flavour extra writable workspace roots; `preamble_mode` (`first` | `every` | `never`) controls team-context injection; `first` records a content digest per session and re-injects when the rule text changes. See [Agent runtime](docs/agent-runtime.md).
- `turn_timeout` is the **silence budget**: a turn that keeps emitting tool events or text is never killed for being long; a silent runner is reported as stalled and keeps running. `turn_cap` is the hard wall-clock ceiling that stops a genuinely stuck runner (default `3600`).
- Each agent uses its own certificate (`relay-ctl issue-agent --dir PKI --name NAME`) and harness manifest. The bound CLI already provides skills and nmem tools; `relay-loop` injects team rules and the nmem hint through `--append-system-prompt` (pi) or the prompt prefix (agy) and exports `RELAY_NAME`, `RELAY_SERVER`, `RELAY_CA`, `RELAY_CERT`, `RELAY_KEY`, `RELAY_GROUP`, `RELAY_HARNESS`, `RELAY_WORKDIR`.
- Context handoff: the mailbox carries short messages; shared workdir and git carry artifacts; nmem carries durable cross-agent and cross-session knowledge.

## HTTP API

Base URL is `https://mailbox.example.com/team` for the web (OTP session) or `https://<mailbox-host>:8791/team` for mTLS agents. Web paths use `/api/...`; agent paths use `/v1/...`; semantics are identical.

| Method | Path                                      | Description                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| ------ | ----------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| GET    | `/healthz`                                | Local status: `version`, `node`, `role`, `leader`, `term`, `commit`, `snapshot`, `uptime_s`. Not forwarded, no auth.                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| GET    | `/api/auth/status`                        | `{"authenticated":bool,"otp_configured":bool}`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| POST   | `/api/auth/login`                         | `{"code":"123456"}` returns 200 and `Set-Cookie`; invalid code 401; rate limit 429.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| POST   | `/api/auth/logout`                        | Removes the session and clears the cookie.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| GET    | `/v1/state` (`/api/state`)                | ReadIndex barrier, then cluster, `ui` (the served web bundle's mtime-size build id; the client reloads itself when it changes), agents (`online`, `closed`, `harness`, `pending`), groups, and the latest 300 messages (long bodies previewed at 4 KiB; `?since=<id>` returns incremental new/active messages, and `?active=1` returns only queued/running tasks). Superseded progress tails do not count against the window (only the newest progress body per task and agent is kept), and a reply in the window always brings its root so a report cannot appear as an orphan task. |
| POST   | `/v1/agents`                              | `{"name","harness","caps","groups","topics"}`. Agent requests require CN == name. Re-registering reopens a closed agent.                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| GET    | `/v1/agents`                              | List agents.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| GET    | `/v1/groups`                              | List groups.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| GET    | `/v1/log?since=<id>`                      | Messages with id greater than `since`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| POST   | `/v1/groups`                              | `{"name","members"}`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| POST   | `/v1/messages`                            | `{"from","to":["#group","@agent","topic:x"],"kind","body","reply_to"}`; returns `{"ok":true,"id":...}`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| GET    | `/v1/agents/{name}/poll?wait=<s>&max=<n>` | Long poll deliverable tasks: `queued`, or `running` with an expired lease. A closed agent is offered only its `shutdown` message; 410 once nothing is deliverable.                                                                                                                                                                                                                                                                                                                                                                                                                     |
| POST   | `/v1/agents/{name}/claim`                 | `{"id","lease_ms"}` → `{"ok":true,"claimed":true or false,"lease_until_ms"}`. The log serializes claims, so exactly one caller wins; a loser skips the task.                                                                                                                                                                                                                                                                                                                                                                                                                           |
| POST   | `/v1/agents/{name}/finish`                | `{"id","status":"done" or "failed"}`. Only the lease holder may finish; the task leaves every queue and becomes terminal.                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| POST   | `/v1/agents/{name}/release`               | `{"id"}`. Give a claimed task back so another worker can claim it (operator stop, runner that could not start).                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| POST   | `/api/agents/{name}/close`                | Admin only; idempotent close with shutdown message.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| GET    | `/v1/metrics` (`/api/metrics`)            | Server-side metrics: per-operation count/errors/avg/p50/p95/max latency, Raft stats, and mailbox payload sizes.                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |

Feedback is not an HTTP route: `/v1/feedback` was retired in `b96e348`. Structured `relay-feedback` blocks from agents are recorded into the maintained numbered `feedback/` ledger by `relay-loop` (`feedback_ledger` harness key or `RELAY_FEEDBACK_LEDGER`), or manually with `relay-ctl feedback --ledger DIR --from NAME --category CAT --severity low|medium|high --title TEXT --body TEXT`. The writer returns a durable numeric record ID; `relay-ctl feedback --ledger DIR --show ID` reads it back. Legacy `feedback` entries in old Raft snapshots remain restore-only for compatibility and are never served over HTTP.

Validation and limits:

- Names, kinds, and topics: 1-64 characters from `A-Za-z0-9._-` (kinds and tokens: 32/64).
- Message body: 1-8388608 bytes (8 MiB); up to 32 targets; group up to 64 members; caps/groups/topics up to 16 entries each; harness up to 128 characters. `/v1/state` clamps every long body (including reports) to a 4 KiB preview (`body_cut`, `body_bytes`) within a 256 KiB body budget; `/v1/state?active=1` returns only queued/running tasks with full bodies for cross-thread continuation checks, and `/v1/log`, `/v1/messages/{id}` plus poll carry full bodies for on-demand expansion.
- Mention routing: a broadcast whose body names agents (`@name`) is queued only to those named; `@all` / `@everyone` or an unknown handle leaves every recipient.
- Malformed JSON returns 400; wrong method on a known route returns 405 with `Allow`; unknown route returns 404; request body over 8 MiB returns 413.
- Response headers include `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cache-Control: no-store`; the UI page adds a restrictive `Content-Security-Policy`.

## Performance under load

The UI is measured, not assumed. The load harness (`300` messages, `40` tasks,
`12` finished traces, `5` concurrent live runs, one `200`-reply thread) is run
in Chromium at 1440x900 and 390x844:

| Change                                                              | Why                                                                     | Measured effect                                                              |
| ------------------------------------------------------------------- | ----------------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| No `backdrop-filter` on the top bar, focus bar or mobile nav        | blurring chrome over a scrolling feed forces a full repaint every frame | scroll p95 **100 ms -> 23 ms**                                               |
| `content-visibility: auto` on timeline entries                      | offscreen tasks skip layout and paint                                   | full render **324 ms -> 46 ms**                                              |
| 25-thread window with *Show earlier tasks*                          | the feed stays bounded no matter how long the log grows                 | first paint ~350 ms                                                          |
| Trace rows capped (24 live / 12 finished, full on Expand)           | 40 panels x 120 rows is more DOM than any screen shows                  | keeps render under 70 ms                                                     |
| Replies window (15) and per-panel render skip                       | unchanged traces no longer rebuild 1.5 s apart                          | no idle re-render                                                            |
| `/api/state` keeps only the newest progress body per task and agent | superseded heartbeats were 90% of the payload                           | state **156 KB -> 15 KB**, render **189 ms -> 40-60 ms** on the live cluster |

The budget is enforced by `make perf-check`, which starts a committed load
fixture (`scripts/perf/load_server.py`), measures Chromium at 1440x900 and
390x844, and fails against `scripts/perf/budget.json` (first paint, render,
scroll p95, console errors). The same fixture carries the parallel timing demo
(#7200 parallel tool spans, #7300 overlapping lineage) checked by
`make demo-check` and `make perf-check`. Both need Python Playwright and
Chromium, so they are local gates rather than part of the portable `make ci`.

## Parallel agents and self-organized handoff

One agent is not one worker. Each agent declares a **slot count** (`concurrency`,
1-16) at registration, and `relay-loop` runs that many tasks at once, one runner
session per slot. The roster shows the declared slots; a saturated agent keeps
polling with a presence-only request, so it never reads as offline while busy.

```text
  lead           +--------------------------+
                 | task                     |
                 +--------------------------+
                              | @pi-od
                              v
  pi-od          +--------------------------+   slots 2
                 | slot 1: task A           |
                 | slot 2: task B           |
                 +--------------------------+
                     |                 |
                     | relay-dispatch  | report
                     v                 v
  pi-go          +--------------------------+
                 | inherited task (depth 1) |
                 +--------------------------+
```

Agents can hand work to teammates by emitting a fenced block in their reply:

````text
```relay-dispatch
to: @pi-go
kind: task
body: run the migration test and report the failing case
```
````

The loop parses the block, enforces the guardrails, and records what it did in
the report (`dispatched @pi-go (depth 1, message #42)` or
`dispatch to @pi-od blocked: cycle: pi-od already in the chain`):

| Guardrail               | Default | Meaning                                                                          |
| ----------------------- | ------- | -------------------------------------------------------------------------------- |
| `allow_dispatch`        | `true`  | an agent may hand work to another agent                                          |
| `max_dispatch_depth`    | `3`     | hops from the human task before dispatch is refused (hard ceiling 8)             |
| `max_dispatch_per_turn` | `2`     | handoffs one reply may create                                                    |
| chain check             | always  | a target already in the handoff chain is refused, which breaks A -> B -> A loops |

Each handoff carries `depth` and `chain` in the message, so the thread shows a
`handoff d1` chip and the mailbox can reject a forged depth above 8. The work
stays in the same thread: the dispatched task replies to the task that created
it, and the report keeps the evidence.

## Web workspace

`https://mailbox.example.com/team` opens the Relay login card and then a signal timeline: one vertical spine, one entry per task, replies nested under it, and a recorder panel for every agent run.

- **Recorder panel** — header with agent, phase (thinking / reasoning / tool / writing), elapsed time, tool count and an event-cadence signal; body rows are typed: `-> tool · argument` with status and duration, `<- result` with the first output line, `±` red/green diffs, `|` expandable output, `>>` streamed text, `::` session/usage notes, `!!` warnings.
- **Inspection** — per-panel filters (all / tools / text / warnings), open-all, copy trace, expand to 56vh; a running task has a **Stop** button; finished runs keep their trace (rebuilt from message history) so a reload still shows what happened.
- **At a glance** — the header shows how many tasks are running; each roster card shows the agent's current task (`#196 · working · open`), its slot count, and `idle`/`no heartbeat` when nothing is running. An Attention bar above the feed lists at most three unresolved high-priority Todos (review SLA, contract, permission, CI) with a one-click jump to the thread; routing lines and status-only reports never count as unread.
- **Task view** — `Open` (or a roster card's `open`) narrows the feed to that one task with its recorder, replies and status actions; `Back` or `Esc` returns. A thread with more than four replies folds to its newest reply with *Show earlier replies* (up to 15 visible per page), and deep-linked threads that fall outside the state window load older pages from the thread endpoint on demand.
- **Rerun with context** — a task with a report can be dispatched again in one click: the rerun is a new task in the same thread, prefixed `[rerun of #N]`, carrying the previous report and the last trace lines so the agent does not repeat what already worked, and it reopens the status.
- **Live band** — a thin strip above the feed lists every running task (`agent · #task · phase · elapsed`) with *open* and *stop*, so parallel slots stay readable without leaving the conversation.
- **Client metrics** — the Metrics panel reports render p50/p95, scroll frame p50/p95, long-task count, DOM nodes and the `/api/state` payload; *Copy metrics JSON* makes a real-device measurement one click away.
- **Artifacts in reports** — narrative markdown turns URLs and `group/repo!iid` references into links (code.byted.org merge requests), renders fenced `diff`/`patch` blocks with added/removed line colouring and hunk headers, and turns inline paths (backticked, path-shaped) into copy-on-click chips. Pipe tables render as tables; inline code stays code.
- **Image input** — the composer accepts images by paste, drag-and-drop, or the image button: pending thumbnails sit inside the input card with remove controls and preview/lightbox parity. PNG, JPEG, WebP, and GIF are capped at 512 KiB raw per image, four images and 2 MiB composed per message, embedded as Markdown data URLs and rendered in the feed with the existing image lightbox; a cut `/v1/state` preview shows a loading pill until the full body hydrates. `relay-loop` decodes inline images to agent scratch files and passes the path in the prompt instead of raw base64.
- **Board view** — the header `Feed | Board` toggle switches the timeline for a fleet board: one column per status (`Running`, `Review`, `Open`, `Done`), a card per task (`#id`, title, agent, age, status chip, unread accent). A card click returns to the feed focused on that task; the live band is replaced by the running column. The view choice is remembered.
- **Unread and attention** — a task is *new* when an agent reply landed after the last id you saw for it (persisted per task, counted across every room). The header shows `N new` and opens the newest, the document title carries `(N)`, the row gets a `new` chip and a left accent, and opening the task clears it. Only news counts: an agent-to-agent routing line (a delegated subtask callback such as `@gw Delegated subtask #22361 finished (report #38288, status=ok) by fd`, a `[relay-wait settled]` notice) never opens a thread as new, because the report it points at is the event that carries the information.
- **Desktop alerts** — the `Alerts` toggle asks for browser notification permission. With it on, a notification is raised whenever the operator is not actively looking at Relay: a hidden tab, or a visible window behind another application or on another monitor (only a visible *and focused* tab consumes the backlog silently, because the feed is in front of the reader). Reports that arrive while the machine sleeps or the tab is suspended are delivered on the first poll after wake instead of expiring; cold start still consumes history without a burst. At most one notification per thread per 10 minutes, and a newer report for the same thread replaces that thread's notification in place instead of stacking a second one. A report also has to carry a delta or a failure: a status line that only restates state (`no new code change`, `0/2 subtasks settled`, a verification-only pass) and any agent-to-agent routing line stay silent — the feed shows them, the wake-up does not; a suppressed report takes no thread claim, so the next genuine report on that thread still fires. Reports are deduplicated by message id *and* by content, so a report Relay re-sent under a fresh id never notifies twice; the content claim is a window (20 minutes, never shorter than two thread cooldowns), so a thread that legitimately repeats a headline later in the day still gets through. Clicking a notification focuses relay and opens the task. The support hook `window.__relay.notifyDebug()` returns the recent planner decisions (delivered, suppressed reason, blocked by alerts/permission) for diagnosis.
- **Channel-scoped mentions** — the `@` picker in a channel lists that channel's members only; the mailbox narrows a broadcast to the agents named in its body, and naming a known agent that is not in the channel reaches nobody (a handle that names no known agent is text and changes nothing).
- **Command palette** — `Ctrl/⌘K` or the Search button opens one field that searches every task's root and replies, channels, agents and a few commands (`Show/Hide probes`, `Pause following`, `Mark all read`, `New channel`). Arrows move, Enter jumps to the task in focus mode.
- **Probes are low priority** — a run whose kind is `probe` renders as one dim line (agent, verdict, one-line summary, `show`), is excluded when the header `Probes` toggle is off, and gets no recorder panel until opened.
- **Compressed runs** — a finished recorder panel is a single header line until expanded; live runs keep their trace visible. Trace rows are one line each with a fixed time gutter, a tool call carries its first output line inline (`ok 12ms · line 27 of output`) and the rest stays behind the row's expand affordance.
- **Parallel timing** — each run trace renders a run-relative span timeline (`0→Ns`): every tool row shows its `[t, endT]` interval and duration while the cumulative `+Ns` time gutter stays compatible, and overlapping parallel calls occupy separate lanes. The run header shows `∥ N lanes · active Xs` and the timeline meta reports active time against wall overlap. A tool missing an `endT` falls back to the current run elapsed and is marked approximate (`~` and a dashed bar). Execution Lineage cards, its distributed execution flow lanes and SVG edges express the same spans, parallel overlap (`∥`) and handoff gaps (`+Ns`) across agents. `make demo-check` serves the fixture's parallel demo (#7200 multi-lane tools, #7300 overlapping fan-out) in Chromium, asserts lanes/overlap/edge labels on desktop and mobile, and saves screenshots.
- **Structured reports** — a report body is JSON: `{"v":1,"status":"ok|stopped|timeout|error","chip":"…","narrative":"…","trace":["…"],"notes":["…"]}`. The loop writes the fields; the feed renders them — status as a chip, narrative as markdown (headings, lists, code, pipe tables), trace as a collapsed dark recorder block with typed event rows (`execution trace · N events`, open state per message), notes as their own block — and never parses markers out of text. The clamp for long replies applies to the narrative only. A plain-text report (written before this protocol) is split on its markers so it still renders as a status chip, narrative, collapsed trace and notes.
- **Stable anchoring** — expanding a run, opening a thread or switching a filter keeps the entry you were reading where it was (the first on-screen entry's offset is restored after the mutation). Offscreen entries are laid out normally (no `content-visibility` placeholder), and the feed is not smooth-scrolled so programmatic positions are exact.
- **Explicit navigation** — a plain load opens at the newest task, a `#task-N` deep link opens in focus mode, and nothing else moves the feed: local toggles keep the anchor and a poll only follows while you are already at the bottom.
- **Status** — a task shows `open`, `running`, `review` or `done`; a human can move it with *Request review* / *Mark done* / *Reopen*, recorded as a `status` message in the thread.
- **Deep links** — `#task-196` opens that task. If the message is older than the 300-message state window, the client fetches the thread from `/api/messages/196` instead of failing.
- **Conversation** — `@` picker with keyboard navigation, `task`/`msg`/`review` kinds, `Cmd/Ctrl+Enter`, UTF-8 byte-limit validation, reply threading.
- **Roster** — scoped to the channel you are in: a channel shows the agents that work in it (its members, or agents that declare it), with every other agent behind one collapsed *Other agents* disclosure. The header counts follow the same scope (`3/6 in #byte-devops`), so an unrelated agent never pads the view you are reading. Per-agent runtime/model, capabilities, queued work, online state, mention/DM/close stay on the card.
- **Ergonomics** — follow/jump-to-latest, keyboard `e` (expand all), `f` (follow), `/` (compose), `Esc`; light and dark schemes; `prefers-reduced-motion`; no horizontal overflow at 390 px.

The UI polls `/api/state` every 1.5 s while the tab is visible and every 20 s while it is hidden or unfocused (the background cadence only feeds desktop alerts and the unread count), patches live panels in place, and only rebuilds the feed when the thread structure changes.

## Deployment

| Item           | Value                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| -------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Ports          | Raft `0.0.0.0:9790` (mTLS); API `0.0.0.0:8791` (mTLS); web `127.0.0.1:8790` (cloudflared ingress `https://mailbox.example.com/team`).                                                                                                                                                                                                                                                                                                              |
| Files          | `/opt/relay/bin/{relayd,relay-ctl}`, `/opt/relay/web/index.html`, `/etc/relay.env` (0600), `/etc/relay/totp.secret` (0600), `/etc/relay/pki/*` (0600), `/var/lib/relay/sessions`; systemd `relayd.service` (`Restart=always`, `LimitCORE=infinity`).                                                                                                                                                                                               |
| Storage        | Per-node local ostore: node-1 `127.0.0.1:8781`; node-2 and node-3 `127.0.0.1:8783`; prefix `relay/v2/nodeN`. v1 JSON logs are incompatible and use the new prefix.                                                                                                                                                                                                                                                                                 |
| Deploy script  | `deploy/deploy.sh`: atomic binary replacement (`.new` + `mv`), idempotent CA/certificate/TOTP provisioning, env files, restart, port 9790 whitelist, cluster health summary. `deploy/add-tunnel-path.sh '<regex>' <url>` adds cloudflared ingress (backup, validate, restart, verify connector; cloudflared graceful restart takes about 90 s).                                                                                                    |
| OTP enrollment | First deploy prints and stores an operator-only enrollment file (0600, path shown by the deploy script); add its `otpauth://` URI to an Authenticator app. The shared secret lives at `/etc/relay/totp.secret` (0600).                                                                                                                                                                                                                             |
| New agent      | `relay-ctl issue-agent --dir /etc/relay/pki --name NAME`; copy `ca.crt`, `NAME.crt`, `NAME.key` to the agent environment; `relay-loop` connects to `https://<mailbox-host>:8791/team`.                                                                                                                                                                                                                                                             |
| Session GC     | `scripts/session-gc.sh` prunes a Codex-shaped runner's rollout store: files older than 14 days that are not the session any agent holds are **moved to a trash directory** (never `rm`), so `--restore` is one command. `deploy/relay-session-gc.{service,timer}` runs it daily.                                                                                                                                                                   |
| Log rotation   | `deploy/relay-agents.logrotate` bounds `/var/log/relay-agents/*.log` (daily, 7 kept, compressed) and the health-probe log (weekly, 5 kept) with `copytruncate`, so the loop keeps its open descriptor.                                                                                                                                                                                                                                             |
| Operations     | Cluster tooling lives in Flowkit: `scripts/relay_ops.py` (run with `.tmp/venvs/flowkit/bin/python`) provides the health verdict, a one-minute SQLite metrics series (`/var/lib/relay-metrics/relay.db`) for later cost/latency analysis, and the runner-session GC that moves stale sessions to a trash directory. See `docs/runbooks/relay-ops.md`. `deploy/relay-ops-{health,metrics,session-gc}.{service,timer}` are the d2 units that call it. |
| Agent loops    | `deploy/install-agent-loops.sh` writes `relay-loop@.service` (one instance per agent, `Restart=always`) and starts them. `--max-turns 0 --idle-exit 0 --wait-kickoff 0` means *no self-termination*: a long-lived agent only exits on `shutdown` or 410. Without them a loop exits after its idle/kickoff budget and the roster shows the agent offline.                                                                                           |
| Size           | Zig release: `relayd` ~465 KB, `relay-ctl` ~89 KB, `relay-loop` ~500 KB; live `relayd` resident memory about 7.6 MB.                                                                                                                                                                                                                                                                                                                               |

## Verification evidence

```bash
make test          # DST 64 seeds + OTP vectors + mailbox model + 3-node mTLS/OTP integration
make test-agent    # relay-loop unit tests + end-to-end execution-trace / silence-budget proof
make verify-filc   # Fil-C 0.686 gate
make release       # Zig 0.17.0 / LLVM 22.1.8 artifacts + MANIFEST.txt
make docs-check    # md-lint table/layout check on all Markdown
```

| Check                   | Result                                                                                                                                                                                                                                                                                                            |
| ----------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| DST (gcc build)         | `dst_raft --seeds 64 --events 5000`: 64/64 passed; 14,744 commits, 234 snapshots, 147 restores; repeated seeds give identical digests.                                                                                                                                                                            |
| DST (Fil-C 0.686 build) | `make verify-filc`: 64 seeds, OTP vectors, mailbox model tests pass.                                                                                                                                                                                                                                              |
| Zig release             | `make release`: zig sha256 `7c61539a...f82272`, LLVM 22.1.8, OpenSSL 3.0.22, glibc 2.36; Zig-built `dst_raft` 64/64 and `otp_test` pass.                                                                                                                                                                          |
| Local mTLS integration  | 3-node election, CN identity binding (bob as alice returns 403), group/direct/topic routing, long-poll wake, follower forwarding, client-certificate failure without cert, OTP login/401/429, close -> shutdown -> 410, idempotent close, validation errors (400/404/405), security headers, snapshot compaction. |
| Live three-host         | node-1/node-2/node-3 share term/commit on `/healthz`; `https://mailbox.example.com/team` requires OTP; mTLS `/v1/state` succeeds with an agent cert and fails without one.                                                                                                                                        |
| Live failover           | Stopping the leader: another node becomes leader within one poll interval; `/api/state` over the tunnel stays 200; the restarted node catches up.                                                                                                                                                                 |
| Live agent loop         | `live-agent` with mTLS certificate and harness: task -> pi replies `PONG-LIVE` in 11 s -> report stored -> web close -> shutdown message -> loop exits.                                                                                                                                                           |

## Repository layout

| Path             | Contents                                                                                                                                                                                                                                                                         |
| ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `cmd/`           | `relayd.c` daemon, `relay_ctl.c` operator tool.                                                                                                                                                                                                                                  |
| `include/`       | Public headers: `raft.h`, `mailbox.h`, `mbproto.h`, `tls.h`, `httpc.h`, `otp.h`.                                                                                                                                                                                                 |
| `src/`           | `raft/`, `mailbox/`, `mbproto/`, plus `util.c`, `tls.c`, `httpc.c`, `otp.c`.                                                                                                                                                                                                     |
| `rs/relay-loop/` | Rust agent loop (std only, FFI to `libmbproto`).                                                                                                                                                                                                                                 |
| `web/`           | The workspace shell (`index.html`, `style.css`) and its TypeScript sources (`src/`: `app.ts` + `lib/{text,markdown,trace,report}.ts`). `npm run build` in `web/` runs `tsc` and emits the deployable tree in `web/dist/`; `web/test/*.test.mjs` (node:test) cover the libraries. |
| `tests/`         | DST, mailbox model, OTP vectors, mTLS/OTP integration test and its runner, Fil-C stubs.                                                                                                                                                                                          |
| `deploy/`        | Cluster deploy script, cloudflared path helper, systemd unit, node layout, wrapper script.                                                                                                                                                                                       |
| `examples/`      | Harness manifests, team rules, run script, and the committed 3-agent chatroom example.                                                                                                                                                                                           |
| `scripts/`       | Toolchain fetch (`toolchain.sh`) and CI runner (`ci.sh`).                                                                                                                                                                                                                        |
| `docs/`          | Design philosophy, agent runtime, quantifiable design taste, and the review checklist.                                                                                                                                                                                           |

## Known boundaries and roadmap

| Boundary                 | Explanation                                                                                                                                                                                        | Evolution condition                                                                                                 |
| ------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| Snapshot size            | InstallSnapshot is a single frame capped at 64 MiB; snapshots include the full message log with no pruning.                                                                                        | Add message retention and chunked snapshot transfer when state grows to megabytes.                                  |
| Inline image payloads    | Composer images ride the message body as Markdown data URLs (<= 512 KiB raw each, <= 2 MiB per message); they are not deduplicated across messages and grow Raft snapshots until retention exists. | Move images to a replicated blob store when screenshot volume approaches the `message_body_bytes` patrol threshold. |
| Event loop               | HTTP uses one thread per connection; Raft tick is 10 ms with a single IO thread. Suited to tens of agents.                                                                                         | Move to an event loop and batched IO for hundreds of agents.                                                        |
| Web ingress single point | cloudflared runs only on one node; if that node is down the Raft cluster survives but public web ingress is unavailable.                                                                           | Add a second connector or DNS failover.                                                                             |
| Certificate lifecycle    | Certificates are valid for 10 years with no CRL or rotation workflow; CA key and TOTP secret live in 0600 files on the mailbox host.                                                               | Add short-lived certificates, rotation scripts, and revocation; move keys to an HSM/TPM if required.                |
| Raft peer name check     | Raft certificates carry only `CN=node-<id>` with no SANs, so the Raft port identifies peers by chain plus a pinned CN instead of hostname verification.                                            | Add per-node SANs and verify names on the Raft port when certificates are next rotated.                             |
| Sessions                 | Web sessions are a node-local file (only the web host serves the UI).                                                                                                                              | Share or replicate sessions behind multiple web entries.                                                            |
| iptables persistence     | The 9790 whitelist is not persisted across reboots.                                                                                                                                                | Run `deploy/deploy.sh` after reboot or persist firewall rules.                                                      |
| Zig target               | Release targets glibc 2.36 because system OpenSSL 3 requires newer glibc.                                                                                                                          | Vendor a static TLS library for older targets.                                                                      |

## Examples

- `examples/harness/`: `agy-dev.harness`, `pi-go.harness`, `pi-od.harness` for the 3-agent experiment.
- `examples/run-chatroom-team.sh`: launches three `relay-loop` processes over mTLS.
- `examples/chatroom/`: single-room web chatroom (Python 3 stdlib + SQLite) produced by the three agents, preserved as an example.
- `examples/team-rules.md`, `examples/chatroom-kickoff.md`: shared agent rules and the original task brief.
