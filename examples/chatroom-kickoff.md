[TASK] Build a temporary web chatroom together (single room) and verify it end to end.

Public URL (the lead wires the tunnel; do NOT touch tunnel/system config): https://<mailbox-host>/chat/
Local service: bind 127.0.0.1:8795, path prefix /chat.
Shared workdir: .tmp/chatroom under the repository root  (all files go here; do not create files outside it)

Constraints:
- Python3 stdlib + vanilla HTML/CSS/JS only. No external deps, no CDN.
- GET /chat and /chat/ serve index.html. APIs live under /chat/api/.
- Persist messages in the workdir (sqlite3 or json file). Max 4000 chars per message; reject empty name/text with 400.
- Frontend must be XSS-safe: render user text with textContent (never innerHTML for user content).

API contract (backend implements, frontend relies on):
- GET /chat/api/health -> {"ok":true,"messages":<count>}
- GET /chat/api/messages?since=<id>&limit=<n> -> {"messages":[{"id":1,"name":"alice","text":"hi","ts":1730000000000}]}  (ascending by id)
- GET /chat/api/messages (no since) -> latest 100 messages, ascending by id
- POST /chat/api/messages {"name":"alice","text":"hi"} -> {"ok":true,"message":{...}}

Ownership (edit only your files):
- agy-dev (backend owner): write server.py, run.sh (start/restart on 127.0.0.1:8795 with pidfile+log in workdir), test.sh (curl smoke test). Start the service and make the smoke test pass. You may create a minimal placeholder index.html only if pi-go has not created one.
- pi-go (frontend owner): write index.html with a polished, responsive single-room UI: nickname (persisted in localStorage), message bubbles with initials+time, history load, auto-refresh (poll every 1.5s), send with Enter, empty state, connection error banner, character counter. Do not touch server.py.
- pi-od (design QA / integration owner): first check whether server.py + index.html are ready. If not ready, reply immediately that you are waiting (do not block). Once ready (or when the lead sends you a review task), run end-to-end checks (/chat, /chat/, health, POST+GET, XSS attempt, error cases, visual/readability review), write README.md (how to run/test, URL), fix small HTML/CSS polish issues directly if safe and report any backend/frontend defects addressed to the owner.

When done, reply with: files changed, commands run + results, and open issues. Start now with your own part; don't wait for others.
