#!/usr/bin/env bash
set -euo pipefail
before=$1
after=$2
shift 2
if [ "${1:-}" = --reuse-before ]; then
    export ROUTER_SAMPLE_REUSE_BEFORE="$2"
    shift 2
fi
scope=src/services/discord/router
ledger=scripts/ci/test-removal-justifications.txt
harness=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d /tmp/router-sample.XXXXXXXX)
restore() {
    result=$?
    git restore --source=HEAD --worktree -- "$scope" "$ledger"
    rm -rf -- "$scratch"
    exit "$result"
}
trap restore EXIT
printf 'MEASUREMENT_HEAD\t%s\n' "$(git rev-parse HEAD)"
[ "$(git rev-parse HEAD^)" = "$after" ]
[ "$(git merge-base "$before" "$after")" = "$before" ]
for stage in "$@"; do
    case "$stage" in
        before) rev=$before ;;
        after) rev=$after ;;
        *) exit 2 ;;
    esac
    printf 'BUILD\t%s\t%s\n' "$stage" "$rev"
    git restore --source="$rev" --worktree -- "$scope" "$ledger"
    tar -xz -f "$harness/$stage.tar.gz"
    if [ "$stage" = before ] && [ -n "${ROUTER_SAMPLE_REUSE_BEFORE:-}" ]; then
        candidates=()
        for bin in "$ROUTER_SAMPLE_REUSE_BEFORE"/agentdesk-*; do
            if [ -x "$bin" ] && [ -f "$bin" ] && LC_ALL=C grep -aFq ROUTER_SAMPLE_HITS "$bin"; then
                candidates+=("$bin")
            fi
        done
        if [ "${#candidates[@]}" -eq 1 ]; then
            printf 'BUILD_REUSED\t%s\t%s\n' "$stage" "${candidates[0]}"
            cp "${candidates[0]}" "$scratch/router-before-baseline"
            python3 "$harness/measure.py" "$stage" "$scratch/router-before-baseline" "$harness/$stage-instrumentation.tsv"
            continue
        fi
    fi
    if ! cargo test -p agentdesk --lib --no-run --profile test --message-format=json-render-diagnostics > "$scratch/$stage.jsonl"; then
        python3 - "$scratch/$stage.jsonl" <<'PY'
import json
from pathlib import Path
import sys
for line in Path(sys.argv[1]).read_text().splitlines():
    try:
        row = json.loads(line)
    except json.JSONDecodeError:
        continue
    if row.get('reason') == 'compiler-message' and row['message']['level'] == 'error':
        print(row['message']['rendered'] or row['message']['message'])
PY
        exit 1
    fi
    printf 'BUILD_OK\t%s\t%s\n' "$stage" "$rev"
    python3 "$harness/measure.py" "$stage" "$scratch/$stage.jsonl" "$harness/$stage-instrumentation.tsv"
done
