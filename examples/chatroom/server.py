#!/usr/bin/env python3
"""Minimal single-room chatroom backend using Python 3 stdlib + sqlite3."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import signal
import sqlite3
import sys
import threading
import time
import urllib.parse

WORKDIR = os.path.dirname(os.path.abspath(__file__))
HOST = os.environ.get("CHAT_HOST", "127.0.0.1")
PORT = int(os.environ.get("CHAT_PORT", "8795"))
DB_PATH = os.environ.get("CHAT_DB", os.path.join(WORKDIR, "chat.db"))
INDEX_PATH = os.path.join(WORKDIR, "index.html")

MAX_TEXT_LEN = 4000
MAX_NAME_LEN = 100
DEFAULT_LIMIT = 100
MAX_LIMIT = 500
MAX_BODY_BYTES = 65536


class MessageStore:
    def __init__(self, db_path: str) -> None:
        self._db_path = db_path
        self._lock = threading.Lock()
        self._conn = sqlite3.connect(
            db_path, timeout=10.0, check_same_thread=False
        )
        self._conn.row_factory = sqlite3.Row
        with self._lock:
            self._conn.execute("PRAGMA journal_mode=WAL;")
            self._conn.execute("PRAGMA synchronous=NORMAL;")
            self._conn.execute(
                """
                CREATE TABLE IF NOT EXISTS messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    text TEXT NOT NULL,
                    ts INTEGER NOT NULL
                )
                """
            )
            self._conn.commit()

    def count(self) -> int:
        with self._lock:
            row = self._conn.execute(
                "SELECT COUNT(*) AS cnt FROM messages"
            ).fetchone()
            return int(row["cnt"])

    def list_messages(self, since: int | None, limit: int) -> list[dict]:
        with self._lock:
            if since is None:
                rows = self._conn.execute(
                    """
                    SELECT id, name, text, ts FROM (
                        SELECT id, name, text, ts
                        FROM messages
                        ORDER BY id DESC
                        LIMIT ?
                    )
                    ORDER BY id ASC
                    """,
                    (limit,),
                ).fetchall()
            else:
                rows = self._conn.execute(
                    """
                    SELECT id, name, text, ts
                    FROM messages
                    WHERE id > ?
                    ORDER BY id ASC
                    LIMIT ?
                    """,
                    (since, limit),
                ).fetchall()
        return [
            {
                "id": int(r["id"]),
                "name": r["name"],
                "text": r["text"],
                "ts": int(r["ts"]),
            }
            for r in rows
        ]

    def add_message(self, name: str, text: str) -> dict:
        ts = int(time.time() * 1000)
        with self._lock:
            cur = self._conn.execute(
                "INSERT INTO messages (name, text, ts) VALUES (?, ?, ?)",
                (name, text, ts),
            )
            self._conn.commit()
            msg_id = int(cur.lastrowid)
        return {"id": msg_id, "name": name, "text": text, "ts": ts}

    def close(self) -> None:
        with self._lock:
            self._conn.close()


class ChatServer(ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True

    def __init__(self, server_address, handler_cls, store: MessageStore) -> None:
        self.store = store
        super().__init__(server_address, handler_cls)


class ChatHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt: str, *args) -> None:
        ts = time.strftime("%Y-%m-%d %H:%M:%S")
        sys.stdout.write(f"[{ts}] {self.address_string()} - {fmt % args}\n")
        sys.stdout.flush()

    def _send_bytes(
        self,
        status: int,
        body: bytes,
        content_type: str,
        cache_control: str = "no-store",
        head_only: bool = False,
    ) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", cache_control)
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Connection", "close")
        self.end_headers()
        if not head_only:
            self.wfile.write(body)

    def _send_json(self, status: int, payload: dict, head_only: bool = False) -> None:
        body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode(
            "utf-8"
        )
        self._send_bytes(
            status,
            body,
            "application/json; charset=utf-8",
            cache_control="no-store",
            head_only=head_only,
        )

    def _serve_index(self, head_only: bool = False) -> None:
        try:
            with open(INDEX_PATH, "rb") as f:
                data = f.read()
        except FileNotFoundError:
            self._send_json(
                503, {"ok": False, "error": "index.html not found"}, head_only=head_only
            )
            return
        self._send_bytes(
            200,
            data,
            "text/html; charset=utf-8",
            cache_control="no-cache",
            head_only=head_only,
        )

    def _handle_get(self, head_only: bool = False) -> None:
        parsed = urllib.parse.urlsplit(self.path)
        path = parsed.path

        if path in ("/chat", "/chat/"):
            self._serve_index(head_only=head_only)
            return

        if path == "/chat/api/health":
            count = self.server.store.count()
            self._send_json(
                200, {"ok": True, "messages": count}, head_only=head_only
            )
            return

        if path == "/chat/api/messages":
            qs = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)
            since = None
            if "since" in qs and qs["since"][0] != "":
                try:
                    since = int(qs["since"][0])
                except ValueError:
                    self._send_json(
                        400,
                        {"ok": False, "error": "Invalid 'since' parameter"},
                        head_only=head_only,
                    )
                    return
                if since < 0:
                    self._send_json(
                        400,
                        {"ok": False, "error": "'since' must be >= 0"},
                        head_only=head_only,
                    )
                    return

            limit = DEFAULT_LIMIT
            if "limit" in qs and qs["limit"][0] != "":
                try:
                    limit = int(qs["limit"][0])
                except ValueError:
                    self._send_json(
                        400,
                        {"ok": False, "error": "Invalid 'limit' parameter"},
                        head_only=head_only,
                    )
                    return
                if limit <= 0:
                    self._send_json(
                        400,
                        {"ok": False, "error": "'limit' must be > 0"},
                        head_only=head_only,
                    )
                    return
                limit = min(limit, MAX_LIMIT)

            messages = self.server.store.list_messages(since=since, limit=limit)
            self._send_json(200, {"messages": messages}, head_only=head_only)
            return

        self._send_json(404, {"ok": False, "error": "Not found"}, head_only=head_only)

    def do_GET(self) -> None:
        self._handle_get(head_only=False)

    def do_HEAD(self) -> None:
        self._handle_get(head_only=True)

    def do_POST(self) -> None:
        parsed = urllib.parse.urlsplit(self.path)
        if parsed.path != "/chat/api/messages":
            self._send_json(404, {"ok": False, "error": "Not found"})
            return

        content_length_raw = self.headers.get("Content-Length")
        if content_length_raw is None:
            self._send_json(400, {"ok": False, "error": "Missing Content-Length"})
            return
        try:
            content_length = int(content_length_raw)
        except ValueError:
            self._send_json(400, {"ok": False, "error": "Invalid Content-Length"})
            return
        if content_length < 0 or content_length > MAX_BODY_BYTES:
            self._send_json(413, {"ok": False, "error": "Request body too large"})
            return

        raw_body = self.rfile.read(content_length)
        try:
            payload = json.loads(raw_body.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            self._send_json(400, {"ok": False, "error": "Invalid JSON body"})
            return

        if not isinstance(payload, dict):
            self._send_json(400, {"ok": False, "error": "JSON body must be an object"})
            return

        raw_name = payload.get("name")
        raw_text = payload.get("text")
        if not isinstance(raw_name, str) or not isinstance(raw_text, str):
            self._send_json(
                400, {"ok": False, "error": "'name' and 'text' must be strings"}
            )
            return

        name = raw_name.strip()
        text = raw_text.strip()
        if not name:
            self._send_json(400, {"ok": False, "error": "'name' must not be empty"})
            return
        if not text:
            self._send_json(400, {"ok": False, "error": "'text' must not be empty"})
            return
        if len(name) > MAX_NAME_LEN:
            self._send_json(
                400,
                {"ok": False, "error": f"'name' exceeds {MAX_NAME_LEN} characters"},
            )
            return
        if len(raw_text) > MAX_TEXT_LEN or len(text) > MAX_TEXT_LEN:
            self._send_json(
                400,
                {"ok": False, "error": f"'text' exceeds {MAX_TEXT_LEN} characters"},
            )
            return

        message = self.server.store.add_message(name=name, text=text)
        self._send_json(200, {"ok": True, "message": message})

    def do_PUT(self) -> None:
        self._send_json(405, {"ok": False, "error": "Method not allowed"})

    def do_DELETE(self) -> None:
        self._send_json(405, {"ok": False, "error": "Method not allowed"})

    def do_PATCH(self) -> None:
        self._send_json(405, {"ok": False, "error": "Method not allowed"})


def main() -> None:
    store = MessageStore(DB_PATH)
    server = ChatServer((HOST, PORT), ChatHandler, store)

    def _shutdown_handler(signum, _frame):
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, _shutdown_handler)
    signal.signal(signal.SIGINT, _shutdown_handler)

    sys.stdout.write(f"Chatroom server listening on http://{HOST}:{PORT}/chat/\n")
    sys.stdout.flush()
    try:
        server.serve_forever()
    finally:
        server.server_close()
        store.close()


if __name__ == "__main__":
    main()
