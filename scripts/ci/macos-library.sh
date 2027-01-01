#!/usr/bin/env bash
set -euo pipefail

ids=()
while IFS= read -r id || [[ -n "$id" ]]; do
  [[ "$id" =~ ^[a-zA-Z0-9_:]+$ ]] || exit 1
  ids+=("$id")
done < scripts/ci/hosted_loaded_image_macos_ids.txt
(( ${#ids[@]} > 0 )) || exit 1
ids+=(utils::process_image::provenance::tests::mac_reads_the_start_of_another_users_process)

log="$RUNNER_TEMP/mac-lib.log"
if [[ "$1" == --exact ]]; then
  cargo test -p adk-runtime --lib -- --exact "${ids[@]}" --color never --test-threads=1 | tee "$log"
  printf '%s\n' "${ids[@]}" | LC_ALL=C sort > "$RUNNER_TEMP/expected"
  awk '$1=="test" && $3=="..." && $4=="ok" && NF==4 {print $2}' "$log" | LC_ALL=C sort > "$RUNNER_TEMP/observed"
  test -s "$RUNNER_TEMP/observed"
  diff -u "$RUNNER_TEMP/expected" "$RUNNER_TEMP/observed"
  cat "$RUNNER_TEMP/observed" >> "$GITHUB_STEP_SUMMARY"
  exit 0
fi

python3 scripts/ci/pg_test_classifier.py classify --json-out "$RUNNER_TEMP/pg-tests.json"
jq -r --arg crate "$1" '.pg_by_binary[$crate] | keys[]' "$RUNNER_TEMP/pg-tests.json" > "$RUNNER_TEMP/pg-tests"
if [[ "$1" == adk-runtime ]]; then
  printf '%s\n' "${ids[@]}" >> "$RUNNER_TEMP/pg-tests"
fi
excluded="$(PYTHONPATH=scripts/ci python3 -c '
import sys
from nextest_ci import default_filter
print(default_filter((sys.argv[1], name.strip()) for name in sys.stdin))
' "$1" < "$RUNNER_TEMP/pg-tests")"
SECONDS=0
rc=0
/usr/bin/time -l gtimeout --kill-after=15s 100m cargo nextest run -p "$1" --lib --profile ci \
  --no-tests warn --color never -E "not (${excluded:-none()})" 2>&1 | tee "$log" || rc=$?
peak="$(awk '/[0-9] +maximum resident set size$/ {print $1}' "$log" | tail -1)"
tests="$(sed -n 's/^ *Summary \[[^]]*\] //p' "$log" | tail -1)"
printf '%s: %ss, 최대 RSS(bytes): %s, 종료: %s, 시험: %s\n' "$1" "$SECONDS" "${peak:-미확인}" "$rc" "${tests:-미확인}" >> "$GITHUB_STEP_SUMMARY"
(( rc == 0 )) || exit "$rc"
[[ "$peak" =~ ^[1-9][0-9]*$ ]]
