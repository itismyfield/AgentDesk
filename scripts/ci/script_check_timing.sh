# shellcheck shell=bash
# Per-check wall time for scripts/ci-script-checks.sh (#8895).
# Each check the run actually executes emits exactly one stdout row:
#   SCRIPT_CHECK_TIME<TAB><shard><TAB><ok|fail rc=N><TAB><seconds><TAB><title>
# Unselected, list-mode, and input-unchanged skips never start a timer.
# Summarize a saved CI log with: bash scripts/ci/script_check_timing.sh summarize < log

script_check_timing_shard=""
script_check_timing_title=""
script_check_timing_started=""

script_check_timing_now() {
  # Microseconds; EPOCHREALTIME may use a locale comma, SECONDS is the fallback.
  local now="${EPOCHREALTIME:-}"
  if [ -n "$now" ]; then
    now="${now/[.,]/}"
    printf '%s' "$((10#$now))"
  else
    printf '%s' "$((SECONDS * 1000000))"
  fi
}

script_check_timing_start() {
  script_check_timing_shard="$1"
  script_check_timing_title="$2"
  script_check_timing_started="$(script_check_timing_now)"
}

script_check_timing_skip() {
  script_check_timing_started=""
  printf 'skipped: %s (%s)\n' "$1" "$script_check_timing_title"
}

# Closes the open check once; later calls are no-ops until the next start.
script_check_timing_end() {
  [ -n "$script_check_timing_started" ] || return 0
  local elapsed result=ok
  elapsed=$(( $(script_check_timing_now) - script_check_timing_started ))
  [ "$elapsed" -ge 0 ] || elapsed=0
  [ "${1:-0}" -eq 0 ] || result="fail rc=$1"
  printf 'SCRIPT_CHECK_TIME\t%s\t%s\t%d.%03d\t%s\n' "$script_check_timing_shard" "$result" \
    "$((elapsed / 1000000))" "$((elapsed % 1000000 / 1000))" "$script_check_timing_title" || true
  script_check_timing_started=""
}

# Per-shard totals, then every check slowest first, from one or more CI logs.
script_check_timing_summarize() {
  awk -F '\t' '
    # gh run logs prefix "job<TAB>step<TAB>timestamp "; drop everything before the marker.
    { i = index($0, "SCRIPT_CHECK_TIME\t"); if (i > 1) $0 = substr($0, i) }
    $1 == "SCRIPT_CHECK_TIME" && NF >= 5 {
      total[$2] += $4; count[$2]++
      printf "check\t%s\t%s\t%s\t%s\n", $2, $4, $3, $5 | "sort -t \"\t\" -k3,3gr"
    }
    END {
      for (s in total) printf "shard\t%s\t%.3f\t%d checks\n", s, total[s], count[s]
    }
  '
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  if [ "${1:-}" != summarize ] || [ "$#" -ne 1 ]; then
    echo "Usage: $0 summarize < ci-log" >&2
    exit 2
  fi
  script_check_timing_summarize
fi
