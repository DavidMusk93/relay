---
id: "0001"
title: "Unified composerTarget() and openTask() state machine"
status: done
priority: P0
area: [web, routing, ux]
created: 2026-12-20
target_gain: "Composer hint and send() never diverge; no silent draft pollution; consistent task-open behavior across all entry points"
---

## Problem
- Replying inside focused thread `#9127` displayed `→ @flowkit`, but `send()` routed to `#chatroom`, allowing `agy-dev` to claim `#10440` and fail as `#10444`.
- `focusTask(0)` left stale `replyTo` and `hintTarget`; `setReply()` injected `@agent ` into user drafts and re-opened a redundant `replyBar` after sending.
- Default room `#chatroom` hid active `#byte-devops` work.

## Fix
- Single source of truth `composerTarget(bodyText?)` shared by `updateHint()`, `syncInput()`, and `send()`.
- Unified `openTask(id)` auto-switches `activeRoom` to `all` when target task is filtered out.
- Removed redundant root `replyBar` when `focusBar` is active; stopped injecting `@agent ` into drafts.
- Default room changed to `all`.

## Verification
- `web/spec/interactions.ts` (`npx tla spec/interactions.ts`): `1082` generated, `113` distinct, depth `6`, `0` violations.
- Commits: `40fdf7f`, `fe6fe8f`, `56ecfdc`.
