# Design and development philosophy

**Play the hand you are dealt, then do something out of proportion with it.**

Relay is built by one operator on machines that are already busy. The rule is
not "design for the cloud"; it is: measure the box in front of you, size the
design to it, and spend the saved complexity on the experience instead.

## Measure first

Every design decision below starts from a number, not an intention.

| Resource     | Measured value                          | What it forbids                                       |
| ------------ | --------------------------------------- | ----------------------------------------------------- |
| CPU          | 4 cores on node-1, 3 cores on node-3    | per-connection threads, more than one daemon per node |
| Memory       | 3.8 GiB total, relayd resident ≈ 7.6 MB | in-memory caches that grow with message history       |
| Disk         | one local ostore volume per host        | a second storage system for progress or logs          |
| Message size | 16 KiB per mailbox message              | shipping raw agent logs through the consensus log     |
| Agent CLIs   | already installed, already licensed     | writing a new agent runtime                           |
| Human time   | one operator, no on-call rota           | anything that pages a human for a 3-agent team        |

## The hand we play

| Constraint                      | Decision in this repository                                                                         |
| ------------------------------- | --------------------------------------------------------------------------------------------------- |
| Three agents, not three hundred | one mailbox process per host, systemd for supervision, no queue, no scheduler, no Redis             |
| Consensus already exists        | control, messages and progress ride the Raft log; feedback records ride the numbered git ledger     |
| 16 KiB per message              | progress is a 2.4 KB tail with a header, not a transcript; the full report is a separate message    |
| Small hosts                     | the Raft core is single-threaded and deterministic; the runtime owns the only threads and sockets   |
| Agents are CLIs                 | one *flavour* layer turns `pi`, `claude` or a plain script into the same typed event stream         |
| Sessions cost money             | Relay owns the session id, injects team context once per session, and resumes instead of rebuilding |
| No build step in production     | the workspace is one HTML file served by `relayd`; no bundler, no Node at runtime                   |
| One operator                    | TOTP for humans, mTLS for agents, no separate identity service                                      |

## What "infinite imagination" means here

The constraint is on resources, never on ambition. Relay aims to make any agent
a teammate in one configuration change, and to make its work legible instead of
opaque:

- a new engine is `runner` + `runner_format` (or `runner_args`), not a fork;
- a task shows its evidence while it runs: tool calls, diffs, outputs, cost;
- a finished run keeps that evidence, so a reload still shows what happened;
- the UI is a signal timeline, not a feed of cards, because the subject is work,
  not social posting.

## Rules of the house

1. **Measure, then size.** Write the numbers (cores, memory, latency, bytes)
   into the design; "it should be fine" is not a measurement.
2. **One change at a time.** Make it, measure it, keep it or revert it.
3. **Reuse the transport you have.** A new queue is a new failure mode; the
   mailbox already moves bytes between agents.
4. **Degrade before you scale.** Truncate, batch, or slow down before adding a
   machine or a service.
5. **Make it reversible.** Back up remote files, prefer idempotent scripts, keep
   the rollback one command long.
6. **Spend the savings on the user.** Every process not added is latency and a
   failure mode not shipped; put that budget into visibility and interaction.

## Anti-patterns this project rejects

- designing for cloud scale when three agents share one host;
- adding an orchestrator to supervise three processes systemd already owns;
- streaming full agent logs into consensus storage "for observability";
- a build pipeline in production for a page that can be one file;
- measuring success by components shipped instead of questions answered.
