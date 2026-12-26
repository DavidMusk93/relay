# Review checklist

Use this checklist when reviewing Relay changes, especially from another agent. Every item should be checked against the actual diff and real command output.

## 1. Gates

| Gate             | Command                                                         | Expected                                                            |
| ---------------- | --------------------------------------------------------------- | ------------------------------------------------------------------- |
| Native build     | `make`                                                          | Clean build, no warnings                                            |
| Full test suite  | `make test`                                                     | DST 64 seeds, OTP vectors, mailbox model, 3-node mTLS/OTP test pass |
| Fil-C validation | `make verify-filc`                                              | Fil-C 0.686 build and tests pass                                    |
| Release build    | `make release`                                                  | `build/zig/MANIFEST.txt` written with tool and artifact hashes      |
| Markdown layout  | `make docs-check`                                               | `md-lint check` and `format --check` pass                           |
| Code taste       | `code-lint check --file <path>`                                 | No findings on every changed source file                            |
| MR narrative     | `mr-lint check --file <body> --branch <branch>`                 | `valid: true` on feature-branch MRs                                 |
| Memory draft     | `nmem-lint check --input <draft> --unit-type <t> --profile <p>` | `valid: true` before `memory_add`                                   |
| All gates        | `./scripts/ci.sh`                                               | Exit 0                                                              |

## 2. Consensus core (`src/raft/raft_core.c`)

| Area            | What to verify                                                                                                                                            |
| --------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Determinism     | No clock, socket, thread, or syscall calls. All effects go through `raft_ops`. Same seed produces same DST digest.                                        |
| Election safety | At most one leader per term; PreVote does not bump the term; CheckQuorum steps down a stale leader.                                                       |
| Log safety      | Conflict backtracking uses the first index of the conflicting term; committed entries are never truncated.                                                |
| ReadIndex       | A read barrier requires leader heartbeats from a majority in the current term and `applied >= target`.                                                    |
| Snapshots       | `snap` index and term are persisted with meta; compaction deletes only entries covered by the snapshot; InstallSnapshot replaces state through `restore`. |

## 3. Runtime and transport (`src/raft/raft_runtime.c`, `src/raft/raft_store.c`)

| Area      | What to verify                                                                                                                                    |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| mTLS      | Raft peers validate certificate chain and `node-<id>` CN in both directions.                                                                      |
| Lifecycle | `raft_rt_stop` wakes the tick thread, interrupts active inbound connections, joins all threads, and waits for connection threads before teardown. |
| Locking   | Core calls happen under the runtime mutex; response handling and tick are serialized.                                                             |
| Storage   | File store writes with fsync and atomic rename; ostore store checks HTTP status and treats 404 as missing.                                        |

## 4. Mailbox and API (`src/mailbox/mailbox.c`)

| Area          | What to verify                                                                                                                                                                                                                                                                                                                                         |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Identity      | Agent certificate CN must match the agent name for register, send, poll, and ack; `relay-ctl issue-agent` rejects reserved `mailbox` and `node-*` CNs. Forwarded requests only trust exact `node-<id>` CNs belonging to known cluster peers, preserve `X-Relay-Admin`, and never gain admin silently. Non-admin agents cannot send `kind: "shutdown"`. |
| Routing       | Group/topic/broadcast fan-out excludes the sender and closed agents; direct messages to closed agents are skipped; close queues one shutdown message and is idempotent.                                                                                                                                                                                |
| Validation    | Names, kinds, topics, targets, body size, list sizes, and request size are bounded with 400/413 responses.                                                                                                                                                                                                                                             |
| HTTP behavior | Wrong method returns 405 with `Allow`; unknown route 404; malformed JSON 400; closed empty queue 410; security headers present.                                                                                                                                                                                                                        |
| Auth          | TOTP replay counter, +/-1 window, failure rate limit, session expiry, HttpOnly/Lax/Secure cookie, logout removal.                                                                                                                                                                                                                                      |
| Snapshots     | Mailbox snapshot and restore preserve agents, queues, groups, closed flags, and messages; restoring twice is stable.                                                                                                                                                                                                                                   |

## 5. Web control plane (`web/index.html`)

| Area          | What to verify                                                                                                |
| ------------- | ------------------------------------------------------------------------------------------------------------- |
| Escaping      | All server text is rendered through escaping helpers; no user-controlled HTML injection.                      |
| Login         | Six split OTP inputs, paste handling, auto-submit, error state, session status boot check, logout.            |
| Controls      | Agent close confirmation, disabled states, composer validation, live refresh without clobbering while typing. |
| Accessibility | Labels on inputs, keyboard navigation, reduced-motion support, focus-visible styling.                         |
| UI languages  | All visible strings are English.                                                                              |

## 6. Loop and harness (`rs/relay-loop/src/main.rs`)

| Area     | What to verify                                                                                                                                                                                                               |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Identity | Uses the agent certificate and registers with CN name and harness name.                                                                                                                                                      |
| Polling  | Long poll, ack only after posting the report, retries bounded, exits on 410 or `shutdown`.                                                                                                                                   |
| Harness  | Manifest parsing with CLI overrides; environment variables; system preamble and nmem hint passed to the CLI; review tasks get a self-contained packet (diff + receipts + narrative) and return one direct PASS/FAIL verdict. |
| Limits   | Reply truncated at 12 KB on valid UTF-8 boundaries; stdout read bounded; process timeout and max turns enforced.                                                                                                             |

## 7. Documentation and security hygiene

| Area       | What to verify                                                                                                   |
| ---------- | ---------------------------------------------------------------------------------------------------------------- |
| Docs       | README and docs are English, accurate to the implementation, and pass `md-lint`.                                 |
| Secrets    | No private keys, TOTP secrets, session files, or tokens in git or logs.                                          |
| Deployment | `deploy/deploy.sh` is idempotent; live health, OTP login, mTLS API, and failover were verified after deployment. |

## 8. Known boundaries to confirm remain documented

- Snapshot single-frame limit and unpruned message log.
- One thread per HTTP connection; single Raft IO thread.
- Web ingress single point on one node.
- Ten-year certificates without CRL or rotation.
- Node-local web session file.
- Non-persistent iptables rule for port 9790.
- Zig release targeting glibc 2.36 due to system OpenSSL 3.
- Fil-C gate excludes OpenSSL transport (link stubs only).
