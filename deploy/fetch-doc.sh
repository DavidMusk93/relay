#!/usr/bin/env bash
# Read-only Markdown document fetcher for Relay FE (/api/doc).
# Args: $1 = relative .md path, $2 = agent (optional), $3 = thread root id (optional).
set -euo pipefail

PATH_ARG="${1:-}"
AGENT_ARG="${2:-}"
ROOT_ARG="${3:-}"
DOC_HOST="${RELAY_DOC_HOST:-d2-ts}"

# Strict input validation (defense-in-depth alongside mailbox.c).
if [ -z "$PATH_ARG" ] || [ ${#PATH_ARG} -gt 256 ]; then
  exit 22
fi
case "$PATH_ARG" in
  /*|*..*|*\\*) exit 22 ;;
  *.md) ;;
  *) exit 22 ;;
esac
if ! printf '%s' "$PATH_ARG" | grep -Eq '^[A-Za-z0-9._/-]+\.md$'; then
  exit 22
fi
if [ -n "$AGENT_ARG" ] && ! printf '%s' "$AGENT_ARG" | grep -Eq '^[A-Za-z0-9_-]{1,32}$'; then
  exit 22
fi
if [ -n "$ROOT_ARG" ] && ! printf '%s' "$ROOT_ARG" | grep -Eq '^[0-9]{1,12}$'; then
  exit 22
fi

exec ssh -o BatchMode=yes \
  -o ConnectTimeout=5 \
  -o StrictHostKeyChecking=accept-new \
  -o ControlMaster=auto \
  -o ControlPath=/tmp/relay-doc-ssh.sock \
  -o ControlPersist=600 \
  "$DOC_HOST" \
  python3 - "$PATH_ARG" "$AGENT_ARG" "$ROOT_ARG" <<'PY'
import glob, json, os, subprocess, sys

rel = sys.argv[1].lstrip("./")
agent = sys.argv[2] if len(sys.argv) > 2 else ""
root_id = sys.argv[3] if len(sys.argv) > 3 else ""

if not rel.endswith(".md") or rel.startswith("/") or ".." in rel.split("/"):
    sys.exit(22)

AGENT_REPOS = {
    "flowkit": "/root/Documents/flowkit",
    "gw": "/root/Documents/gateway.master",
    "fd": "/var/lib/relay-agents/worktrees/byte-devops-fd",
    "se": "/var/lib/relay-agents/worktrees/byte-devops-se",
    "velox": "/var/lib/relay-agents/worktrees/byte-devops-velox",
}

ALLOW_PREFIXES = (
    "/root/Documents/",
    "/var/lib/relay-agents/worktrees/",
)

MAX_BYTES = 2 * 1024 * 1024

def try_read_file(base_dir: str, rel_path: str):
    if not os.path.isdir(base_dir):
        return None
    base_real = os.path.realpath(base_dir)
    if not any(base_real.startswith(p) or base_real == p.rstrip("/") for p in ALLOW_PREFIXES):
        return None
    cand = os.path.realpath(os.path.join(base_real, rel_path))
    if not (cand == base_real or cand.startswith(base_real + os.sep)):
        return None
    if not os.path.isfile(cand):
        return None
    st = os.stat(cand)
    if st.st_size > MAX_BYTES:
        return None
    with open(cand, "rb") as f:
        raw = f.read()
    if b"\x00" in raw:
        return None
    try:
        return raw.decode("utf-8"), base_dir
    except UnicodeDecodeError:
        return None

def try_git_show(repo_dir: str, rel_path: str):
    if not os.path.isdir(os.path.join(repo_dir, ".git")) and not os.path.isfile(os.path.join(repo_dir, ".git")):
        return None
    for ref in ("origin/main", "origin/master", "HEAD"):
        try:
            r = subprocess.run(
                ["git", "-C", repo_dir, "show", f"{ref}:{rel_path}"],
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                timeout=3,
            )
            if r.returncode == 0 and len(r.stdout) <= MAX_BYTES and b"\x00" not in r.stdout:
                return r.stdout.decode("utf-8"), f"{os.path.basename(repo_dir)}@{ref}"
        except Exception:
            continue
    return None

search_dirs = []
if root_id:
    search_dirs.extend(sorted(glob.glob(f"/var/lib/relay-agents/worktrees/*-tasks/task-{root_id}")))
if agent in AGENT_REPOS:
    search_dirs.append(AGENT_REPOS[agent])
for d in (
    "/root/Documents/flowkit",
    "/root/Documents/gateway.master",
    "/root/Documents/fringedb",
    "/var/lib/relay-agents/worktrees/byte-devops-fd",
    "/var/lib/relay-agents/worktrees/byte-devops-se",
    "/var/lib/relay-agents/worktrees/byte-devops-velox",
):
    if d not in search_dirs:
        search_dirs.append(d)

for d in search_dirs:
    res = try_read_file(d, rel)
    if res:
        content, src = res
        sys.stdout.write(json.dumps({"path": rel, "source": src, "content": content}, ensure_ascii=False))
        sys.exit(0)

# Fallback: git show from origin/main or origin/master if worktree was cleaned up.
git_repos = []
if agent in AGENT_REPOS:
    git_repos.append(AGENT_REPOS[agent])
for d in (
    "/root/Documents/flowkit",
    "/root/Documents/gateway.master",
    "/root/Documents/fringedb",
    "/var/lib/relay-agents/worktrees/byte-devops-fd",
    "/var/lib/relay-agents/worktrees/byte-devops-se",
    "/var/lib/relay-agents/worktrees/byte-devops-velox",
):
    if d not in git_repos:
        git_repos.append(d)

for repo in git_repos:
    res = try_git_show(repo, rel)
    if res:
        content, src = res
        sys.stdout.write(json.dumps({"path": rel, "source": src, "content": content}, ensure_ascii=False))
        sys.exit(0)

sys.exit(44)
PY
