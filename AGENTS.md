# Repository rules for contributors and reviewer agents

These rules apply to every agent or human editing this repository.

## Working principles

These habits apply to every contributor and agent session. They guide
judgment where no narrower rule decides.

| #   | Principle           | In this repository                                                                                                                                                               |
| --- | ------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | First principles    | Reproduce failures with a build, DST seed, or test before guessing; keep measured facts separate from hypotheses.                                                                |
| 2   | Feynman             | Explain the change and its failure mode in plain English; if the explanation needs jargon, simplify the design before coding.                                                    |
| 3   | Occam's razor       | Reuse the Raft log, mailbox, systemd, and one HTML page; add no service, dependency, or abstraction without a measured gap.                                                      |
| 4   | Pyramid principle   | Lead MR descriptions, reviews, and final reports with the conclusion, then the evidence, remaining work, and next plan.                                                          |
| 5   | Pareto              | Revertible local edits, focused tests, and verified `master` pushes and deployments proceed directly without asking; ask only before destructive deletions or external messages. |
| 6   | Minimal viable step | Prove new behavior with one DST seed, fixture, or small local run before the full gate; then run the complete gate.                                                              |
| 7   | Cross-validation    | Keep implementation and review independent; the reviewer inspects the diff and fresh command output instead of trusting the author's summary.                                    |
| 8   | Ablation            | Remove a guard, field, or policy and confirm a test or spec catches the regression; delete rules that change nothing, and encode enforced rules as tests or hooks.               |
| 9   | Compounding         | When the same correction repeats, promote it once into a test, spec, checklist, AGENTS.md line, or nmem memory instead of re-teaching it.                                        |

## Language

- All user-facing text is English: documentation, web UI, API error messages, log messages, CLI output, and example prompts.
- Keep code comments in English.

## Documentation gate

- Markdown must pass Flowkit `md-lint` before commit.
- Run:

```bash
make docs-check    # md-lint check + format --check on README.md AGENTS.md docs examples
make docs-format   # canonically format tables and declared boxes
```

- Do not hand-align tables. Let `md-lint format --write` produce canonical layout.
- ASCII diagrams live in fenced `text` blocks and are governed by md-lint (box alignment, connector columns, trailing spaces). Run `md-lint check` after editing them.
- Diagram policy: every entity is wrapped in a box (`+---+` borders), and boxes are siblings — never put a box inside another box.
  Express a layer with a label in the left gutter (aligned with that layer's boxes), not with a container:
  `clients`, `relayd`, `storage`. Every connector between layers carries a label saying what flows over it
  (protocol, port, or operation); an unlabeled connector is noise. Do not use bracket chains such as
  `[A] --> [B] --> [C]`, and do not add a caption row above a tier that repeats what the gutter already says.
- Privacy: documentation, comments, tests, and committed configuration must not contain personal information: real domains, public or private host IP addresses, personal hostnames, account names, email addresses, or operator-specific home paths. Use placeholders such as `mailbox.example.com`, `node-1`, `node-2`, `node-3`, RFC 5737 documentation IPs (`192.0.2.0/24`), and relative paths. Deployment values stay in untracked local configuration (`/root/.relay-deploy.conf` or `.tmp/`).

## Build and verification gates

```bash
make test              # DST 64 seeds, OTP vectors, mailbox model, 3-node mTLS/OTP integration
make test-agent        # relay-loop unit tests + end-to-end execution-trace/silence-budget proof
make web-test          # web unit suites (node --test web/test/*.test.mjs)
make web-build-check   # web/dist must equal a fresh build of web/src (committed dist)
make spec-check        # tla-ts notify planner + relay-loop failure partitioning, zero violations
make spec-mutate       # both models must catch their re-introduced defects (not in ci)
make verify-filc       # Fil-C 0.686 gate (needs scripts/toolchain.sh fetch)
make release           # Zig 0.17.0 / LLVM 22.1.8 release + MANIFEST.txt
make toolchain-proxy-test  # pinned toolchain egress resolution (no download)
make docs-check        # Markdown layout gate
make perf-check        # UI performance budget (needs python Playwright + Chromium)
./scripts/ci.sh        # all of the above in order
```

- A change is not ready until `make test`, `make verify-filc`, and `make docs-check` pass (plus `make release` for artifacts used in deployment).
- `scripts/toolchain.sh` resolves its egress as environment `https_proxy` -> `git config --get http.https://github.com/.proxy` -> direct, so a host that reaches GitHub only through its git proxy needs no manual export; `make toolchain-proxy-test` pins that contract and `scripts/toolchain.sh proxy` prints the decision.
- The pinned Fil-C 0.686 binary needs glibc >= 2.34. Run `make verify-filc` on a Debian 12 host (glibc 2.36); on a Debian 10 host (glibc 2.28) the pinned clang cannot start, which is a host limitation rather than a repository failure. `make verify-filc` fails fast through `scripts/toolchain.sh filc-check` with that one line, while `make release` keeps working because it only needs Zig.
- Web changes also need `make web-test`, `make web-build-check` (the committed `web/dist` is what ships, so it must match `web/src`), and `make spec-check` when the change touches the notification or polling policy. State machines, retry/backoff loops and admission/eviction policy get a `tla-ts` model under `web/spec/` before the implementation, linked from the MR.
- New behavior needs a test. Bug fixes should add a regression test or a documented reason why one is impossible.
- Report the commands and their results in the final response. Do not claim success from compilation alone.

## Code conventions

- C11 with `-Wall -Wextra` clean under gcc and Zig. Do not add warnings.
- `raft_core.c` must stay deterministic: no clocks, threads, sockets, or syscalls. Put all I/O and threading in the runtime.
- Lock order is raft runtime mutex -> mailbox mutex. Never call `raft_rt_*` while holding the mailbox mutex.
- Rust (`rs/relay-loop`) uses the standard library only and links `libmbproto`, `libsec`, `libutil`, OpenSSL, and pthread through `build.rs`.
- Keep public names obvious and short (`raft_*`, `mb_*`, `mbp_*`). Do not introduce metaphor-based names.

## Security rules

- No bearer tokens, API keys, private keys, TOTP secrets, or session files in git.
- Web authentication is TOTP sessions; internal authentication is mTLS with CN identity. Do not weaken CN checks, forwarding rules, or the closed-agent 410 behavior.
- Key material is 0600 in 0700 directories and must never be printed by the daemon or web API.
- Validate all untrusted input before proposing Raft commands (names, kinds, targets, body size, list lengths).

## Design stance

Relay is sized to the machine it runs on, not to a hypothetical cloud: measure
cores, memory and message caps first, then design. Ambition goes into what the
user can see. See [docs/philosophy.md](docs/philosophy.md) before adding a
service, a queue, or a build step.

## Workflow

- Scratch files, downloads, certificates, logs, and generated DB files go under `.tmp/` (gitignored). Do not commit them.
- Commit logically complete changes with tests and docs. Once all required verification gates pass, always rebase on `origin/master`, push, build `make release`, and deploy via `deploy/deploy.sh` without asking for confirmation; verify live health and the public OTP flow after deploying.
- Durable cross-session knowledge belongs in Nowledge Mem, not in extra repository notes. Use nmem for decisions and lessons; use the repository only for maintained project documentation.
