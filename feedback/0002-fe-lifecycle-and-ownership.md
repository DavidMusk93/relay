---
id: "0002"
title: "FE refresh lifecycle, deep-link ownership, latest owner, and dismiss cache key"
status: done
priority: P1
area: [web, lifecycle, ownership]
created: 2026-12-20
target_gain: "No dropped post-mutation reloads, no stale async focus hijacks, accurate handoff owner, instant dismiss repaint"
---

## Problem
- `load()` dropped mutation-triggered reloads when a background poll was in flight.
- `openDeepLink()` called `focusTask()` without verifying `hashTask() === id`.
- `focusedThreadAgent()` returned the first report author instead of the latest/active agent.
- `renderQueueRail()` `qKey` omitted `isDismissed`.

## Fix
- Added `pendingReload` single-flight coalescing in `load()`.
- Added ownership guard `if (hashTask() !== id) return;` in `openDeepLink()`.
- Updated `focusedThreadAgent()` to return live progress owner or latest report author.
- Included `dismissed` bit in `qKey`.

## Verification
- `web/spec/lifecycle_ownership.ts` (`npx tla spec/lifecycle_ownership.ts`): `3901` generated, `480` distinct, depth `10`, `0` violations.
- Commit: `56ecfdc`.
