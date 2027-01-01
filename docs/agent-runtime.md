# Agent runtime: one event stream, many CLIs

Relay does not depend on a single agent CLI. A *runner* is any process that
accepts a prompt on argv and writes events to stdout; a *flavour* knows how to
read one output format. Everything else in Relay — the mailbox, the progress
messages, the web timeline — speaks one normalized event stream.

## Principles

| Principle                                            | Consequence                                                                                                                         |
| ---------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| The user must be able to see what the agent is doing | Every tool call, result, diff and text delta becomes a typed trace line, streamed as progress while the turn runs                   |
| Sessions belong to Relay, not to the CLI             | Relay owns the agent identity, the session id and the team preamble; a runner may be swapped without losing the thread              |
| Context is a budget                                  | The team preamble is injected once per session *revision* (`preamble_mode = first`), not on every turn; a rule change re-injects it |
| Long work is not failed work                         | A turn is bounded by silence (`turn_timeout`) and a hard cap (`turn_cap`), never by a single wall-clock number                      |
| Adding a runner is configuration                     | `runner` + `runner_format` (or `runner_args`) is enough for any CLI; no core changes                                                |

## Event flow

```text
  source         +--------------------------+
                 | agent CLI                |
                 | pi / claude / script     |
                 +--------------------------+
                              | JSONL or plain lines
                              v
  parse          +--------------------------+
                 | flavour parser           |
                 | pi-json / claude-json    |
                 | codex-json / lines       |
                 | lines                    |
                 +--------------------------+
                              | typed events
                              v
  emit           +--------------------------+
                 | progress message         |
                 | header + trace tail      |
                 | 2.4 KB budget            |
                 +--------------------------+
                              | Raft log
                              v
  view           +--------------------------+
                 | recorder panel           |
                 | typed rows, filters      |
                 | expandable output        |
                 +--------------------------+
```

## Trace grammar

One event per line, newest last. The header line is what a collapsed panel
shows; the body is the evidence.

| Tag                         | Meaning                            | Rendered as                               |
| --------------------------- | ---------------------------------- | ----------------------------------------- |
| `-> tool · detail`          | tool execution started             | tool row with name, argument, live status |
| `<- tool ok 1.2s · preview` | tool finished                      | status chip, duration, first output line  |
| `± - line` / `± + line`     | edited lines                       | red/green diff under the tool row         |
| `\| output line`            | up to four result lines            | expandable monospace block                |
| `>> text`                   | streamed assistant text            | markdown paragraph                        |
| `:: note`                   | session, model, usage, turn, retry | dim meta row                              |
| `!! warning`                | stall, retry, hard cap             | red meta row                              |

Example of a real heartbeat:

```text
#196 · 132s · turn 4 · bash make test
+0s :: session relay-pi-od
+7s -> bash · ./scripts/lint.sh --changed
+14s <- bash ok 6.8s · web/index.html:212 redundant layout guard
+14s | 1 file changed, 1 insertion, 1 deletion
+15s -> edit · web/index.html
+15s ± - grid-template-columns: minmax(0, 1fr) 304px;
+15s ± + grid-template-columns: minmax(0, 1fr) 332px;
+31s >> Lead wants real chat infrastructure…
```

Budgets: 200 trace lines retained, 4 output lines per tool result, 2.4 KB per
progress message, 25 s heartbeat while a turn runs (inside the 45 s mailbox
online window).

## Flavours

| `runner_format` | Reads                                                                                                    | Session continuity                                                                                                                   | Notes                                                                                                     |
| --------------- | -------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------- |
| `pi-json`       | `pi --mode json` JSONL                                                                                   | `--session-id relay-<agent>` (Relay-owned, persistent)                                                                               | Tool calls, results, text deltas, usage                                                                   |
| `claude-json`   | `claude -p --output-format stream-json --verbose --include-partial-messages`                             | session id captured from `system/init`, persisted in `<session_dir>/<agent>.session`, replayed with `--resume`                       | Tool use, tool results, edits, cost                                                                       |
| `codex-json`    | `codex exec --json` (thread/turn/item JSONL; TraeCode `traex exec --json` is a Codex fork that emits it) | thread id captured from `thread.started`, persisted per flavour in `<session_dir>/<agent>.session`, replayed with `exec resume <id>` | Command execution, MCP tool calls, file changes, message, usage                                           |
| `agy-json`      | `agy -p --output-format json` (Gemini desktop CLI / Antigravity CLI: one envelope per print-mode turn)   | `conversation_id` captured from the envelope, persisted in `<session_dir>/<agent>.session`, replayed with `--conversation <id>`      | Final text + per-turn usage (input/output/cache_read); print mode buffers the turn, so no per-tool events |
| `lines`         | any CLI, one line per output line                                                                        | none                                                                                                                                 | direct scripts, CLIs without a JSON mode                                                                  |
| custom          | `runner_args` with `{prompt}`, `{model}`, `{session}`                                                    | adapter-dependent                                                                                                                    | Arguments split on whitespace (no quoting)                                                                |

Default flavour: `pi-json` when `runner = pi`, `claude-json` when
`runner = claude*`, `codex-json` when `runner = codex*` or `traex`, `agy-json`
when `runner` is `agy`/`gemini` (bare name or path), `lines` otherwise.
`runner_format` always wins over that heuristic, so `runner_format = lines`
keeps the old text-only adapter for the same binary. `runner_format` also
accepts `traex-json` as an alias of
`codex-json`, because the format is Codex's, not the vendor's. A stored session id is tagged with the flavour that produced it, so
switching a harness to another CLI starts a clean session instead of replaying
an id the new runner does not know.
`runner = claude`, otherwise `lines`. `runner` may be a bare name or a path.

## Adding a runner

1. Pick the closest flavour. If the CLI prints structured events, adding a new
   flavour means one `match` arm in `rs/relay-loop/src/runner.rs` that emits the
   tags above; if it prints text, `lines` already works.
2. Add a harness manifest with `runner`, `runner_format`, `groups`,
   `reply_to`, `workdir`, `session_dir` and the turn budgets.
3. Issue a certificate (`relay-ctl issue-agent`) and start the loop under
   `relay-loop@.service` (see `deploy/install-agent-loops.sh`).

The adapter only needs to answer two questions per line: *which tool is doing
what*, and *what came back*.

## Runtime identity gate

`systemctl is-active` proves that a process exists, not that it runs the binary
that is on disk. A loop keeps the inode it started from, so a replaced binary or
a partial restart leaves old behaviour answering requests while every unit still
reports `active`. On 2026-12-24 that split the d2 fleet: seven of eight
`relay-agent@*` instances kept a binary that predated the `relay-blocker` gate,
so legitimate human-authorization blockers were escalated to L1 review again.
`deploy/verify-agent-runtime.sh` (also `make runtime-check`) closes that gap. It
enumerates the units dynamically and fails closed on any of them.

```text
  per unit      +------------------------------+
                | systemctl is-active          |  must print active
                +------------------------------+
                              | unit is active
                              v
  running       +------------------------------+
                | MainPID -> /proc/<pid>/exe   |  sha256 of the running image
                +------------------------------+
                              | compare digests
                              v
  on disk       +------------------------------+
                | ExecStart path -> sha256     |  plus file mtime
                +------------------------------+
                              | start time, capability marker
                              v
  verdict       +------------------------------+
                | ok / FAIL + problem list     |  exit 1 on any FAIL
                +------------------------------+
```

| Check                                                  | Why it is separate                                                                |
| ------------------------------------------------------ | --------------------------------------------------------------------------------- |
| `sha256(/proc/<pid>/exe) == sha256(ExecStart path)`    | proves the process image is exactly the file a restart would load                 |
| `process start time >= binary mtime`                   | catches a replaced file whose old inode kept running                              |
| capability marker count (default `relay-blocker` >= 2) | catches an older build at a new path, which the digest check would otherwise pass |
| `active`                                               | a dead unit is not a deployed unit                                                |

The gate defaults to every `relay-agent@*` unit and accepts `--unit` (repeatable),
`--marker`, `--min-marker` and `--json` for machine consumption.
`deploy/install-agent-loops.sh` runs it for the units it just restarted, so a
deploy cannot report success while a loop still runs the previous binary. The
same script installs `verify-agent-runtime.sh` as
`/usr/local/sbin/relay-verify-agent-runtime.sh` and arms
`relay-agent-runtime-identity.timer`, which re-runs the gate every five minutes
and leaves a failed unit plus a journal verdict when a loop drifts away from the
binary on disk.

```bash
deploy/verify-agent-runtime.sh                 # dynamic: every relay-agent@*
deploy/verify-agent-runtime.sh --json          # machine readable verdict
systemctl start relay-agent-runtime-identity.service   # one periodic pass
```

## Write-target and capacity preflight

Before spawning a CLI (and before rotation, compaction or any other helper
process), `relay-loop` resolves and checks every write target under its own
identity and mount namespace. A healthy worktree mount does not prove the
session tree, background-output directory or scratch directory is on the same
mount or has usable capacity, so the gate fails closed before launch and
before creating probe files when capacity is low.

| Target label         | Path                                                        | Applies to   |
| -------------------- | ----------------------------------------------------------- | ------------ |
| `slot-worktree`      | resolved task worktree or workdir                           | every runner |
| `slot-scratch`       | `<slot-worktree>/.tmp` (symlinks resolved)                  | every runner |
| `slot-session-state` | resolved `session_dir` (Relay state and pi session storage) | every runner |
| `background-output`  | resolved `TMPDIR` / `TMP` / `TEMP`, default `/tmp`          | every runner |
| `pi-agent-state`     | `$HOME/.pi/agent`                                           | pi runners   |
| `trae-session`       | `$HOME/.trae/cli/sessions`                                  | Trae runners |
| `trae-artifact`      | `$HOME/.trae/cli`                                           | Trae runners |
| `trae-tmp`           | `$HOME/.trae/cli/tmp`                                       | Trae runners |

Each target behavior:

- Resolves relative paths and symlinks against the nearest existing ancestor,
  so mount checks use the filesystem the runner will actually write to.
  Missing required environment values (such as `HOME`) fail resolution.
- Reads non-privileged available blocks (`statvfs` `f_bavail * f_frsize`) and
  available inodes (`f_favail`) for that target's own mount, plus mount target,
  source and filesystem type from `/proc/self/mountinfo`.
- Compares the target against the fixed startup headroom floors in
  `rs/relay-loop/src/preflight.rs`: `MIN_FREE_BYTES` (512 MiB) and
  `MIN_FREE_INODES` (65,536). Both are admission floors for one bounded turn,
  not a live reservation, cleanup policy or runtime capacity guarantee.
- Creates missing target directories only after resolution and capacity checks
  pass, writes one unique small `.relay-write-preflight-*` file exclusively,
  flushes it, reads back the bounded payload exactly, and removes only the
  probe file it created. Short writes, sync failures, read-back mismatches or
  cleanup failures block launch.
- On failure, logs and reports the target label and resolved path, failure
  kind, error/errno, effective uid/gid, mount, capacity values and threshold
  source. It never deletes other files, never retries implicitly and never
  relies on the separate TTL GC as launch admission.

## Session and context

| Concern           | Rule                                                                                                                                                                                              |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Identity          | One certificate, one agent name, one mailbox queue                                                                                                                                                |
| Session           | `pi` keeps a stable `--session-id`; `claude` resumes the stored session id; `codex` resumes the captured thread id with `exec resume`; a failed resume drops the id so the next turn starts clean |
| Preamble          | Injected on the first turn of a session and again whenever the injected text changes (`preamble_mode = first`); `every` and `never` remain available                                              |
| Capability growth | Skills, memory and tools live in the CLI and accumulate across turns because the session is reused, not rebuilt                                                                                   |

## Obelisk session evidence

`relay-loop` can query the local [Obelisk](https://github.com/tommy0103/obelisk)
session-evidence index before starting a fresh (or context-fit rotated) session.
The integration is opt-in and advisory: a missing binary, timeout, non-zero
exit or malformed JSON never blocks a turn.

| Harness key            | Default   | Effect                                                                                        |
| ---------------------- | --------- | --------------------------------------------------------------------------------------------- |
| `obelisk`              | `off`     | Enable Obelisk guidance and fresh-session pre-flight evidence                                 |
| `obelisk_cmd`          | `obelisk` | Obelisk CLI executable/path                                                                   |
| `obelisk_home`         | empty     | Optional `OBELISK_HOME` for a relay-owned index                                               |
| `obelisk_pi_root`      | empty     | Optional `PI_CODING_AGENT_SESSION_DIR` (defaults to `session_dir` when `obelisk_home` is set) |
| `obelisk_local`        | `on`      | Pass `--local`; set `off` when using an `obelisk remote` server                               |
| `obelisk_timeout_secs` | `5`       | Bounded `timeout` ceiling for the pre-flight query (1..60)                                    |
| `obelisk_max_chars`    | `1600`    | Maximum evidence characters injected into the first prompt                                    |

When enabled, the preamble (and its revision hash) carries a concise scoped
Obelisk query hint, and the first prompt of a new/rotated session receives up to
four `[Obelisk evidence]` rows with `session_id`, `message_uuid`, role,
timestamp, title and a bounded snippet. Resumed sessions do not re-run the
pre-flight query, preserving prompt-cache reuse and keeping the evidence
available through the earlier turn plus on-demand Obelisk queries.

Recommended isolated setup for a Pi harness:

```ini
obelisk = on
obelisk_cmd = obelisk
obelisk_home = .tmp/relay-obelisk
obelisk_pi_root = .tmp/sessions
```

With `obelisk_home` set and `obelisk_pi_root` omitted, relay passes its
`session_dir` as `PI_CODING_AGENT_SESSION_DIR` to the Obelisk subprocess so the
relay-owned index sees Relay's persisted Pi sessions without changing the
operator's personal `~/.obelisk` roots. Pre-build the index once if needed
(`OBELISK_HOME=... obelisk --build`); relay still starts normally if Obelisk is
unavailable.

## Preamble revisions

A session outlives the rules it was started with. Relay therefore keys the seed
marker on the *content* of the injected team context — the harness `preamble`,
the `preamble_file` body folded into it, and the `nmem_hint` — instead of on the
mere existence of a marker file. Editing the rules reaches every live session on
its next turn; rotating a session always re-injects, because rotation deletes the
marker with the session id.

```text
+---------------------------+
| team context              |
| preamble + file + hint    |
+---------------------------+
             | sha256
             v
+---------------------------+        +---------------------------+
| this turn's revision      | compare| seed marker               |
| 64 hex chars              |------->| <session_dir>/<agent>.    |
+---------------------------+        | <key>.seeded              |
             |                       +---------------------------+
             | marker missing, legacy `1`, or a different digest
             v
+---------------------------+
| inject into the turn      |
| pi: --append-system-prompt|
| codex: prompt prefix      |
+---------------------------+
             | turn finished
             v
+---------------------------+
| marker := this revision   |
+---------------------------+
```

| Marker state                             | `preamble_mode = first`                        |
| ---------------------------------------- | ---------------------------------------------- |
| absent                                   | inject, then record the digest                 |
| digest matches the rule text             | no injection                                   |
| digest differs (rules or hint edited)    | inject the new revision, then record it        |
| legacy `1` flag from an older relay-loop | treated as stale: inject and record the digest |
| rule text empty                          | no injection and no marker                     |

`every` still injects on every turn and `never` still suppresses injection; the
revision check only replaces the "does the marker file exist" test inside
`first`. The digest is captured *before* the turn starts, so a rule edit in the
middle of a turn is injected on the following turn instead of being recorded as
if it had been delivered.

## Prior art

Two products shaped this design; both were reviewed on 2026-12-16.

| Product                                                         | Design worth copying                                                                                                                                                          | What Relay does now                                                                       | Deferred                                               |
| --------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| [Raft](https://raft.build) (agent-native workspace)             | Agents as teammates with persistent identity and memory; tasks stay open until finished; handoffs keep context; every agent shows model and runtime; bring your own agent     | Agent identity, per-agent session, runtime shown in the roster, trace per task            | Task board, org chart, reminders                       |
| [Cindy](https://github.com/makecindy/cindy) (open-source agent) | Harness abstraction (Claude Code / Codex / Pi are interchangeable); the product owns the session and hands off context when the harness changes; rich answers rendered inline | Flavour layer, Relay-owned session id, resume, typed trace rendered as interactive events | Mid-task harness switch, ACP plugins, parallel workers |

Both confirm the same line: **the collaboration layer owns the session and the
event stream; the harness is replaceable.** Relay now does that for three
flavours and documents the fourth step.

## Claim, lease, finish

Delivery is not execution. A poll offers a task; the agent claims it under a
lease; the log serializes claims, so exactly one worker can own a task no matter
how often it is redelivered. There is no ack: the queue is a view of the message
state, and a lost round-trip can no longer run the same task twice.

```text
+--------------------------------+
| layer: log                     |
| claim -> running (lease)       |
| finish -> done | failed        |
+--------------------------------+
    |
    v
+--------------------------------+
| layer: poll                    |
| queued, or lease expired       |
+--------------------------------+
    |
    v
+--------------------------------+
| layer: worker                  |
| one owner, one terminal state  |
+--------------------------------+
```

| Rule                                                   | Consequence                                                          |
| ------------------------------------------------------ | -------------------------------------------------------------------- |
| `claim` carries `now` and `lease_until`, not the clock | every replica reaches the same decision; replay is deterministic     |
| a loser gets `claimed:false`                           | it skips silently, so a redelivered or replayed poll is harmless     |
| `finish` is restricted to the holder                   | a zombie worker cannot overwrite somebody else's task                |
| a claimed task keeps its queue entry until it finishes | a killed worker's task is reclaimed when the lease expires           |
| `release` returns work without running it              | a runner that cannot start hands the task back instead of failing it |
| a closed agent is offered only `shutdown`              | pending work cannot resurrect an agent that left                     |

The lease is three minutes (`LEASE_MS`) and the task's `LeaseKeeper` thread
re-claims it every 55 s for as long as the task runs — across workspace prep,
CLI execution, finalize and report posting. A healthy worker therefore never
loses its own task, and a dead one gives it back within three minutes. Four
failed renewals in a row — or two explicit `lease lost` answers — self-fence the
task instead of letting two processes execute it, and every failed renewal is
logged with its transport error so a lapsed lease is diagnosable.

## Slots and handoff

An agent is not one worker. `concurrency` (alias `slots`, 1-16) is declared at
registration and the loop runs that many tasks at once, with a runner session
per slot (`relay-<agent>` for slot 0, `relay-<agent>-sN` above). While all slots
are busy the loop keeps a presence-only poll open, so a saturated agent stays
online.

Agents can hand work to each other with a fenced block in the reply:

````text
```relay-dispatch
to: @pi-go
kind: task
body: run the migration test
```
````

Guardrails: `allow_dispatch`, `max_dispatch_depth` (default 3, hard ceiling 8),
`max_dispatch_per_turn` (default 2), no self-dispatch, and a chain check that
refuses a target already involved in the handoff (A -> B -> A stops at B). Each
handoff carries `depth` and `chain`, the mailbox rejects a forged depth above 8,
and the report records `dispatched @pi-go (depth 1)` or the blocked reason.

### Roles

`role` is a relay-loop config key with three values; the default `executor`
keeps the existing delegation budget (`max_dispatch_depth`, default 5 on the
deployed harnesses).

| Role            | Example      | Dispatch behavior                                     | Notes                                      |
| --------------- | ------------ | ----------------------------------------------------- | ------------------------------------------ |
| `executor`      | `fd`, `se`   | delegate within `max_dispatch_depth`; hand off review | default                                    |
| `reviewer`      | `opencode`   | never; `check_dispatch` refuses every handoff         | read-only verdict, 10 min SLA, 3-round cap |
| `self_iterator` | `opendesign` | never; self-iteration stays in its own turn loop      | proposes change, runs gates, asks reviewer |

The role lock is modelled in `web/spec/dispatch_depth.ts`; review SLA and the
3-round escalation cap are modelled in `web/spec/review_rounds.ts`. Taste claims
(`TC-xx`) and their gates live in `docs/taste.md`.

### Auto-update drain

A loop that sees a new binary on its own executable path is an outdated image: it
stops claiming for the rest of its life, lets its running slots and async
watchers finish, and exits so the supervisor starts the replacement. If the
drain is still occupied at the 180s deadline, the outdated process also spawns
the on-disk executable as a bounded rolling successor while it keeps finishing
its own turns and leases, so sustained occupancy cannot keep the new image
waiting forever.

```text
  detection   +--------------------------------------------+
              | executable fingerprint changes on disk     |
              +--------------------------------------------+
                                  |
                                  | claim gate closes, drain marker written
                                  v
  drain       +--------------------------------------------+
              | in-flight slots and watchers finish        |
              | 180s deadline: escalate, never claim       |
              +--------------------------------------------+
                    |                              |
                    | 180s deadline: spawn on-disk | own slots idle: SIGUSR1
                    | successor (max 3 attempts)   | successor, wait for exit
                    v                              v
  rolling     +------------------------------+   +----------------------------------+
              | bounded rolling successor    |   | old process drains successor and |
              | serves new work, own leases  |   | exits for supervisor restart     |
              +------------------------------+   +----------------------------------+
```

| Rule                                                            | Consequence                                                                                                                                                                |
| --------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| the claim gate closes on the first detection and never opens    | the outdated image cannot take work the replacement would have handled                                                                                                     |
| the 180s deadline escalates and spawns a bounded successor      | a stuck drain stays visible and new work is served by the on-disk image; at most 3 spawn attempts with a 15s retry cooldown                                                |
| the rolling successor uses the on-disk executable and same args | it runs the replacement image without waiting for the old process to reach zero active slots, turns or watchers                                                            |
| in-flight slots and watchers finish normally                    | one owner, one report per task across the handoff; spawning the successor never kills an in-flight turn or drops its lease                                                 |
| the old process keeps renewing leases until its slot completes  | the successor cannot claim the same task while the old owner is still working it                                                                                           |
| the old process exits only when idle                            | once its own slots, async watchers and leases are idle it sends SIGUSR1 to the rolling successor and waits for it to drain and exit, then exits for the supervisor restart |
| SIGUSR1 operator drain never spawns a rolling successor         | an operator-requested drain only stops claiming and exits after in-flight work; it is not an auto-update renewal                                                           |
| the drain marker stays until exit                               | the rolling successor inherits `RELAY_ROLLING_SUCCESSOR` and does not clear the outdated parent's marker; the roster keeps showing the outdated image as draining          |
| systemd `KillMode=control-group` may reap the child on old exit | the old process drains the successor first, so the cgroup kill after exit never interrupts a successor turn or drops its lease                                             |

## Operator control

A running task can be stopped without touching the process table. The web
control plane posts a `control` message to the agent (`body: stop <task-id>`);
the loop matches it against the in-flight tokens and sends `SIGINT`, escalating
to `SIGKILL` after four seconds. The report is replaced with
`[stopped by operator — partial output]` plus the trace, so the record says who
stopped what and why it ended.

Control messages are handled by the supervisor thread, which always polls with
a window of at least one message even when every slot is busy, so a saturated
agent can still be stopped.

## Task status and history

Status is a message, not a new consensus command: a `status` reply
(`open` / `review` / `done`) on the task root becomes the task's chip, and the
latest one wins. That keeps the state machine in the same log as the work, so
it survives snapshots and replicates like everything else.

`/api/state` carries one progress body per (task, agent): earlier heartbeats are
superseded tails, and dropping them cut the live payload from 156 KB to 15 KB.
The thread endpoint still serves the full history, so nothing is lost.

`GET /v1/messages/{id}` returns the root of a thread plus its descendants, with
`?before=<id>&limit=<n>` paging backwards (the root is always included as the
anchor) and `has_more` in the response. The web client uses it when a `#task-N`
link points at a message older than the 300-message state window, and to page
older replies into a long thread on demand; the UI renders the latest 15 replies
first and expands on request, so a 400-reply thread stays cheap to paint.

## Evidence receipts

`POST /v1/evidence` stores a content-addressed receipt; `GET /v1/evidence/{digest}`
re-authorizes the current principal before returning the artifact.

Requests require `schema_version=1`, a known `receipt_type`, 40/64-hex
`source_commit`, 64-hex `criteria_sha256`, and `artifact_digest=sha256(stored bytes)`.

Schema, digest, binding, or identity mismatches fail closed.

Tiers are monotonic while active. `producer_reported` uploads bind to the producer
CN and never attest `pass`.

`service_attested` and `independently_read` must be uploaded by the named
independent verifier CN with an attestation/readback, and only those tiers pass gates.

Revoked or expired receipts never pass and reset to `producer_reported` on
re-upload; a digest is never a bearer credential.

`POST /v1/evidence/{digest}/revoke` lets the producer, verifier, or operator
revoke an active record.

Reports may carry `report.receipt`; the loop lifts a fenced `relay-receipt` block
or echoed envelope receipt only for successful runs.

Mission DAG gates render receipt verdicts bound to `source_commit` and
`criteria_sha256`; prose-only fallback is labeled inferred.

## UI cost model

The workspace renders the newest 25 tasks, the newest 15 replies per task, and
the newest 24 trace rows per live panel (12 for finished ones, all on Expand).
Older data is one click away (Show earlier tasks / Show earlier replies / Load
earlier), so the DOM stays bounded while the log grows.

Two measured rules keep scrolling smooth: no `backdrop-filter` on chrome that
sits over the feed (blur re-renders the covered area every frame), and
`content-visibility: auto` on timeline entries so offscreen tasks skip layout
and paint. Measured in Chromium at 1440x900 with 300 messages and 5 live runs:
scroll p95 dropped from 100 ms to 23 ms, a full re-render from 324 ms to 46 ms.

## Structured note pills

`relay-loop` writes two machine-readable note lines. Both render as one pill
shape — icon, verb, target, reference — and both are jumpable when the child
message id is known:

| Note line                                       | Rendered as                                |
| ----------------------------------------------- | ------------------------------------------ |
| `dispatched @flowkit (depth 1, message #13235)` | `↗ delegate @flowkit · #13235` (jump pill) |
| `escalating review -> @opencode (depth 1)`      | `⚑ review @opencode · depth 1` (pill)      |

`web/src/lib/directives.ts` owns that grammar: present and past tense, `->`,
`→` and `=>` arrows, an optional tier, an optional `(depth N, message #M)`, and
an optional leading `@mention`. Report notes, message bodies, and list items all
classify through it, so a directive can never fall back to prose. A review
escalation learns its message id only after the report is posted, so
`resolveEscalationMessageId()` finds the reply it created and the pill becomes
jumpable like a delegation. `lintRenderedMarkdown()` fails any render that
leaks a directive back into `<p>` or `<li>` prose.

## Client metrics and the performance budget

The workspace measures itself so real-device reports are comparable:

| Signal               | Source                                                   | Where it shows |
| -------------------- | -------------------------------------------------------- | -------------- |
| Render p50/p95       | time around each full timeline render                    | Metrics panel  |
| Scroll frame p50/p95 | rAF sampling while the feed scrolls                      | Metrics panel  |
| Long tasks           | `PerformanceObserver('longtask')`                        | Metrics panel  |
| DOM nodes            | `document.getElementsByTagName('*').length` after render | Metrics panel  |
| State payload        | `JSON.stringify(state).length` on each metrics refresh   | Metrics panel  |

*Copy metrics JSON* emits that snapshot with the viewport and user agent so a
real-device measurement can be attached to the work.

## Structured human-authorization blockers

When a clean turn ends with every remaining obligation blocked only on human
authorization, emit one fenced `relay-blocker` block per obligation:

````text
```relay-blocker
kind: human-authorization
target: successor
owner: operator
reason: release the stop order and authorize the isolated rerun
```
````

`target` is `successor` for the incomplete `successor_id`, or
`item:<contract-id>` for an open `relay-contract` item. `owner` and `reason`
are required. The loop suppresses automatic review and SOTA follow-up only
when the turn succeeded cleanly and every open obligation has its own valid
blocker. Prose wording such as `等待操作员授权`, a malformed block, an
unknown kind or target, an unbound `relay-approve` card, any unblocked
executable item, or a real execution failure keeps the original escalation
route. Suppression never closes an open acceptance item.

## Acceptance coverage and escalation dedup

An open `relay-contract` item is covered only by an active sibling `task`
(`queued` or `running`), never by `review` or `msg` messages. Typed metadata
lets the loop prove ownership before suppressing escalation. The item declares
its typed identity; the covering task proves coverage:

```text
- [ ] <item-id> (contract_id=<id> environment=<bucket> scope=<scope>) — <summary>
```

The covering task body is the dispatched `relay-dispatch` `body:` text and must
carry matching typed fields:

```text
contract_id=<id> environment=<bucket> scope=<scope> covers=<item-id> reference_valid=true
```

For example, an item and its covering dispatch look like this (the
`contract-example` and `item-example` values are illustrative placeholders;
replace them with the real contract and item ids and never copy them):

```text
- [ ] item-example (contract_id=contract-example environment=local scope=item-example) — summary
contract_id=contract-example environment=local scope=item-example covers=item-example reference_valid=true
```

The angle-bracket forms above and the reserved example tokens
(`item-example`, `contract-example`) are rejected as malformed; write real
values.

`reference=#<sibling-task-id>` is optional on both sides. A dispatcher often
cannot know the sibling id before the mailbox assigns it, so omitting it is
valid; when declared on the task body it must be the single id of that task
itself (never another task and never the dispatcher's own message id), and
when declared on the item it must be a typed `#<id>` naming the active task. A
stale copied reference is rejected. Typed metadata may appear in the item's
parenthesised head group, `owner:`, or `evidence:` fields, including the pipe
format (`- [ ] <id> (...) — <summary> | owner: ... | evidence: ...`). Free-form
item head summary prose outside parentheses is never scanned for typed metadata
or prose environment hints; a labelled legacy `env:`/`环境:` hint inside the
head's parenthesised group is still honoured (prefer the typed
`environment=` form). A `#<id>` in the item head summary or in `owner:` does
not establish a legacy reference; the legacy prose scan reads `evidence:` only.
`owner:` and `evidence:` carry typed `key=value` metadata, and legacy prose
environment hints are read from the labelled head `env:` group plus `owner:`
and `evidence:`.

Grammar: fields are whitespace-separated `key=value` tokens (case-insensitive
keys; optional whitespace around `=`; quote multi-word values). Keys must start
at a token boundary: start of text, whitespace, a bracket/quote/pipe delimiter,
a `*`/`~` emphasis marker, or adjacent CJK text. ASCII alphanumerics, `_`, and
joiners such as `-`, `/`, `?`, `&`, `.`, and `=` are not boundaries, so
hyphenated compounds such as `pre-reference=#9`, italic `_contract_id=..._`,
and URL query parameters such as `?reference=#9` never parse as metadata; write
keys at a whitespace/line boundary and do not italicize or hyphen-prefix them.
Fields adjacent to CJK prose or wrapped in fullwidth punctuation still parse.
ASCII `,`/`;` and fullwidth punctuation also terminate scalar values;
`covers=a,b` (also `covers=a，b`, `covers=a;b`) keeps its commas and lists
multiple item ids. References accept `#<id>` or a bare numeric id.
Documentation placeholders such as `<item-id>`, `<id>`, `<scope>`, `...`, or
the reserved `item-example`/`contract-example` tokens, and present-but-empty
values such as `reference=`, are rejected as malformed (item id, covers
entries, and typed keys alike), never matched literally. The typed keys are
`contract_id`, `environment`, `scope`, `covers`, `reference`, `reference_valid`,
`deferral`, `runnable_in_scope`, and task-side `read_only`. Conflicting
duplicate scalar declarations of `contract_id`, `environment`, `scope`,
`reference`, `deferral`, `runnable_in_scope`, or `read_only` across the item
head, `owner:`, and `evidence:` (or a task body) are malformed and never cover.
On the item side, `covers=` is checked for malformedness only and otherwise
ignored; item identity uses `contract_id`, `environment`, `scope`, and
`reference`.

Matching rules:

- Typed items are covered when the active task declares matching typed fields
  and explicit truthy `reference_valid`; omitting typed fields cannot opt out
  of the gate. Any declared `contract_id`, `environment`, `scope`, or
  `reference` field makes the item typed and pulls in this full task-side gate;
  an item with none of those fields is legacy untyped. When the item declares
  `reference=#<id>`, that id must name the active task; an untyped value such
  as `reference=stale-confirmation` never covers, and a numeric id mentioned
  only in prose does not establish coverage.
- `reference_valid` on the task must be explicit truthy (`true`, `yes`, `1`,
  `valid`, `ok`); `false`, `no`, `0`, or any other value invalidates coverage
  for typed and legacy items alike. On the item, any non-truthy value (`false`,
  `no`, `0`, a placeholder, or an unrecognised token) invalidates coverage;
  omitting it is normal.
- `contract_id` must match case-insensitively when the item declares one.
- The task `scope` or `covers` list must name the item id or its declared
  `scope`; repeated `covers` values accumulate. Typed items require the
  covering task to declare `scope` or `covers`.
- A typed `environment=` field wins over prose keywords. Typed values use an
  exact allowlist (`local`/`offline` → local; `remote`/`remote_ci`/`remote ci`/
  `daily`/`scheduled`/`scheduled_ci` → remote CI; `prod`/`production`/`seed`/
  `private` → prod); other values stay distinct, so substring matches such as
  `no-prod-touch` never alias `prod`. When the item declares a typed
  environment, the covering task must declare the same typed environment
  bucket; prose keywords cannot satisfy or override it. For legacy items with
  only prose environment hints, buckets conflict only when both sides declare
  different buckets; prose environment hints are read from a labelled head
  `env:`/`环境:` group plus the item `owner:` and `evidence:` fields, never
  from free-form head summary prose.
- When the item declares typed metadata, the covering task must also declare
  matching typed fields and `reference_valid=true`; omitting them cannot opt
  out of the gate.
- Legacy untyped items (no typed field) still dedupe when an active task names
  the item id as contiguous alphanumeric tokens (not a raw substring, while
  still matching ids such as `MR!1646`, `ci.green`, or `worker-merge`) and the
  environment buckets do not conflict. A `reference=` on an otherwise untyped
  item makes it typed and pulls in the full task-side gate. For legacy items a
  task-side `scope=`/`covers=` must still name the item, and an item
  `evidence:` `#<id>` remains authoritative and must name the active task.
- Legacy untyped topic slugs such as `paired-performance-and-ablations` may
  also be covered by an active task whose body names every content token of the
  slug through the fixed synonym groups (`paired`/`配对`/`交错`,
  `performance`/`性能`/`耗时`, `ablation`/`消融`). Every content token must map to
  a known group and appear in the task body; unknown tokens fail closed, so
  prose keywords never establish coverage.
- A legacy untyped item whose head names an active carrier as a
  status-annotated task reference (`#28975（queued）`,
  `#28975 (running @flowkit)`) is covered by that active task (#29695). The
  annotation must be closed, status-only (status tokens plus optional `@agent`
  handles), and name an active state such as `queued`, `running`, or `active`;
  plain `#N` mentions, prose annotations, and `existing`/`pending` alone never
  cover.
- An open item whose dash prose declares an explicit owner delegation
  (`owned by #<id>/#<id>...`, `由 #<id>/#<id>... 承接`, optionally with
  `@agent` owners) is covered by an active queued/running carrier when the
  cited ids include at least one known task owner and the carrier explicitly
  references any cited owner in its body (#37397). Every cited id must resolve
  to a known task, pending `@lead` approval, watcher task, terminal deferral
  report, or settled receipt task; an unknown id such as `#99999` fails closed.
  When the owner list mixes a known task owner with a pending approval message
  (`owned by #17105/#18532`), the known task owner keeps task coverage; only an
  item whose delegation or metadata cites approval ids alone falls back to the
  approval-message deferral and its non-read-only contradiction rule.
- An open item whose labelled head `env:` hint binds an explicit task id is
  bound to that carrier: `(env: #22361 @fd)` keeps the strict leading-id form,
  while legacy hints with a trailing id such as `(env: source-host, #33285)` or
  `(env: source-host, owner #38157 @se)` bind to the cited known task. The
  `env:` value is read only from the parenthesised group carrying the label, so
  unrelated later groups cannot leak ids. Prose tokens such as the environment
  name, `owner`, or a path are tolerated; any `#<id>` must resolve to a known
  thread task (approval/watcher/terminal/receipt ids keep their legacy prose
  semantics, unknown ids fail closed). Multiple ids or owners, malformed ids,
  and a declared `@owner` that does not match the carrier recipients fail
  closed (#37397 / #37729).

An open item bound by a valid structured `relay-blocker`
(`kind: human-authorization` or `operator-authorization`, with non-empty
`owner` and `reason`) targeting `item:<id>` is waiting on human authorization:
it counts as satisfied for escalation dedup without an active carrier task, but
the item itself stays open. Removing the blocker restores the normal carrier
requirement and escalation route.

An open item may declare a typed deferral so it stays open without becoming
executable work (#22023 / #23598 / #23600):

```text
- [ ] <item-id> (contract_id=<id> environment=<bucket> scope=<scope> deferral=approval-pending runnable_in_scope=false) — <summary>
```

- `deferral=approval-pending` marks a build or gate item waiting for explicit
  operator approval. It is satisfied only when an active same-contract,
  same-environment sibling `task` that covers the item also declares
  `read_only=true`; that read-only carrier owns the preflight. A missing
  carrier, a matching non-read-only carrier, an invalid reference, or an
  environment or contract mismatch retains escalation.
- `deferral=out-of-scope` and `deferral=unauthorized` mark items that remain
  open outside the current execution scope. They are satisfied only when no
  active carrier claims them; an active carrier covering a deferred item is a
  contradiction and retains escalation.
- `runnable_in_scope=false` is required. `runnable_in_scope=true`, an omitted
  or malformed flag, or a prose-only deferral (no typed `deferral=` field) keeps
  the item actionable, so an unowned executable item escalates. Deferral values
  are exact hyphenated tokens (`out_of_scope` or `out-of-scope!` is
  unrecognised and leaves the item actionable); `read_only` is task-side only.
- A typed deferral is the reporting worker's structured claim, not independent
  verification: it suppresses duplicate review/dispatch only for the declared
  scope and never authorizes the deferred build, deployment, or production
  action. The operator approval and authorization chain remain authoritative.
- Deferred items stay open: deferral never closes acceptance, never triggers a
  duplicate review or dispatch, and never resolves a successor that is not an
  active task, pending approval request, or registered async watcher.

An open item may also be deferred by a live external obligation observed in the
complete paginated readback (#28819). These deferrals never grant approval,
never close the item, and never count as a carrier:

- A queued `kind=msg` addressed to `@lead` from a non-lead author whose body
  requests approval (`审批`, `待批`, `approval`, `approve`, `authorization`, or
  `authorize`) is a pending approval request. Follow-ups replying into that
  message chain inherit the pending state. A message that is no longer queued,
  is lead-authored, or states approval was already granted is never pending.
  An open item referencing the request id in its head, `owner:`, or `evidence:`
  is deferred; a matching read-only active carrier may own preflight, while a
  matching non-read-only carrier contradicts the pending state and retains
  escalation.
- A done task whose latest direct report registered a fenced `relay-wait` is an
  active async watcher. A newer direct report replying to the same task without
  a wait settles the watcher, so the item escalates again. An open item
  referencing the done task id is deferred under the same read-only-carrier and
  non-read-only-contradiction rules.
- A done report whose latest direct report for the same parent either
  registered a fenced `relay-wait` or declared only terminal-deferred open
  items (external-owner prose, a structured `relay-blocker`, or a complete
  `relay-approve` card) is a terminal deferral report. An open item citing that
  report id (`waiting on DCDN owner (#28285/#33412)`) is deferred. A newer
  report for the same parent without deferral evidence settles the older
  report, so the item escalates again; an empty report or an executable open
  item never seeds terminal deferral (#36362).
- A future time-window item — narrow window-end prose such as
  `窗口 15:30Z 结束后清理` or `window ends at 15:30Z` — is deferred only when
  the complete readback contains a done report whose fenced `relay-wait` uses
  `after:` (a time-deferred wait), or the item binds an explicit owner task as
  above (#37729). The window prose alone never defers an item, so an unowned
  time-window item with no registered wait or owner binding still escalates,
  and a wrong environment, unknown owner, or truly uncovered item keeps
  escalating even when a wait is registered.
- Explicit external-owner prose (`external owner`, `external-owner`,
  `外部所有者`, `owner response missing`, `owner did not reply`) defers an
  otherwise unowned item without escalation; an active carrier that explicitly
  names the item still owns it (#37397).
- A complete bound `relay-approve` card defers its item as an operator request
  under the same rules; it is still never treated as approval.
- Operator-gate prose on an open item defers it only when the gate is explicit:
  a paired owner/window designation (`所有者/窗口`, `所有者与窗口`,
  `owner/window`), deployment authorization, human-authorization wording
  (`人工授权`, `人工审批`, `human authorization`), an unresolved stop order
  (`停令未解除`, `stop order not lifted`, `halt still in effect`), or an explicit
  `操作员停令`/`operator halt`/`operator stop order`. A bare `owner` plus
  `window` in unrelated prose does not defer, and generic `等待操作员授权` stays
  actionable and escalates.

Thread readback is paginated from the mailbox-authoritative thread root. The
loop adopts the response `root` for readback and diagnostics even when the
local session anchor names a different message, follows `has_more` with the
oldest reply as the `before` cursor at up to 100 messages per page and at most
64 pages per server within a 30 s total read deadline, and distinguishes three
lookup states. A readback with zero fetched pages is never treated as a
complete empty thread. `kind=review` messages accumulate across every page; an
unavailable or incomplete readback reports the review count as unknown (`-1`),
never `0`, and the per-thread auto-review budget (3 reviews) is evaluated only
on a complete readback (#37729).

| State         | Trigger                                                                                                                                                         | Reviewer behavior                                                                                                                                                                                                                | Operator signal                                                                                                                                                                                                                                                                                                                             |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `available`   | Every page returned HTTP 200 with a `messages` array, `root`, `has_more`, and a stable non-repeating cursor until `has_more=false` (at least one page fetched). | Coverage is evaluated over the whole thread; covered obligations skip escalation, while confirmed uncovered or environment-conflicting items still escalate.                                                                     | Normal log line with pages read; skip note when covered.                                                                                                                                                                                                                                                                                    |
| `incomplete`  | A reachable server returned `messages` but missing `root`/`has_more`, a root mismatch, a missing or repeated cursor, or hit the per-server 8-page cap.          | Fails closed: the first reachable server with `incomplete` stops the lookup instead of falling through to another server, and escalation is retained.                                                                            | `readback incomplete (<reason>) — retaining escalation route (pages read: N)`.                                                                                                                                                                                                                                                              |
| `unavailable` | Curl transport/exit failure (timeout, TLS/CA/cert/hostname), any non-200 HTTP status (for example 503, 401/403/404), non-JSON body, or JSON without `messages`. | Retry the remaining configured servers. If all servers are unavailable, a clean incomplete report defers coverage-based auto-escalation and creates no new review; a genuine execution failure still retains its reviewer route. | `lookup unavailable (<reason>)`; for a deferred clean incomplete report, the report note `escalation deferred: followup: incomplete (thread #N lookup unavailable (<reason>); keeping existing queue without a new review, pages read: N)` keeps the tracked item open while rendering as a plain report note rather than a successor pill. |

An `unavailable` deferral is terminal for that report: the task finishes, the
existing queue is left unchanged, and there is no requeue or backoff loop. The
unavailable readback is never treated as "no active tasks". Partial pages read
before a later-page failure are retained for diagnostics, and when every server
is unavailable the attempt that read the most pages is reported. A non-empty
`successor_id` is resolved against every active task, queued `@lead` approval
request, and done-task async watcher visible in the complete paginated readback.
A pure `#<id>` list is accepted when every referenced id resolves to one of
those; an annotated list such as
`#17105（配对采样，等 #18532）；#22693（DCDN 原语料）` is accepted when every id
resolves and at least one id is an approval request or watcher, which
corroborates the external obligation. Ids inside annotations are collected too.
A status-only annotation with optional whitespace before the parenthesis, such
as `#28975 (queued @flowkit, existing)`, is carrier status rather than prose
and does not require an external approval/watcher id; it is accepted when every
referenced id resolves to an active task. A single unclosed final annotation is
tolerated because declaration parsing strips the trailing closing paren;
trailing prose, placeholders, unbalanced groups, missing carriers, or
unresolved ids fail closed. Long successor lists are retained up to 512
characters without cutting a token; an unparseable successor value or an
unknown task state retains the original escalation route.

When a clean incomplete report still escalates but its successor resolves
entirely to active carriers, pending approval requests, or watchers in a
complete readback, the review reason never cites that already-covered
`successor=` (#29695). It names the uncovered contract item hints first, then
the open-item count, then execution detail, so a covered successor cannot mask
a genuinely uncovered or operator-gated obligation. An unresolved successor
keeps the `successor=` reason.

A runner timeout normally retains the reviewer route. When the timeout still
produced a structurally complete report — every fenced block closed, a closed
`relay-contract` block with at least one item, and no execution error detail —
the timeout outcome stays `timeout` and every open item stays open, but the
report becomes eligible for the same acceptance-coverage evaluation as a clean
incomplete report. Covered items skip escalation; uncovered items, an incomplete
or truncated report, or a timeout carrying execution error detail still
escalate. Pending `@lead` resource-owner approval requests referenced by open
items are listed in a separate
`resource-owner pending (not execution coverage): #<id>` note and never enter
`covered_by`.

The assistant output declares `successor_id` in three states: missing (no
field), explicit `none` (`none`, `null`, `n/a`, `na`, `nil`, `no`, `nothing`,
`-`, including bracketed, starred, dash-prefixed, quoted, close-parenthesis,
or CJK spellings such as `(none)`, `none)`, `none）`, `"none"`, `（无）`, and
`无后续`), or an incomplete successor value. An explicit `none` is terminal and
never falls back to the trace tail. Only an explicit `successor_id:` field at
line start or after a list marker may declare a successor; mid-line prose,
fenced code blocks, and blockquotes are ignored, and ASCII/fullwidth close
parentheses, quotes, and sentence punctuation terminate the value. Only when
the output omits the field may assistant-authored trace lines
(`+<secs>s >> ...`) declare a successor; tool stdout (`|`), tool-result (`<-`),
tool-start (`->`), diff, usage (`::`), warning (`!!`), and untagged lifecycle
trace lines are ignored because they may echo historical mailbox messages. A
real assistant `>>` incomplete successor still triggers incomplete routing and
escalation. Plain-line runners that route tool stdout through the assistant
channel cannot be distinguished by this filter; structured JSON flavours tag
tool output with `|` and `<-`. Runners that accumulate text across turns apply
last-declaration-wins over the accumulated output; trace fallback is not
turn-scoped.

Partial coverage, missing coverage, invalid or untyped references, contract or
scope mismatches, environment mismatches, and review/msg-only or terminal
siblings all retain escalation. A `#<id>` written in the item head summary is
ignored as a carrier reference for task matching; put tracker ids in
`evidence:`. External deferral resolution is the exception: it scans the item
head, `owner:`, and `evidence:` so a head summary citing a pending approval
request, async watcher, or terminal deferral report still defers, and explicit
external-owner prose defers an unowned item. Zero open contract items never
fabricate coverage: coverage never closes an open acceptance item, and
escalation for an un-dispatched successor or environment-scope gap still runs.

### Coverage replay fixtures

An escalation that turns out to be a false one is replayed as a fixture, so the
gate is measured against mailbox history instead of a report written next to the
implementation. `rs/relay-loop/fixtures/coverage_replay.rs` holds the sanitised
`relay-contract` block of each such report plus the sibling tasks, queued
`@lead` messages, done tasks, direct reports, and successor declaration the
paginated readback returned; `coverage_replay_fixtures_cover_every_open_item`
replays every case three ways — carriers present (`Covered`), carriers removed
(`Uncovered`) and lookup unavailable (`LookupUnavailable`) — so a gate that
suppresses unconditionally fails as loudly as one that never suppresses. Adding
a case is a data edit; the inventory lives in
`rs/relay-loop/fixtures/coverage-replay.md`.

## Review SLA and escalation

Two mechanisms bound how long a review can wait and how loudly it asks for
attention:

- **Priority poll lane**: `handle_poll` orders deliverable messages by
  `control/shutdown` > `review` > `task` > `msg` > `probe`, preserving message
  id order inside a class, so a review does not sit behind normal work.
- **10-minute SLA**: the Raft leader scans for queued or running `review`
  messages older than `REVIEW_SLA_MS` (10 minutes) and proposes a
  `review_escalate` command. Apply records one `review_escalation` message per
  review (dedupe by `reply_to`) in the same thread with `from=system`, naming the
  wait time, state and owner. Followers never escalate on their own.
- **Human surface**: the workspace turns an unresolved `review_escalation` into
  a P0 `review_sla` Todo (`Review SLA`); a later report on the thread or an
  explicit dismissal clears it.

The formal contract is `web/spec/review_rounds.ts` (3-round cap, 10-minute
window, fail never becomes passed) and `web/spec/review_packet.ts` (packet
completeness, no reviewer dispatch, no duplicate diff review); the review
priority lane is covered by the mailbox model and integration tests.

### Structured verdict and human escalation

A `review` task's final output is parsed deterministically (last explicit
verdict wins):

- fenced ```relay-verdict block with `verdict: pass|fail` or JSON
  `{"verdict":"pass|fail","findings":[...]}`;
- a line `VERDICT: PASS` / `VERDICT: FAIL` (markdown markers and trace
  `+Ns >>` prefixes tolerated);
- generic prose containing the word "fail" is not a verdict.

The verdict is written into the reviewer's report JSON as
`verdict: {result, source}` and logged. A `fail` or `unknown` verdict at round 3
(thread review count >= 3), and a thread whose executor hits the auto-review
budget, records one `review_escalation` in the thread so it surfaces as a P0
`review_sla` Todo for the operator. A missing verdict is never treated as a
pass. Before round 3, a `fail` bounces silently back to the executor that
requested the review (the last agent in the review task's chain) as a `task`
with the findings and round counter; a failed verdict never wakes the human.

### Self-contained review packet and applet receipts

A review task starts in the reviewer's own session and worktree, which may be a
different repository than the executor's. The loop therefore builds a review
packet from the referenced report JSON instead of forwarding only the narrative:

- `status` and `chip` of the report;
- the changed file list with per-file `+/-` stats, the full-patch SHA-256
  (`diff_hash`), and the bounded diff patch;
- deterministic applet receipts (`notes`), including `md-lint`, `code-lint`, and
  `mr-lint` results;
- the executor's narrative and contract notes.

- The review request carries `diff_hash=<sha256>`, forbids reviewer dispatch
  (`Do NOT dispatch another agent`), and asks for one direct `VERDICT: PASS` or
  `VERDICT: FAIL` with concrete `path:line` findings; the former `emit a crisp
  relay-dispatch` instruction was buck-passing.
- `post_lint` is on by default, so `run_post_lint` emits `md-lint`, `code-lint`,
  and (on a named feature branch with `.tmp/mr-body.md` or `mr-body.md`)
  `mr-lint check --file <body> --branch <branch>` receipts before a report is
  posted.
- Review prompts list the applet commands (`code-lint`, `md-lint`, `mr-lint`,
  `nmem-lint`, `mr-deliver`) so reviewers run deterministic gates instead of
  hand-rolled checks.
- A failed verdict bounces straight to the requesting executor.
- An unchanged diff is never re-reviewed: `parse_thread_page` already saw that
  `diff_hash=` on the prior `review` message, and `review_diff_already_reviewed`
  suppresses the duplicate review while recording a `review_escalation`
  (`diff_hash` unchanged) for the human instead of spending another round.
- The formal contract is `web/spec/review_packet.ts` in `make spec-check`.

```text
phase         queue review?                 reviewer action          outcome
+-----------+ --------------------------- +---------------------- +-------------------------+
| idle      | diff_hash + receipts ready  | not dispatched       | queued                  |
| queued    | packet carries diff+receipt | PASS or FAIL only    | passed / bounced        |
| bounced   | same diff_hash -> no review | findings only        | human escalation        |
| bounced   | fixed diff_hash -> new round| one direct verdict   | next queued or passed   |
+-----------+ --------------------------- +---------------------- +-------------------------+
```

### Todo-module completion gate

- A clean `status=ok` report with no `relay-dispatch`, `relay-wait`,
  `relay-contract`, incomplete `successor_id`, review escalation, or async wait
  is no longer treated as terminal when work remains.
- The loop asks the canonical web Todo module (`web/dist/lib/todo.js` via
  `scripts/todo-eval.mjs`) for open Todos inferred from the task prompt and
  provisional report.
- The Todo scanner is advisory, not an automatic scheduler. Heuristic candidates
  from the regex/feature module are never turned into automatic continuation
  `task`s by the harness itself.
- When a non-done Todo candidate remains on a clean report, the loop records
  `todo_gate: unconfirmed candidates ... — routed for review confirmation
  (@reviewer)` and sends a `review` request to the configured reviewer (L1 then
  escalation, never the executor) carrying the candidates as evidence.
- The existing review framework decides: `VERDICT: PASS` closes the candidate as
  a false positive/already handled; `VERDICT: FAIL` bounces concrete findings
  back to the executor through the normal review-bounce path. If no reviewer is
  configured, candidates stay explicitly unconfirmed instead of auto-running.
- The canonical Todo module still exposes `detectPendingContinuation()` and the
  relay-loop keeps its native Rust fallback for the same pending next-step
  detector; those now feed the review-confirmed path rather than auto-continue.
- Historical `[relay-todo ...]` and `↻ auto-continue` markers still render in the
  FE for old logs, but new runs do not emit automatic continuations.

## Attention bar and meaningful unread

The header shows the first screen as an **Attention bar** above the feed: it
renders at most three unresolved P0/P1/P2 Todos (`selectAttentionItems`),
conclusion first, each a one-click jump to its thread (TC-01). The unread pill
counts only meaningful agent news: routing lines and status-only reports
(`reportSignal(...) === 'status'`) neither mark a thread new nor increment the
counter (TC-02). Desktop notifications keep their own dedupe/cooldown value
gate.

## Structured feedback ledger

The `/v1/feedback` HTTP route was retired in `b96e348`; there is no HTTP
feedback endpoint. `relay-loop` still parses fenced `relay-feedback` blocks and
records each item through the maintained numbered `feedback/` ledger:

| Setting                               | Purpose                                                                                                                                                                 |
| ------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `feedback_ledger`                     | Path of the maintained `feedback/` ledger directory (or `RELAY_FEEDBACK_LEDGER`). Each item is written as the next immutable `NNNN-slug.md` and indexed in `README.md`. |
| `relay-ctl feedback --ledger DIR ...` | Same writer for maintainers and tests; `--show ID` reads an existing record back by its durable numeric ID.                                                             |

An unconfigured loop logs and notes `relay-feedback skipped: feedback_ledger not configured`; it never reports a false delivery receipt. Legacy Raft snapshot `feedback` arrays remain restore-only for backwards compatibility.

Two local gates drive the committed fixture in Chromium and need Python
Playwright (so they stay next to `make ci`):

- `make perf-check` runs 300 messages, 40 tasks, 8 live runs, one 200-reply
  thread at 1440x900 and 390x844 across two viewports. It fails if first
  paint, render, scroll p95, console errors exceed `scripts/perf/budget.json`,
  or any UI regression check fails.
- `make demo-check` runs only the parallel timing demo: #7200 multi-lane tool
  spans, #7300 overlapping lineage flow. It asserts lanes, overlap headings,
  fallback marks and handoff-gap edges on desktop and mobile, and saves
  screenshots.

## Verification

```bash
make test-agent   # unit tests + end-to-end: pi-json, claude-json, codex-json, lines, silence budget
```

A bounded session is the difference between a long-lived agent and an unbounded bill:
every resume re-sends the thread, so cost grows with the session, not with the
task. Rotate before that curve gets steep.

```text
 turn 1     turn 2     turn 3                 turn N
 45k in     91k in    137k in   ...            N x 45k in
   |          |          |                      |
   +----------+----------+--- budget reached ---+
                                     |
                                     v
                       rotate: new session, preamble re-injected,
                       thread re-read from nmem instead of the CLI
```

The end-to-end test proves, against a real `relayd`:

- pi and claude produce the same typed trace (tool start/end, text, usage);
- the preamble appears on the first turn of a session;
- claude's second turn is launched with `--resume <captured session>`;
- a runner silent past `turn_timeout` is reported as stalled and still finishes;
- a plain CLI works with no parser at all.
