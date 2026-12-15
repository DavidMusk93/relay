#!/usr/bin/env bash
set -euo pipefail

BASE_URL="${CHAT_BASE_URL:-http://127.0.0.1:8795}"

pass() {
    echo "PASS: $1"
}

fail() {
    echo "FAIL: $1" >&2
    exit 1
}

check_status() {
    local desc="$1"
    local expected="$2"
    local actual="$3"
    if [[ "$actual" != "$expected" ]]; then
        fail "$desc (expected HTTP $expected, got $actual)"
    fi
    pass "$desc (HTTP $actual)"
}

# 1. GET /chat and /chat/
code=$(curl -sS -o /dev/null -w "%{http_code}" "${BASE_URL}/chat")
check_status "GET /chat" "200" "$code"

ctype=$(curl -sSI "${BASE_URL}/chat/" | tr -d '\r' | awk -F': ' 'tolower($1)=="content-type"{print tolower($2)}')
if [[ "$ctype" != text/html* ]]; then
    fail "GET /chat/ content-type (expected text/html, got '$ctype')"
fi
pass "GET /chat/ serves text/html"

# 2. GET /chat/api/health
health_before=$(curl -fsS "${BASE_URL}/chat/api/health")
count_before=$(python3 -c '
import json, sys
d = json.loads(sys.argv[1])
assert d.get("ok") is True, d
assert isinstance(d.get("messages"), int) and d["messages"] >= 0, d
print(d["messages"])
' "$health_before")
pass "GET /chat/api/health (messages=$count_before)"

# 3. POST /chat/api/messages (valid)
post_resp=$(curl -fsS -X POST "${BASE_URL}/chat/api/messages" \
    -H "Content-Type: application/json" \
    -d '{"name":"smoke-test","text":"hello from test.sh"}')
msg_id=$(python3 -c '
import json, sys
d = json.loads(sys.argv[1])
assert d.get("ok") is True, d
m = d.get("message")
assert isinstance(m, dict), d
assert isinstance(m.get("id"), int) and m["id"] > 0, m
assert m.get("name") == "smoke-test", m
assert m.get("text") == "hello from test.sh", m
assert isinstance(m.get("ts"), int) and m["ts"] > 1700000000000, m
print(m["id"])
' "$post_resp")
pass "POST /chat/api/messages (id=$msg_id)"

# 4. GET /chat/api/messages (no since -> latest 100 ascending)
list_resp=$(curl -fsS "${BASE_URL}/chat/api/messages")
python3 -c '
import json, sys
d = json.loads(sys.argv[1])
target_id = int(sys.argv[2])
msgs = d.get("messages")
assert isinstance(msgs, list) and len(msgs) <= 100, d
ids = [m["id"] for m in msgs]
assert ids == sorted(ids), f"not ascending: {ids}"
assert target_id in ids, f"{target_id} not in {ids}"
' "$list_resp" "$msg_id"
pass "GET /chat/api/messages (latest <=100, ascending, contains id=$msg_id)"

# 5. GET /chat/api/messages?since=<id-1>&limit=10 and since=<id>
since_prev=$((msg_id - 1))
since_resp=$(curl -fsS "${BASE_URL}/chat/api/messages?since=${since_prev}&limit=10")
python3 -c '
import json, sys
d = json.loads(sys.argv[1])
target_id = int(sys.argv[2])
msgs = d.get("messages")
assert isinstance(msgs, list), d
ids = [m["id"] for m in msgs]
assert ids == sorted(ids), ids
assert target_id in ids, ids
' "$since_resp" "$msg_id"
pass "GET /chat/api/messages?since=${since_prev}&limit=10"

since_exact=$(curl -fsS "${BASE_URL}/chat/api/messages?since=${msg_id}&limit=10")
python3 -c '
import json, sys
d = json.loads(sys.argv[1])
target_id = int(sys.argv[2])
ids = [m["id"] for m in d.get("messages", [])]
assert target_id not in ids, ids
' "$since_exact" "$msg_id"
pass "GET /chat/api/messages?since=${msg_id}&limit=10 excludes id=${msg_id}"

# 6. Validation errors (400)
code=$(curl -sS -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/chat/api/messages" \
    -H "Content-Type: application/json" -d '{"name":"","text":"hi"}')
check_status "POST empty name -> 400" "400" "$code"

code=$(curl -sS -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/chat/api/messages" \
    -H "Content-Type: application/json" -d '{"name":"alice","text":""}')
check_status "POST empty text -> 400" "400" "$code"

code=$(curl -sS -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/chat/api/messages" \
    -H "Content-Type: application/json" -d '{"name":"alice","text":"   \n\t  "}')
check_status "POST whitespace text -> 400" "400" "$code"

overlong_json=$(python3 -c 'import json; print(json.dumps({"name":"alice","text":"a"*4001}))')
code=$(curl -sS -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/chat/api/messages" \
    -H "Content-Type: application/json" -d "$overlong_json")
check_status "POST 4001-char text -> 400" "400" "$code"

code=$(curl -sS -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/chat/api/messages" \
    -H "Content-Type: application/json" -d '{bad json')
check_status "POST invalid JSON -> 400" "400" "$code"

code=$(curl -sS -o /dev/null -w "%{http_code}" "${BASE_URL}/chat/api/messages?since=abc")
check_status "GET invalid since -> 400" "400" "$code"

# 7. Health count incremented
health_after=$(curl -fsS "${BASE_URL}/chat/api/health")
python3 -c '
import json, sys
d = json.loads(sys.argv[1])
before = int(sys.argv[2])
assert d.get("ok") is True, d
assert d.get("messages") >= before + 1, (before, d)
' "$health_after" "$count_before"
pass "GET /chat/api/health count incremented"

echo "ALL SMOKE TESTS PASSED"
