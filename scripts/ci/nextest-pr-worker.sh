#!/usr/bin/env bash
set -euo pipefail

worker="$1"
phase="${2:-full}"
nextest_dir="$RUNNER_TEMP/nextest"
result_dir="$RUNNER_TEMP/nextest-result"

start="$(date +%s)"
code=0
# Every archive the plan names; writes exit-code and one merged junit.xml.
env -u GH_TOKEN python3 scripts/ci/nextest_ci.py run-worker --plan "$nextest_dir/plan/plan.json" \
  --config "$nextest_dir/plan/worker-$worker.toml" --record "$result_dir" \
  --extract-to "$RUNNER_TEMP/nextest-extract" || code=$?
if [ "$code" = 100 ] && python3 scripts/ci/nextest_base_rerun.py "$worker"; then
  code=0
fi
end="$(date +%s)"
printf 'Nextest worker %s on %s (%s) took %ss\n' \
  "$worker" "${RUNNER_NAME:-local}" "${RUNNER_ENVIRONMENT:-local}" "$((end - start))"
if [ "$phase" = scope ]; then
  printf '%s %s\n' "$start" "$end" > "$result_dir/scope-time"
  audit_code=0
  python3 scripts/ci/nextest_ci.py audit-scope-worker --plan "$nextest_dir/plan/plan.json" \
    --worker "$worker" --record "$result_dir" || audit_code=$?
  if [ "$code" = 0 ]; then
    code="$audit_code"
  fi
fi
exit "$code"
