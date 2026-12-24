#!/usr/bin/env bash
# Gate: every running relay agent loop must execute the binary that is on disk.
#
#   deploy/verify-agent-runtime.sh                 # dynamic: every relay-agent@*
#   deploy/verify-agent-runtime.sh --unit relay-agent@se.service
#   deploy/verify-agent-runtime.sh --json          # machine readable verdict
#
# Why this exists: `systemctl is-active` only proves that a process is alive. A
# loop keeps running the inode it started from, so replacing the binary on disk
# (or restarting only some instances) leaves old processes answering requests
# with old behaviour while every unit still reports `active`. That happened on
# d2 on 2026-12-24: seven of eight `relay-agent@*` instances kept a binary that
# predated the `relay-blocker` gate, so legitimate human-authorization blockers
# were escalated to L1 review again.
#
# Per unit the gate proves four independent things:
#   1. the unit is `active`;
#   2. sha256(/proc/<pid>/exe) == sha256(ExecStart binary on disk);
#   3. ExecMainStartTimestamp >= disk binary mtime (the process is not older
#      than the file it should be running);
#   4. the running image still carries the capability marker that
#      `--marker` names, `--min-marker` times (default `relay-blocker` >= 2).
#
# Exit code 0 = every checked unit matches. 1 = at least one mismatch.
set -euo pipefail

UNIT_PATTERN="${UNIT_PATTERN:-relay-agent@*.service}"
MARKER="${MARKER:-relay-blocker}"
MIN_MARKER="${MIN_MARKER:-2}"
JSON=0
DECLARED_UNITS=()

usage() {
  sed -n '2,26p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
    --unit) DECLARED_UNITS+=("$2"); shift 2 ;;
    --unit=*) DECLARED_UNITS+=("${1#*=}"); shift ;;
    --pattern) UNIT_PATTERN="$2"; shift 2 ;;
    --marker) MARKER="$2"; shift 2 ;;
    --min-marker) MIN_MARKER="$2"; shift 2 ;;
    --json) JSON=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

json_escape() {
  local s="$1"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  printf '%s' "$s"
}

# `strings` is the documented probe; fall back to a binary grep when binutils is
# absent so the gate never silently passes because the tool is missing.
marker_count() {
  local file="$1"
  if command -v strings >/dev/null 2>&1; then
    strings "$file" 2>/dev/null | grep -cF -- "$MARKER" || true
  else
    grep -aoF -- "$MARKER" "$file" 2>/dev/null | wc -l | tr -d ' ' || true
  fi
}

sha16() { sha256sum "$1" 2>/dev/null | cut -c1-16; }
sha256_full() { sha256sum "$1" 2>/dev/null | cut -d' ' -f1; }

# Process start time in epoch seconds. `systemctl show --timestamp=unix` needs
# systemd 245+; d2 runs 241, so derive it from /proc/<pid>/stat field 22
# (starttime in clock ticks since boot) plus the kernel boot time.
proc_start_epoch() {
  local pid="$1" stat_line starttime btime hz
  [ -r "/proc/$pid/stat" ] || return 1
  stat_line=$(cat "/proc/$pid/stat" 2>/dev/null) || return 1
  starttime=$(printf '%s' "${stat_line##*) }" | awk '{print $20}')
  btime=$(awk '/^btime /{print $2; exit}' /proc/stat)
  hz=$(getconf CLK_TCK 2>/dev/null || echo 100)
  [ -n "$starttime" ] && [ -n "$btime" ] || return 1
  echo $(( btime + starttime / hz ))
}

iso() { [ "${1:-0}" -gt 0 ] 2>/dev/null && date -d "@$1" -Iseconds || printf '%s' "$1"; }

if [ "${#DECLARED_UNITS[@]}" -eq 0 ]; then
  while read -r unit; do
    [ -n "$unit" ] && DECLARED_UNITS+=("$unit")
  done < <(systemctl list-units --type=service --all --no-legend --plain "$UNIT_PATTERN" 2>/dev/null | awk '{print $1}')
fi

if [ "${#DECLARED_UNITS[@]}" -eq 0 ]; then
  echo "no units matched pattern '$UNIT_PATTERN'" >&2
  exit 2
fi

rows=()
fail=0

for unit in "${DECLARED_UNITS[@]}"; do
  state=$(systemctl is-active "$unit" 2>/dev/null || true)
  pid=$(systemctl show -p MainPID --value "$unit" 2>/dev/null || echo 0)
  exec_start=$(systemctl show -p ExecStart --value "$unit" 2>/dev/null || true)
  disk_path=${exec_start#*path=}
  disk_path=${disk_path%% ;*}
  [ "$disk_path" = "$exec_start" ] && disk_path=""

  problems=()

  [ "$state" = active ] || problems+=("state=$state")

  if [ -z "$pid" ] || [ "$pid" = 0 ] || [ ! -d "/proc/$pid" ]; then
    pid=0
    problems+=("no-main-pid")
  fi

  run_exe=""
  run_sha=""
  run_marker=0
  started=0
  if [ "$pid" != 0 ]; then
    started=$(proc_start_epoch "$pid" || echo 0)
    run_exe=$(readlink "/proc/$pid/exe" 2>/dev/null || true)
    run_sha=$(sha256_full "/proc/$pid/exe" 2>/dev/null || true)
    run_marker=$(marker_count "/proc/$pid/exe")
    [ -n "$run_sha" ] || problems+=("exe-unreadable")
  fi
  deleted=no
  case "$run_exe" in
    *" (deleted)") deleted=yes ;;
  esac

  disk_sha=""
  disk_mtime=0
  if [ -z "$disk_path" ]; then
    problems+=("no-execstart-path")
  elif [ ! -f "$disk_path" ]; then
    problems+=("disk-binary-missing:$disk_path")
  else
    disk_sha=$(sha256_full "$disk_path")
    disk_mtime=$(stat -Lc %Y "$disk_path" 2>/dev/null || echo 0)
  fi

  if [ -n "$run_sha" ] && [ -n "$disk_sha" ] && [ "$run_sha" != "$disk_sha" ]; then
    problems+=("sha-mismatch")
  fi
  if [ "$disk_mtime" -gt 0 ] && [ "$started" -gt 0 ] && [ "$started" -lt "$disk_mtime" ]; then
    problems+=("started-before-binary-mtime")
  fi
  if [ "$run_marker" -lt "$MIN_MARKER" ]; then
    problems+=("marker-$MARKER=$run_marker<$MIN_MARKER")
  fi

  if [ "${#problems[@]}" -eq 0 ]; then
    verdict=ok
  else
    verdict=FAIL
    fail=1
  fi

  run_sha16=""
  [ "$pid" != 0 ] && run_sha16=$(printf '%s' "$run_sha" | cut -c1-16)
  rows+=("$unit|$verdict|$pid|$run_sha16|$(printf '%s' "$disk_sha" | cut -c1-16)|$started|$disk_mtime|$run_marker|$deleted|$(IFS=,; echo "${problems[*]:-}")")
done

if [ "$JSON" -eq 1 ]; then
  printf '{"marker":"%s","min_marker":%s,"units":[' "$(json_escape "$MARKER")" "$MIN_MARKER"
  first=1
  for row in "${rows[@]}"; do
    IFS='|' read -r unit verdict pid run_sha disk_sha started mtime marker deleted problems < <(printf '%s\n' "$row")
    [ "$first" -eq 1 ] || printf ','
    first=0
    printf '{"unit":"%s","verdict":"%s","pid":%s,"running_sha256_16":"%s","disk_sha256_16":"%s","started_unix":"%s","disk_mtime_unix":"%s","marker_count":%s,"deleted_inode":"%s","problems":"%s"}' \
      "$(json_escape "$unit")" "$verdict" "${pid:-0}" "$run_sha" "$disk_sha" "${started:-}" "${mtime:-0}" "${marker:-0}" "$deleted" "$(json_escape "$problems")"
  done
  printf '],"fail":%s}\n' "$fail"
else
  printf '%-30s %-6s %-8s %-17s %-17s %-26s %-6s %s\n' \
    UNIT VERDICT PID RUNNING_SHA16 DISK_SHA16 STARTED MARKER PROBLEMS
  for row in "${rows[@]}"; do
    IFS='|' read -r unit verdict pid run_sha disk_sha started mtime marker deleted problems < <(printf '%s\n' "$row")
    printf '%-30s %-6s %-8s %-17s %-17s %-26s %-6s %s\n' \
      "$unit" "$verdict" "${pid:-0}" "$run_sha" "$disk_sha" "$(iso "${started:-0}")" "${marker:-0}" "${problems:-}"
    if [ "$deleted" = yes ]; then
      echo "  note: $unit runs a deleted inode; the on-disk file was replaced after start"
    fi
  done
  if [ "$fail" -eq 0 ]; then
    echo "runtime identity ok: ${#rows[@]} unit(s) run the on-disk binary and carry '$MARKER' x>=$MIN_MARKER"
  else
    echo "runtime identity FAILED: restart the flagged unit(s) after installing the binary" >&2
  fi
fi

exit "$fail"
