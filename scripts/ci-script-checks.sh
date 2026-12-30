#!/usr/bin/env bash
set -euo pipefail

report_failed_tests() {
  local failed
  failed=$(awk '
    { gsub(/\033\[[0-9;]*m/, "") }
    length(previous) == 70 && previous !~ /[^=]/ &&
    /^(FAIL|ERROR): [[:alnum:]_]+ \([[:alnum:]_]+(\.[[:alnum:]_]+)*\)( \(|$)/ {
      id = $3
      gsub(/[()]/, "", id)
      if ($2 ~ /^(setUp|tearDown)(Class|Module)$/) id = id "." $2
      if (id ~ /\./ && !seen[id]++) ids = ids (ids ? " " : "") id
    }
    { previous = $0 }
    END { if (ids) print "FAILED_TESTS: " ids }
  ' "$1") || return 0
  if [ -n "$failed" ]; then
    printf '%s\n' "$failed" || true
    if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
      printf '%s\n' "$failed" >> "$GITHUB_STEP_SUMMARY" || true
    fi
  fi
}

# Keep the unittest command lines intact for callers that extract their modules.
# The child keeps its original traps and stdout; wait for tee before reading the log.
cleanup_script_check_dir() {
  rm -f -- "$script_check_dir"/{stderr,per_check,inventory,ended} \
    "$script_check_dir"/w-*/{stdout,stderr,stdout.shown,stderr.shown,summary,failed}
  rmdir -- "$script_check_dir"/w-*/t "$script_check_dir"/w-* "$script_check_dir" 2>/dev/null || true
}
capture_script_check_stderr() {
  script_check_dir=$(mktemp -d "${TMPDIR:-/tmp}/sc.XXXXXX")
  trap cleanup_script_check_dir EXIT
  local -a stages
  if SCRIPT_CHECK_CAPTURE_PARENT=$$ SCRIPT_CHECK_CAPTURE_DIR="$script_check_dir" \
      "$BASH" "${BASH_SOURCE[0]}" "$@" 2>&1 >&3 3>&- | tee "$script_check_dir/stderr" >&2 3>&-; then
    return 0
  else
    stages=("${PIPESTATUS[@]}")
  fi
  if [ "${stages[0]}" -ne 0 ]; then
    [ -f "$script_check_dir/per_check" ] || report_failed_tests "$script_check_dir/stderr"
    return "${stages[0]}"
  fi
  return "${stages[1]}"
}

script_check_worker="" script_check_dir="${SCRIPT_CHECK_CAPTURE_DIR:-}"
if [[ $0 == script-check-worker && ${BASH_SOURCE[0]} != "$0" && ${SCRIPT_CHECK_WORKER_PARENT:-} == "$PPID" && $# == 3 ]]; then
  script_check_worker=$1 script_check_dir=$2 SCRIPT_CHECK_SHARDS=$3
elif [[ ${1:-} != --gate && ( ${SCRIPT_CHECK_CAPTURE_PARENT:-} != "$PPID" || -z "$script_check_dir" ) ]]; then
  capture_script_check_stderr "$@" 3>&1
  exit
fi
unset SCRIPT_CHECK_CAPTURE_PARENT SCRIPT_CHECK_CAPTURE_DIR SCRIPT_CHECK_WORKER_PARENT

PYTHON="${PYTHON:-python3}"

python_probe_error() {
  local invocation="$1"
  local expected="$2"
  local actual="$3"

  printf "ERROR: '%s' failed the Python interpreter identity check for the %s invocation.\n" \
    "$PYTHON" "$invocation" >&2
  printf "Expected exact stdout marker '%s'; received %q.\n" "$expected" "$actual" >&2
  echo "AgentDesk script checks require a real Python 3.11+ interpreter for stdin, file, and -m invocations." >&2
  echo "Set PYTHON=/path/to/python3.11+ or put python3.11+ first on PATH." >&2
}

require_python_probe_marker() {
  local invocation="$1"
  local expected="$2"
  local actual="$3"

  if [ "$actual" != "$expected" ]; then
    python_probe_error "$invocation" "$expected" "$actual"
    return 1
  fi
}

CURRENT_CHECK="" script_check_title=""
SCRIPT_CHECK_SHARD="${SCRIPT_CHECK_SHARD:-}"
script_check_skips="" script_check_self_tests="" script_check_inputs_loaded=""
_module_inventory_refreshed=""
if [ -z "$script_check_worker" ]; then
if ! command -v "$PYTHON" >/dev/null 2>&1; then
  echo "ERROR: AgentDesk script checks require Python 3.11+, but '$PYTHON' was not found." >&2
  echo "Set PYTHON=/path/to/python3.11+ or put python3.11+ first on PATH." >&2
  exit 1
fi

stdin_probe_marker="agentdesk-python-probe:stdin"
if ! stdin_probe_output="$("$PYTHON" - <<'PY'
import platform
import sys

if sys.version_info < (3, 11):
    print(
        "ERROR: AgentDesk script checks require Python 3.11+; "
        f"{sys.executable} is Python {platform.python_version()}.",
        file=sys.stderr,
    )
    print(
        "Set PYTHON=/path/to/python3.11+ or put python3.11+ first on PATH.",
        file=sys.stderr,
    )
    raise SystemExit(1)
print("agentdesk-python-probe:stdin")
PY
)"; then
  python_probe_error "stdin (-)" "$stdin_probe_marker" "<process exited non-zero>"
  exit 1
fi
require_python_probe_marker "stdin (-)" "$stdin_probe_marker" "$stdin_probe_output"

# The aggregate uses both file and `-m` Python entry points. Verify each shape
# emits a marker from executed Python code. This catches rc-only no-op stubs and
# wrappers that do not preserve every invocation shape; the protected workflow
# execution contract separately prevents injecting a more elaborate wrapper.
python_probe_dir=""
cleanup_python_probe() {
  if [ -n "$python_probe_dir" ]; then
    rm -rf -- "$python_probe_dir"
    python_probe_dir=""
  fi
}
trap cleanup_python_probe EXIT
python_probe_dir="$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-python-probe.XXXXXX")"
cat > "$python_probe_dir/agentdesk_python_probe.py" <<'PY'
import sys

if sys.version_info < (3, 11):
    raise SystemExit(1)
if len(sys.argv) != 2 or sys.argv[1] not in {"file", "module"}:
    raise SystemExit(1)
print(f"agentdesk-python-probe:{sys.argv[1]}")
PY

file_probe_marker="agentdesk-python-probe:file"
if ! file_probe_output="$("$PYTHON" "$python_probe_dir/agentdesk_python_probe.py" file)"; then
  python_probe_error "file" "$file_probe_marker" "<process exited non-zero>"
  exit 1
fi
require_python_probe_marker "file" "$file_probe_marker" "$file_probe_output"

module_probe_marker="agentdesk-python-probe:module"
if ! module_probe_output="$(
  cd "$python_probe_dir"
  "$PYTHON" -m agentdesk_python_probe module
)"; then
  python_probe_error "-m module" "$module_probe_marker" "<process exited non-zero>"
  exit 1
fi
require_python_probe_marker "-m module" "$module_probe_marker" "$module_probe_output"
cleanup_python_probe
trap - EXIT

if [[ $# == 1 && $1 == --gate ]]; then
  exec "$PYTHON" scripts/ci/script_check_gate.py
fi

# PR and main CI run one shard per job; an unset SCRIPT_CHECK_SHARD runs every check.
check_files=(scripts/ci/checks.d/*.sh)
SCRIPT_CHECK_SHARDS=""
if [ -f "${check_files[0]}" ]; then
  SCRIPT_CHECK_SHARDS=$(awk '
    BEGIN {
      for (i = 1; i < ARGC; i++) {
        file = ARGV[i]
        if ((getline header < file) != 1 || header !~ /^if run_check [a-z][a-z0-9]* "[^"$`\\\t]+"; then$/) {
          printf "ERROR: invalid script check registration in %s\n", file > "/dev/stderr"
          exit 1
        }
        split(header, parts, "\"")
        title = parts[2]
        if (title in owners) {
          printf "ERROR: duplicate script check title %s in %s and %s\n", title, owners[title], file > "/dev/stderr"
          exit 1
        }
        while ((getline line < file) == 1) {
          if (line ~ /^[[:blank:]]*if[[:blank:]]+run_check[[:blank:]]/) {
            printf "ERROR: multiple script check registrations in %s\n", file > "/dev/stderr"
            exit 1
          }
        }
        close(file)
        owners[title] = file
        split(parts[1], words, " ")
        shard = words[3]
        if (!seen[shard]++) print shard
      }
      exit
    }
  ' "${check_files[@]}")
fi
if [[ $# == 1 && $1 == --fast ]]; then
  check_files=(scripts/ci/checks.d/*.fast.sh)
  SCRIPT_CHECK_SHARD="" script_check_inputs_loaded=1
  unset SCRIPT_CHECK_SELF_TESTS_ONLY
elif [[ $# == 2 && $1 == --check && -n $2 ]]; then
  script_check_title="$2"
  SCRIPT_CHECK_SHARD=""
  unset SCRIPT_CHECK_LIST SCRIPT_CHECK_SELF_TESTS_ONLY
elif [ "$#" -gt 0 ]; then
  if [ "$#" -ne 2 ] || [ "$1" != --shard ] || [ -z "$2" ]; then
    echo "Usage: $0 [--gate | --fast | --check <title> | --shard <${SCRIPT_CHECK_SHARDS//$'\n'/|}>]" >&2
    exit 2
  fi
  SCRIPT_CHECK_SHARD="$2"
fi
else
  script_check_inputs_loaded=1
  [ ! -f "${script_check_dir%/*}/inventory" ] || _module_inventory_refreshed=1
fi
SCRIPT_CHECK_LIST="${SCRIPT_CHECK_LIST:-}"
script_check_self_tests_only="${SCRIPT_CHECK_SELF_TESTS_ONLY:-}"
unset SCRIPT_CHECK_SELF_TESTS_ONLY
load_script_check_inputs() {
  [ -z "$script_check_inputs_loaded" ] || return 0
  script_check_inputs_loaded=1
  if ! script_check_skips="$("$PYTHON" scripts/ci/script_check_inputs.py)"; then
    echo "::warning::Script check inputs unavailable; running every check"
    script_check_skips=""
  fi
  if [ -n "$script_check_self_tests_only" ]; then
    if [ "$script_check_self_tests_only" != 1 ]; then
      echo "ERROR: SCRIPT_CHECK_SELF_TESTS_ONLY must be 1 or unset" >&2
      exit 1
    fi
    if ! script_check_self_tests="$("$PYTHON" scripts/ci/script_check_inputs.py --list-self-tests)"; then
      echo "ERROR: self-test inventory unavailable" >&2
      exit 1
    fi
    if [ -z "$script_check_self_tests" ]; then
      echo "ERROR: no self-tests registered for the nightly run" >&2
      exit 1
    fi
  fi
}
script_check_selected=""
source scripts/ci/script_check_timing.sh
banner() {
  # Sharded and list runs accept only checks opened by run_check.
  if [ -n "$SCRIPT_CHECK_SHARD$SCRIPT_CHECK_LIST$script_check_self_tests_only$script_check_worker" ] && [ -z "$script_check_selected" ]; then
    CURRENT_CHECK="$1" script_check_active=""
    echo "ERROR: check '$1' has no shard; open it with run_check <shard> \"$1\"" >&2
    exit 1
  fi
  script_check_selected=""
  CURRENT_CHECK="$1"
  printf '=== %s ===\n' "$1"
}

script_check_contains() {
  [[ -n "$1" && "$1" != *$'\n'* && $'\n'$2$'\n' == *$'\n'"$1"$'\n'* ]]
}
is_script_check_shard() { script_check_contains "$1" "$SCRIPT_CHECK_SHARDS"; }

# Succeeds when this run owns the check; list mode prints "shard<TAB>title".
run_check() {
  if ! is_script_check_shard "$1"; then
    CURRENT_CHECK="$2" script_check_active=""
    echo "ERROR: check '$2' names unknown shard '$1' (known: ${SCRIPT_CHECK_SHARDS//$'\n'/ })" >&2
    exit 1
  fi
  script_check_timing_end 0
  script_check_active=""
  [ -z "$script_check_title" ] || [ "$script_check_title" = "$2" ] || return 1
  [ -z "$SCRIPT_CHECK_SHARD" ] || [ "$SCRIPT_CHECK_SHARD" = "$1" ] || return 1
  if [ -n "$SCRIPT_CHECK_LIST" ]; then
    printf '%s\t%s\n' "$1" "$2"
    return 1
  fi
  [ -n "$script_check_title" ] || load_script_check_inputs
  local title inputs skip=""
  while IFS=$'\t' read -r title inputs; do
    [ "$title" != "$2" ] || skip="=== $2 ==="$'\n'"skipped: 입력 변경 없음 ($inputs)"
  done <<< "$script_check_skips"
  if [ -n "$script_check_self_tests_only" ] && ! script_check_contains "$2" "$script_check_self_tests"; then
    skip="skipped: current-source check in self-test-only run ($2)"
  fi
  if [ -n "${script_check_select_fragment:-}" ]; then
    CURRENT_CHECK="$2" selected_shard="$1" selected_skip="$skip"
    return 1
  fi
  if [ -n "$skip" ]; then
    printf '%s\n' "$skip"
    return 1
  fi
  script_check_selected=1
  script_check_active=1
  banner "$2"
  script_check_timing_start "$1" "$2"
}

# DEBUG trap for sharded and list runs: an unregistered top-level command fails every run
# except the shard owning the block just before it, so required Script checks goes red.
script_check_active=""
script_check_last_command=""
script_check_guard() {
  local registration='^run_check [a-z][a-z0-9]* "[^"$`\\]*"$' previous="$script_check_last_command"
  script_check_last_command="$BASH_COMMAND"
  local caller="${FUNCNAME[1]:-main}"
  # Inside the ERR/EXIT trap, BASH_COMMAND still names the command that was
  # interrupted, which this guard already admitted on its previous event.
  if [ -n "$script_check_active" ] || [[ $caller != main && $caller != source ]] ||
     [[ "$BASH_COMMAND" =~ $registration ]] || [ "$BASH_COMMAND" = "$previous" ] ||
     [[ "$BASH_COMMAND" == run_registered_checks || "$BASH_COMMAND" == 'source "$check_file"' ]]; then
    return 0
  fi
  echo "ERROR: '$BASH_COMMAND' runs outside a run_check block; open it with run_check <shard> \"<title>\"" >&2
  CURRENT_CHECK="unregistered command" script_check_active=""
  # A subshell cannot fail the run through its own exit status alone.
  [ "$BASH_SUBSHELL" -eq 0 ] || kill -s TERM "$$"
  exit 1
}

report_script_check_failure() {
  local status="$1"
  if [ "$BASH_SUBSHELL" -eq 0 ]; then
    script_check_timing_end "$status"
    if [[ -n "$script_check_worker" && -n "$_module_inventory_refreshed" ]]; then
      : > "${script_check_dir%/*}/inventory"
    fi
  fi
  # The parent reports failed pipelines/subshells once. Expected negatives in
  # conditionals and || lists keep Bash's normal ERR/errexit suppression.
  if [ "$status" -eq 0 ] || [ "$BASH_SUBSHELL" -ne 0 ]; then
    return "$status"
  fi
  trap - ERR EXIT
  local check="${CURRENT_CHECK:-unknown}" message title summary
  if [[ -n "$script_check_worker" && -n "$script_check_active" ]]; then
    printf '%s\n' "$check" > "$script_check_dir/failed"
  fi
  # GitHub workflow command data escapes %, CR, LF; properties also escape : ,.
  message="${check//%/%25}"
  message="${message//$'\r'/%0D}"
  message="${message//$'\n'/%0A}"
  title="${message//:/%3A}"
  title="${title//,/%2C}"
  printf '::error title=%s::FAIL: %s\n' "$title" "$message" || true
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    summary="${check//$'\r'/ }"
    summary="${summary//$'\n'/ }"
    printf 'FAIL: %s\n' "$summary" >> "$GITHUB_STEP_SUMMARY" || true
  fi
  exit "$status"
}

# ERR covers commands; EXIT also covers function failures and explicit exits.
# Install after Python preflight so its temporary-directory cleanup stays intact.
trap 'report_script_check_failure "$?"' ERR EXIT

if [ -n "$SCRIPT_CHECK_SHARD" ] && ! is_script_check_shard "$SCRIPT_CHECK_SHARD"; then
  echo "ERROR: SCRIPT_CHECK_SHARD='$SCRIPT_CHECK_SHARD' is not one of: ${SCRIPT_CHECK_SHARDS//$'\n'/ }" >&2
  exit 1
fi
if [ -n "$SCRIPT_CHECK_SHARD$SCRIPT_CHECK_LIST$script_check_self_tests_only$script_check_worker" ]; then
  # -T carries the guard into subshells and command substitutions.
  set -T
  trap script_check_guard DEBUG
fi

script_check_groups_busy() {
  local group
  for group in $1; do
    [[ "$2" != *" $group "* ]] || return 0
  done
  return 1
}

start_check_worker() {
  local dir="$script_check_dir/w-$1" summary="" stream
  mkdir -p "$dir/t"
  for stream in stdout stderr stdout.shown stderr.shown; do : > "$dir/$stream"; done
  [ -z "${GITHUB_STEP_SUMMARY:-}" ] || summary="$dir/summary"
  set -m
  (
    rc=0
    SCRIPT_CHECK_WORKER_PARENT="$("$BASH" -c 'echo "$PPID"')" TMPDIR="$dir/t" \
      GITHUB_STEP_SUMMARY="$summary" SCRIPT_CHECK_SHARD="$SCRIPT_CHECK_SHARD" "$BASH" \
      -c 'source "$1" "$2" "$3" "$4"' script-check-worker "${BASH_SOURCE[0]}" \
      "${check_queue[$1]}" "$dir" "${check_shards[$1]}" \
      </dev/null >"$dir/stdout" 2>"$dir/stderr" 9>&- || rc=$?
    printf '%s\n' "$1" >&9
    exit "$rc"
  ) 8<&- &
  check_pids[$1]=$!
  set +m
}

stop_check_workers() {
  local pid
  trap - ERR EXIT INT TERM
  for pid in $(jobs -pr); do kill -s TERM -- "-$pid" 2>/dev/null || true; done
  exit "$1"
}

follow_check_worker() {
  local dir="$script_check_dir/w-$1"
  [ "${#follow_tees[@]}" -eq 0 ] || return 0
  set -m
  tail -n +1 -f "$dir/stdout" 8<&- | tee "$dir/stdout.shown" 8<&- &
  follow_tees+=("$!") follow_tails+=("$(jobs -p %%)")
  tail -n +1 -f "$dir/stderr" 8<&- | tee "$dir/stderr.shown" >&2 8<&- &
  follow_tees+=("$!") follow_tails+=("$(jobs -p %%)")
  set +m
}

finish_check_worker() {
  local dir="$script_check_dir/w-$1" rc="${check_statuses[$1]}" failed
  if [ "${#follow_tees[@]}" -gt 0 ]; then
    kill -s KILL "${follow_tails[@]}" 2>/dev/null || true
    wait "${follow_tees[@]}" 2>/dev/null || true
    follow_tees=() follow_tails=()
  fi
  tail -c "+$(($(wc -c < "$dir/stdout.shown") + 1))" "$dir/stdout"
  tail -c "+$(($(wc -c < "$dir/stderr.shown") + 1))" "$dir/stderr" >&2
  [ ! -s "$dir/summary" ] || cat "$dir/summary" >> "$GITHUB_STEP_SUMMARY" || true
  if [ "$rc" -ne 0 ]; then
    [ "$first_rc" -ne 0 ] || first_rc=$rc
    if [ -f "$dir/failed" ] && IFS= read -r failed < "$dir/failed"; then
      report_failed_tests "$dir/stderr"
      failures+="${failures:+ | }$failed"
    else
      echo "ERROR: ${check_queue[$1]} ended with status $rc before reporting a result" >&2
      check_stop=1
    fi
  fi
}

run_check_queue() {
  local total=${#check_queue[@]} jobs="${SCRIPT_CHECK_JOBS:-4}" head=0 running=0 idx busy ended_rc
  local -a check_pids=() check_statuses=() follow_tees=() follow_tails=()
  if [[ ! "$jobs" =~ ^[1-9][0-9]*$ ]]; then
    CURRENT_CHECK="check queue"
    echo "ERROR: invalid SCRIPT_CHECK_JOBS '$jobs' (expected positive integer)" >&2
    exit 1
  fi
  : > "$script_check_dir/per_check"
  mkfifo "$script_check_dir/ended"
  exec 9<>"$script_check_dir/ended"
  exec 8<"$script_check_dir/ended" 9>&-
  if [ "$total" -gt 1 ] && [ "$jobs" -gt 1 ]; then
    export SCRIPT_CHECK_INNER_JOBS="${SCRIPT_CHECK_INNER_JOBS:-2}"
    ! command -v rustup >/dev/null 2>&1 || rustc --version >/dev/null 2>&1 || true
  fi
  trap 'stop_check_workers 130' INT
  trap 'stop_check_workers 143' TERM
  while :; do
    busy=" "
    for ((idx = head; idx < total; idx++)); do
      if [ -n "${check_skips[$idx]}${check_statuses[$idx]:-}" ]; then continue; fi
      if [ -z "${check_pids[$idx]:-}" ]; then
        if [ -n "$check_stop" ] || [ "$running" -ge "$jobs" ]; then break; fi
        if ! script_check_groups_busy "${check_groups[$idx]}" "$busy"; then
          start_check_worker "$idx" 9>"$script_check_dir/ended"
          running=$((running + 1))
        fi
      fi
      busy+="${check_groups[$idx]} "
    done
    while [ "$head" -lt "$total" ]; do
      if [ -n "${check_statuses[$head]:-}" ]; then
        finish_check_worker "$head"
      elif [ -n "${check_pids[$head]:-}" ]; then
        follow_check_worker "$head"
        break
      elif [ -z "$check_stop" ]; then
        [ -n "${check_skips[$head]}" ] || break
        printf '%s\n' "${check_skips[$head]}"
      fi
      head=$((head + 1))
    done
    [ "$head" -lt "$total" ] || break
    [ "$running" -gt 0 ] || continue
    read -r idx <&8 || idx=$head
    if wait "${check_pids[$idx]}"; then ended_rc=0; else ended_rc=$?; fi
    check_statuses[$idx]=$ended_rc running=$((running - 1))
    if [ "$ended_rc" -ne 0 ] && [ "$idx" -ne "$head" ]; then
      echo "FAILED while an earlier check still runs:" >&2
      grep -hav -e '^::' -e '^SCRIPT_CHECK_TIME' "$script_check_dir/w-$idx/stdout" "$script_check_dir/w-$idx/stderr" >&2 || true
    fi
  done
  exec 8<&-
  trap - INT TERM
}

run_registered_checks() {
  local check_file first_rc=0 failures="" selected_shard="" selected_skip="" script_check_select_fragment="" check_stop=""
  local serial_group='# serial-group: ([a-z][a-z -]*)'
  local -a check_queue=() check_shards=() check_groups=() check_skips=()
  [ -z "$script_check_worker" ] || check_files=("$script_check_worker")
  if [ ! -f "${check_files[0]}" ]; then
    echo "ERROR: no checks registered under scripts/ci/checks.d" >&2
    exit 1
  fi
  if [[ -z "$script_check_worker" && -z "$SCRIPT_CHECK_LIST" ]]; then
    script_check_select_fragment=1
    set -T
    trap script_check_guard DEBUG
  fi
  for check_file in "${check_files[@]}"; do
    selected_shard="" selected_skip=""
    # shellcheck source=/dev/null
    source "$check_file"
    if [ -n "$script_check_worker" ]; then exit 0; fi
    if [ -n "$selected_shard" ]; then
      check_queue+=("$check_file") check_shards+=("$selected_shard") check_skips+=("$selected_skip")
      if [[ "$(<"$check_file")" =~ $serial_group ]]; then
        check_groups+=("${BASH_REMATCH[1]}")
      else
        check_groups+=("")
      fi
    fi
  done
  if [[ -n "$script_check_title" && "$CURRENT_CHECK" != "$script_check_title" ]]; then
    echo "ERROR: unknown check '$script_check_title'" >&2
    exit 1
  fi
  if [ "${#check_queue[@]}" -gt 0 ]; then
    trap - DEBUG
    run_check_queue
    trap script_check_guard DEBUG
  fi
  if [ "$first_rc" -ne 0 ]; then
    if [ -n "$failures" ]; then
      printf 'FAILED_CHECKS: %s\n' "$failures"
      if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
        printf 'FAILED_CHECKS: %s\n' "$failures" >> "$GITHUB_STEP_SUMMARY" || true
      fi
    fi
    trap - ERR EXIT
    exit "$first_rc"
  fi
}
run_registered_checks
