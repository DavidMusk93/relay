# Temporary Chatroom

A single-room, no-login web chat: Python 3 stdlib backend + one self-contained `index.html`
(vanilla HTML/CSS/JS, no CDN, no build step, no external dependencies).

- Local: <http://127.0.0.1:8795/chat/>
- Public (via cloudflared, wired by the lead): <https://xyz69.top/chat/>

## Files

| File                                    | Owner   | Purpose                                                                                                                                                              |
| --------------------------------------- | ------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `server.py`                             | agy-dev | `ThreadingHTTPServer` + `sqlite3` storage (`chat.db`), API under `/chat/api/`, serves `index.html` on `/chat` and `/chat/`                                           |
| `run.sh`                                | agy-dev | `start \| restart \| stop \| status`; binds `127.0.0.1:8795`, pid in `server.pid`, log in `server.log`                                                               |
| `test.sh`                               | agy-dev | curl/HTTP smoke test of the API contract                                                                                                                             |
| `index.html`                            | pi-go   | Single-room UI: nickname (localStorage), bubbles with initials + time, history load, 1.5 s polling, Enter to send, empty state, connection banner, character counter |
| `README.md`                             | pi-od   | This document                                                                                                                                                        |
| `chat.db`, `chat.db-wal`, `chat.db-shm` | runtime | SQLite message store (persisted in this workdir)                                                                                                                     |

## Run

```bash
cd /root/crew/.tmp/chatroom
./run.sh start      # or ./run.sh restart
./run.sh status     # pid + /chat/api/health
./run.sh stop
tail -f server.log
```

Port/host/db can be overridden with `CHAT_PORT`, `CHAT_HOST`, `CHAT_DB`
(e.g. `CHAT_PORT=8796 CHAT_DB=/tmp/x.db python3 server.py`).

## Test

```bash
cd /root/crew/.tmp/chatroom
./test.sh                       # backend smoke test, curl + python3 only
curl -s http://127.0.0.1:8795/chat/api/health
```

## API

| Method | Path                                      | Behaviour                                                                                                   |
| ------ | ----------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| GET    | `/chat`, `/chat/`                         | Serves `index.html` (`text/html; charset=utf-8`, `Cache-Control: no-cache`)                                 |
| GET    | `/chat/api/health`                        | `{"ok":true,"messages":<count>}`                                                                            |
| GET    | `/chat/api/messages`                      | latest 100 messages, ascending by `id`                                                                      |
| GET    | `/chat/api/messages?since=<id>&limit=<n>` | messages with `id > since`, ascending; `limit` clamped to 500                                               |
| POST   | `/chat/api/messages`                      | body `{"name":"alice","text":"hi"}` → `{"ok":true,"message":{"id":1,"name":"alice","text":"hi","ts":<ms>}}` |

Validation: `name`/`text` must be non-empty strings after `trim` (400 otherwise), `text` ≤ 4000
chars, `name` ≤ 100 chars, request body ≤ 64 KiB (413), invalid JSON/params → 400,
other methods → 405. Responses set `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`.

## Verification performed (pi-od)

| Area                                            | Result                                                                                                                                                                                              |
| ----------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Backend contract + edge cases (32 checks)       | all pass: routes, HEAD, 404, 400/413/405, `since`/`limit` bounds, 4000-char boundary, unicode, XSS payload stored verbatim                                                                          |
| Concurrency                                     | 30 parallel POSTs → 30 unique ids, no gaps, list strictly ascending                                                                                                                                 |
| Persistence                                     | `./run.sh restart` keeps message count identical (SQLite WAL)                                                                                                                                       |
| Browser E2E (Playwright/Chromium, live service) | 25 checks pass: render, day divider, Enter-to-send, counter, localStorage nickname, 2 s polling picks up other clients, no duplicate rows, offline banner + retry recovery, mobile/dark-mode layout |
| Isolated empty-room instance (`CHAT_PORT=8796`) | 24 checks pass: empty state, first message, Shift+Enter newline, maxlength 4000, send-failure keeps draft, jump-pill/unread badge                                                                   |
| Public URL E2E through the tunnel               | 6 checks pass: `https://xyz69.top/chat/` serves the same HTML (md5 identical), health/POST/GET work over HTTPS, two browsers see each other's messages in ≤2 s                                      |
| XSS                                             | `innerHTML` is never used; `<img src=x onerror=...><b>` renders as literal text, no handler fires                                                                                                   |
| Layout                                          | no horizontal overflow at 390 px and 1280 px; long unbroken strings wrap; dark mode + `prefers-reduced-motion` supported                                                                            |
| Self-contained                                  | only same-origin requests; the single `http://www.w3.org/2000/svg` string is the SVG XML namespace, not a fetch                                                                                     |

## Known issues / notes

- The room is public and unauthenticated by design; names are client-chosen and unverified.
- SQLite grows without pruning; this is a temporary room, `rm chat.db*` resets history
  (stop the server first). The current `chat.db` intentionally contains messages from the
  smoke/E2E runs (`smoke-test`, `qa-*`, `flood`, `longword-user`).
- Initial load fetches only the latest 100 messages and there is no "load older" control, so
  history beyond 100 messages is not reachable from the UI (by API contract design).
- Minor visual nit reported to the frontend owner (not blocking): `.msg { align-items: flex-end }`
  keeps the avatar at the bubble's bottom edge, so for a multi-line message the avatar sits far
  from its nickname/time header; `.msg:not(.grouped) .avatar { align-self: flex-start; }` aligns it
  with the header instead.
- Light-mode contrast measured after the frontend owner's palette fixes: `--muted #687187` is
  4.88:1 on the panel / 4.52:1 on `--panel-2` (AA pass), `--danger #c81e1e` 5.24:1 on the banner,
  white on `--accent-2 #5b5ef0` 4.88:1 (AA pass). Only `--muted` on the page background
  (`#eef1f8`, 4.32:1) is slightly under; no body text uses that pairing.
