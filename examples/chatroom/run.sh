#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PIDFILE="$DIR/server.pid"
LOGFILE="$DIR/server.log"
HOST="${CHAT_HOST:-127.0.0.1}"
PORT="${CHAT_PORT:-8795}"
HEALTH_URL="http://${HOST}:${PORT}/chat/api/health"

is_running() {
    if [[ -f "$PIDFILE" ]]; then
        local pid
        pid="$(cat "$PIDFILE" 2>/dev/null || true)"
        if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
            return 0
        fi
    fi
    return 1
}

stop_server() {
    if [[ -f "$PIDFILE" ]]; then
        local pid
        pid="$(cat "$PIDFILE" 2>/dev/null || true)"
        if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
            kill "$pid" 2>/dev/null || true
            for _ in $(seq 1 30); do
                if ! kill -0 "$pid" 2>/dev/null; then
                    break
                fi
                sleep 0.1
            done
            if kill -0 "$pid" 2>/dev/null; then
                kill -9 "$pid" 2>/dev/null || true
            fi
        fi
        rm -f "$PIDFILE"
    fi
}

start_server() {
    stop_server
    if command -v setsid >/dev/null 2>&1; then
        setsid env CHAT_HOST="$HOST" CHAT_PORT="$PORT" python3 -u "$DIR/server.py" \
            >> "$LOGFILE" 2>&1 < /dev/null &
    else
        nohup env CHAT_HOST="$HOST" CHAT_PORT="$PORT" python3 -u "$DIR/server.py" \
            >> "$LOGFILE" 2>&1 < /dev/null &
    fi
    local pid=$!
    echo "$pid" > "$PIDFILE"

    for _ in $(seq 1 50); do
        if ! kill -0 "$pid" 2>/dev/null; then
            echo "ERROR: server exited prematurely. Recent log:" >&2
            tail -n 30 "$LOGFILE" >&2 || true
            rm -f "$PIDFILE"
            exit 1
        fi
        if curl -fsS "$HEALTH_URL" >/dev/null 2>&1; then
            echo "Chatroom server started (pid=$pid, url=http://${HOST}:${PORT}/chat/)"
            return 0
        fi
        sleep 0.1
    done

    echo "ERROR: server did not become healthy in time. Recent log:" >&2
    tail -n 30 "$LOGFILE" >&2 || true
    exit 1
}

status_server() {
    if is_running; then
        local pid
        pid="$(cat "$PIDFILE")"
        echo "running (pid=$pid)"
        curl -fsS "$HEALTH_URL" && echo ""
    else
        echo "stopped"
        return 1
    fi
}

cmd="${1:-restart}"
case "$cmd" in
    start|restart)
        start_server
        ;;
    stop)
        stop_server
        echo "stopped"
        ;;
    status)
        status_server
        ;;
    *)
        echo "Usage: $0 {start|restart|stop|status}" >&2
        exit 2
        ;;
esac
