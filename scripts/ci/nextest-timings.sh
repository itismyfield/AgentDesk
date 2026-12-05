#!/usr/bin/env bash
# Print `--timings <junit.xml>` plan arguments from the newest CI Main run whose every nextest worker kept
# its JUnit report. On any gap it prints nothing and warns, so the plan splits by test count; the step never fails.
# Usage: nextest-timings.sh <work dir, emptied first>   (env: GITHUB_REPOSITORY, GH_TOKEN)
set -uo pipefail
shopt -s nullglob

work="$1"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
summary="${GITHUB_STEP_SUMMARY:-/dev/null}"
max_age_days=7 # Direct CI Main worker artifacts expire after 7 days.

fallback() {
  echo "::warning title=nextest timing fallback::$1; the plan splits by test count" >&2
  echo "nextest timing fallback: $1; the plan splits by test count" >>"$summary"
  exit 0
}

worker_count() {
  jq -er '.workers | select(type == "array" and length > 0 and map(.index) == [range(length)]) | length' "$1/plan.json"
}

rm -rf "$work"
mkdir -p "$work" || fallback "cannot create $work"
# Only main's own push and dispatch runs: a pull_request run of a changed ci-main.yml must not steer the plan.
runs="$(timeout 60 gh run list --repo "$GITHUB_REPOSITORY" --workflow ci-main.yml --branch main --limit 20 \
  --json databaseId,event,createdAt,status,conclusion --jq ".[] | select(.event == \"push\" or .event == \"workflow_dispatch\")
    | select((.createdAt | fromdateiso8601) > now - $max_age_days * 86400)
    | \"\\(.databaseId) \\(.status)/\\(.conclusion)\"")" ||
  fallback "cannot list CI Main runs"
run=""
reports_dir="$work"
while read -r candidate state; do
  [ -n "$candidate" ] || continue
  names="$(timeout 60 gh api "repos/$GITHUB_REPOSITORY/actions/runs/$candidate/artifacts?per_page=100" \
    --jq '.artifacts[] | select(.expired | not) | .name')" ||
    fallback "cannot list the artifacts of CI Main run $candidate"
  if ! grep -Fxq nextest-baseline <<<"$names" && [ "$state" = completed/success ] &&
    grep -Fxq nextest-reused <<<"$names"; then
    reports_dir="$work/reuse-$candidate"
    timeout 60 gh run download "$candidate" --repo "$GITHUB_REPOSITORY" --name nextest-reused --dir "$reports_dir" >&2 ||
      fallback "cannot download the reused timings of CI Main run $candidate"
    baseline="$reports_dir"
    run="$candidate"
    break
  fi
  grep -Fxq nextest-baseline <<<"$names" || continue
  grep -Eqx "nextest-worker-0-attempt-[0-9]+" <<<"$names" || continue
  # Use the producer's plan so a six-worker run can seed the first twelve-worker plan, while
  # an in-progress twelve-worker run with only its first six artifacts cannot.
  baseline="$work/baseline-$candidate"
  timeout 60 gh run download "$candidate" --repo "$GITHUB_REPOSITORY" --name nextest-baseline --dir "$baseline" >&2 ||
    fallback "cannot download the baseline of CI Main run $candidate"
  workers="$(worker_count "$baseline")" || fallback "invalid baseline worker list from CI Main run $candidate"
  for ((i = 0; i < workers; i++)); do
    grep -Eqx "nextest-worker-$i-attempt-[0-9]+" <<<"$names" || continue 2
  done
  run="$candidate"
  break
done <<<"$runs"
[ -n "$run" ] || fallback "no CI Main push or dispatch run of the last $max_age_days days kept all planned worker artifacts"
if [ "$reports_dir" = "$work" ]; then
  timeout 300 gh run download "$run" --repo "$GITHUB_REPOSITORY" --pattern 'nextest-worker-*' --dir "$work" >&2 ||
    fallback "cannot download the worker artifacts of CI Main run $run"
else
  workers="$(worker_count "$baseline")" || fallback "invalid reused baseline worker list from CI Main run $run"
fi

# Every attempt of a worker is passed on; the plan keeps each test's slowest observation.
reports=()
for ((i = 0; i < workers; i++)); do
  found=("$reports_dir/nextest-worker-$i-attempt-"*/junit.xml)
  [ "${#found[@]}" -gt 0 ] || fallback "CI Main run $run has no JUnit report for worker $i"
  reports+=("${found[@]}")
done
# The plan rejects an unreadable report and skips bad times silently, so each report is read here with the
# plan's own parser first and any bad time drops the whole set.
bad="$(python3 -I - "$here" "${reports[@]}" 2>&1 <<'PY'
import sys
sys.path.insert(0, sys.argv[1])
import nextest_ci
for path in sys.argv[2:]:
    try:
        timings, invalid = nextest_ci.load_timings([path])
    except nextest_ci.PlanError as exc:
        sys.exit(str(exc))
    if invalid:
        sys.exit(f"JUnit {path} has {invalid} testcases without a valid time")
    if not timings:
        sys.exit(f"JUnit {path} has no timed testcase")
PY
)" || fallback "unusable JUnit from CI Main run $run: ${bad//$'\n'/ }"

echo "nextest timings: ${#reports[@]} JUnit reports from CI Main run $run" | tee -a "$summary" >&2
for report in "${reports[@]}"; do
  printf -- '--timings\n%s\n' "$report"
done
