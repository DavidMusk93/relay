---
id: "0006"
title: "Audit close-out: remove FE/BE feedback leftovers and register layerfs-mcp"
status: done
priority: P1
area: [web, backend, mcp, audit]
created: 2026-12-21
target_gain: "Zero dead Feedback UI/routes left after migrating to feedback/ ledger; layerfs-mcp wired into d2-ts MCP config"
---

## Problem
After creating the `feedback/` ledger and removing the FE `Feedback` tab (`c2b8ebe`), an end-to-end audit caught three incomplete items:
1. `layerfs-mcp` was installed on `d2-ts` (`/usr/local/bin/layerfs-mcp`) but not registered in `/root/.codex/config.toml`.
2. FE still had two leftover references (`web/style.css:891` `data-mtab="feedback"` selector and `web/src/app.ts:1971` comment).
3. BE (`src/mailbox/mailbox.c`) still exposed `/v1/feedback` and `/v1/feedback/<id>/status` HTTP endpoints.

## Fix
- Registered `[mcp_servers.layerfs]` in `d2-ts:/root/.codex/config.toml` (backup created).
- Removed leftover `data-mtab="feedback"` CSS selector and stale comment in `web/`.
- Removed `/v1/feedback` HTTP routes and handlers in `src/mailbox/mailbox.c` while keeping Raft snapshot/log restore tolerant of historical `feedback` entries so existing snapshots boot cleanly.

## Verification
- `make release`, `web` build & `npm test` (`32/32`), cluster deploy (3/3 nodes `ok`).
- `grep -i feedback /root/relay/web/index.html /root/relay/web/src/ /root/relay/web/style.css` returns clean.
