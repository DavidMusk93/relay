---
id: "0020"
title: "Align `escalating review` note rendering with `dispatch` and gate it in render lint"
status: done
priority: P1
area: [web, ux, observability]
created: 2026-12-24
target_gain: "Operators see one pill shape for delegation and escalation instead of a raw `escalating review -> @agent (depth N)` sentence"
---

# 0020 — Escalation notes render as pills, not prose

## Problem

Operator report (#35562): the FE rendered a review escalation as raw prose while
a delegation became a clickable chip:

| Note line                                       | Rendered as                                               |
| ----------------------------------------------- | --------------------------------------------------------- |
| `dispatched @flowkit (depth 1, message #13235)` | jump pill `↗ delegate @flowkit · #13235`                  |
| `escalating review -> @opencode (depth 1)`      | before: plain bullet; now: `⚑ review @opencode · depth 1` |


Two independent drifts caused it:

| Layer              | Defect                                                                                                                |
| ------------------ | --------------------------------------------------------------------------------------------------------------------- |
| `web/src/app.ts`   | The pill regex accepted only `^escalated(?:\s+review)?` while `relay-loop` emits the present tense `escalating`.      |
| `web/src/lib/*.ts` | No directive grammar existed for Markdown bodies, so the same sentence stayed prose outside report notes.             |
| Jump affordance    | `relay-loop` learns the review message id after the report is posted, so the note carries `depth` but no `message #`. |

## Fix

One grammar (`web/src/lib/directives.ts`) now feeds every renderer:

```text
              +----------------------------------------------+
  note        | dispatched @x (depth N, message #M)          |
              | escalating review -> @x (depth N)            |
              +----------------------------------------------+
                 | grammar: web/src/lib/directives.ts
                 v
              +----------------------------------------------+
  classify    | one family, one shape                        |
              | icon + verb + target + ref                   |
              +----------------------------------------------+
                 | note line / prose line
                 v
              +----------------------------------------------+
  render      | report note pill (app.ts)                    |
              | Markdown body pill (markdown.ts)             |
              +----------------------------------------------+
                 | child id known -> resolveEscalationMessageId
                 v
              +----------------------------------------------+
  jump        | button data-open="#M"   (jump pill)          |
              | span   title="depth N"  (static pill)        |
              +----------------------------------------------+
```

- `web/src/lib/directives.ts`: single grammar for `dispatched` and
  `escalat(ing|ed)`, present/past tense, `->`/`→`/`=>` arrows, optional tier,
  optional `(depth N, message #M)`, and an optional address prefix
  (`@opendesign escalating review -> @opencode (depth 1) …`). One pill renderer
  gives both families the same icon slot, verb, target, and reference layout;
  `resolveEscalationMessageId()` finds the review reply so an escalation pill is
  jumpable exactly like a delegation pill.
- `web/src/lib/markdown.ts`: prose lines and list items run through the same
  grammar, so a directive inside a message body becomes a pill in place.
- `web/src/app.ts`: `reportNotes()` delegates both families to the shared module
  (the stale `^escalated` regex is gone).
- `web/src/lib/markdown.ts` (`lintRenderedMarkdown`): new gate fails a render
  that leaks a directive back into `<p>`/`<li>` prose, so the families cannot
  drift apart again.
- `web/style.css`: `esc-pill` is button-capable (hover/lift) and static pills do
  not claim a pointer cursor.

## Formal model (shift-left)

[`web/spec/directive_notes.ts`](../web/spec/directive_notes.ts) — `tla web/spec/directive_notes.ts`:

```text
16 states generated, 9 distinct states found, 0 states left on queue.
The depth of the complete state graph search is 4.
Model checking completed. No error has been found.
```

Invariants: `invNoDirectiveProseLeak`, `invOnePillPerDirective`,
`invJumpTargetIsChild`, `invPillShapeParity`, `invStaticPillOnlyWithoutChild`.

## Verification

| Gate                  | Command                                                                  | Result                                                                                                       |
| --------------------- | ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------ |
| TypeScript build      | `cd web && npm run build`                                                | pass                                                                                                         |
| Web unit tests        | `cd web && npm test`                                                     | `96/96` pass (10 new in `web/test/directives.test.mjs`)                                                      |
| Production corpus     | `cd web && node --test test/corpus-lint.test.mjs`                        | `3/3` pass, `#35562` message renders `data-note-kind="escalation"`                                           |
| Render lint           | `lintRenderedMarkdown` assertions in the same suites                     | leaks flagged, rendered pills clean                                                                          |
| Formal model          | `tla web/spec/directive_notes.ts`                                        | 16 states, 0 errors                                                                                          |
| Deployed (node-1)     | `web/dist` synced to `/opt/relay/web`, rollback in `/opt/relay/web.old`  | `index.html` md5 `ec3860d1…`, `lib/directives.js` md5 `0653211b…`, served `app.js?v=f13811c8`, relayd active |
| Deployed (node-3)     | same atomic swap                                                         | same md5 pair, served `app.js?v=f13811c8`, relayd active                                                     |
| Not deployed (node-2) | ssh `:22` and https `:8791` time out from the build host and from node-1 | `unknown` — host unreachable, so its web root still serves the previous build                                |
