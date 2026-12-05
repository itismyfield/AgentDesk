#!/usr/bin/env bash
# Native macOS/Windows lib tests through the PR worker path on one worker: archive, list, source
# compare, selection, plan, verify-archive, run with exit-code/JUnit record, audit and summary.
# Usage: nextest-native.sh <platform> <scope> pg-classifier [prepare|run|all]
set -euo pipefail

platform="$1" scope="$2" selection="$3" phase="${4:-all}"
case "$phase" in
  prepare|run|all) ;;
  *) echo "ERROR unknown phase $phase" >&2; exit 2 ;;
esac
[ "$selection" = pg-classifier ] || { echo "ERROR unknown selection $selection" >&2; exit 2; }
dir="$RUNNER_TEMP/nextest"
archive="$dir/lib-tests.tar.zst"
record="$dir/results/worker-0"
# The checked-out commit, which a dispatch on another ref sets apart from GITHUB_SHA.
sha="$(git rev-parse HEAD)"
ci() { python3 scripts/ci/nextest_ci.py "$@"; }
# nextest extracts only into a directory that already exists.
mkdir -p "$dir/extract"

if [ "$phase" != run ]; then
  ci archive --output "$dir" --workspace-remap "$GITHUB_WORKSPACE"
  archives=()
  while IFS= read -r arg; do archives+=("$arg"); done <"$dir/archive-args"
  python3 scripts/ci/rust_test_sources.py compare --platform "$platform" --list "$dir/universe.json" \
    --json-out "$dir/compare.json"
  python3 scripts/ci/pg_test_classifier.py classify --list "$dir/universe.json" --json-out "$dir/selection.json"
  ci plan --universe "$dir/universe.json" --only "$dir/selection.json" "${archives[@]}" \
    --workers 1 --sha "$sha" --scope "$scope" --rust-version 1.94.1 \
    --nextest-version "$(cargo nextest --version | awk 'NR==1 {print $2}')" \
    --target "$(rustc -vV | sed -n 's/^host: //p')" --output "$dir/plan"
fi
# Verify again at the run boundary so changed or absent preparation cannot execute tests.
ci verify-archive --plan "$dir/plan/plan.json" --worker 0 --archive "$archive" \
  --config "$dir/plan/worker-0.toml" --sha "$sha" --record "$record"
if [ "$phase" = prepare ]; then
  exit 0
fi

env -u AGENTDESK_ROOT_DIR python3 scripts/ci/nextest_ci.py run-worker --plan "$dir/plan/plan.json" \
  --config "$dir/plan/worker-0.toml" --record "$record" --extract-to "$dir/extract" || true

# The audit, not the run's exit code, decides: every planned test must have run and passed.
status=0
ci audit --plan "$dir/plan/plan.json" --results "$dir/results" --json-out "$dir/verdict.json" \
  --summary-out "$dir/summary.md" || status=$?
cat "$dir/summary.md" >>"${GITHUB_STEP_SUMMARY:-/dev/null}"
exit "$status"
