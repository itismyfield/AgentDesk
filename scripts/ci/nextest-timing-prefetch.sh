#!/usr/bin/env bash
set -euo pipefail
set +m

_nextest_run() {
  exec python3 -I - "$@" <<'PY'
import errno, os, subprocess, sys, time
from pathlib import Path

phase, *command = sys.argv[1:]
os.setsid()
started = time.monotonic()
context = {key.lower(): os.environ.get(key, "unobserved") for key in (
    "GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT", "GITHUB_SHA", "RUNNER_NAME", "RUNNER_ENVIRONMENT")}
print(f"nextest phase={phase} start_epoch={time.time():.3f} {context}", file=sys.stderr, flush=True)
try:
    status = subprocess.run(command).returncode
except OSError as exc:
    print(str(exc), file=sys.stderr)
    status = 127 if exc.errno == errno.ENOENT else 126
status = 128 - status if status < 0 else status
out = Path(os.environ["RUNNER_TEMP"]) / "nextest"
paths = {
    "archive-list": [*out.glob("lib-tests*.tar.zst"), out / "universe.json"],
    "source-compare": [out / "compare.json"],
    "timing-fetch": [Path(command[-1]) / "timings.json"],
    "plan": [out / "plan/plan.json"],
}.get(phase, [])
sizes = {}
for path in paths:
    try:
        sizes[path.name] = path.stat().st_size
    except OSError:
        pass
print(f"nextest phase={phase} end_epoch={time.time():.3f} elapsed_s={time.monotonic() - started:.3f} "
      f"exit={status} bytes={sizes}", file=sys.stderr, flush=True)
sys.exit(status)
PY
}

_nextest_stop() {
  if [[ -n "${1:-}${2:-}" ]]; then
    python3 -I - "$@" <<'PY'
import os, signal, subprocess, sys

sessions = {int(pid) for pid in sys.argv[1:] if pid}
parent = os.getppid()
stopped = set()
while True:
    new = set()
    for row in subprocess.check_output(["ps", "-axo", "pid=,ppid="], text=True).splitlines():
        pid, ppid = map(int, row.split())
        if pid in stopped:
            continue
        try:
            if os.getsid(pid) in sessions or (pid in sessions and ppid == parent):
                os.kill(pid, signal.SIGSTOP)
                new.add(pid)
        except (ProcessLookupError, PermissionError):
            pass
    if not new:
        break
    stopped.update(new)
for pid in stopped:
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
PY
  fi
  local pid
  for pid in "$@"; do
    [[ -z "$pid" ]] || wait "$pid" 2>/dev/null || true
  done
}

_nextest_exit() {
  local status="$1"
  trap '' INT TERM
  trap - EXIT
  [[ "$_nextest_signal" == 0 ]] || status="$_nextest_signal"
  _nextest_stop "$_nextest_fetch_pid" "$_nextest_phase_pid" || true
  [[ -z "$_nextest_work" ]] || rm -rf -- "$_nextest_work" || true
  exit "$status"
}

_nextest_defer_signals() {
  trap '_nextest_signal=130' INT
  trap '_nextest_signal=143' TERM
}

_nextest_resume_signals() {
  trap 'exit 130' INT
  trap 'exit 143' TERM
  [[ "$_nextest_signal" == 0 ]] || exit "$_nextest_signal"
}

nextest_phase() {
  local status=0
  _nextest_defer_signals
  _nextest_run "$@" &
  _nextest_phase_pid=$!
  _nextest_resume_signals
  wait "$_nextest_phase_pid" || status=$?
  ((status == 0)) || _nextest_stop "$_nextest_phase_pid" || true
  _nextest_phase_pid=
  return "$status"
}

_nextest_fallback() {
  printf '::warning title=nextest timing fallback::%s; the plan splits by test count\n' "$1" >&2
  printf 'nextest timing fallback: %s; the plan splits by test count\n' "$1" >>"${GITHUB_STEP_SUMMARY:-/dev/null}"
}

nextest_timing_join() {
  timings=()
  [[ -n "$_nextest_fetch_pid" ]] || return 0
  local status=0 started=$SECONDS table="$_nextest_work/work/timings.json"
  printf 'nextest phase=timing-join start\n' >&2
  wait "$_nextest_fetch_pid" || status=$?
  printf 'nextest phase=timing-join elapsed_s=%s exit=%s\n' "$((SECONDS - started))" "$status" >&2
  if ((status)); then
    _nextest_stop "$_nextest_fetch_pid" || true
    _nextest_fetch_pid=
    _nextest_fallback "history collector failed (exit $status)"
    return 0
  fi
  _nextest_fetch_pid=
  [[ -s "$_nextest_work/args" ]] || return 0
  if cmp -s "$_nextest_work/args" <(printf -- '--timing-table\n%s\n' "$table") &&
     python3 -I -c 'import runpy, sys; runpy.run_path("scripts/ci/nextest_ci.py")["load_timing_table"](sys.argv[1])' "$table" >/dev/null 2>&1; then
    mapfile -t timings < "$_nextest_work/args"
    printf 'nextest timing arguments accepted=%s\n' "${#timings[@]}" >&2
  else
    _nextest_fallback "invalid timing arguments or table"
  fi
}

_nextest_signal=0
_nextest_work=
_nextest_fetch_pid=
_nextest_phase_pid=
_nextest_defer_signals
trap '_nextest_exit "$?"' EXIT
if _nextest_work=$(mktemp -d "$1/nextest-prefetch.XXXXXXXX"); then
  _nextest_run timing-fetch bash scripts/ci/nextest-timings.sh "$_nextest_work/work" >"$_nextest_work/args" &
  _nextest_fetch_pid=$!
else
  _nextest_fallback "cannot create isolated timing directory"
fi
_nextest_resume_signals
