#!/usr/bin/env bash
set -euo pipefail

export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
target="${CARGO_TARGET_DIR:-target}"
scratch=$(mktemp -d "$RUNNER_TEMP/fake-e2e-build.XXXXXXXX")
bin_target="$scratch/target"
monitor() {
  RUNNER_TEMP="$scratch" RUNNER_MEMORY_INTERVAL_SECONDS=1 RUNNER_MEMORY_EXPORT_MINUTES='' bash "${BASH_SOURCE[0]%/*}/runner-memory.sh" "$@"
}
trap 'if [[ -f "$scratch/runner-memory/metadata.json" && ! -f "$scratch/runner-memory/stop" ]]; then monitor finish || :; fi; rm -r -- "$scratch"' EXIT
mkdir -p -- "$target" "$bin_target"
cp -a --reflink=auto -- "$target/." "$bin_target/"
sampling=0
if monitor start && monitor begin parallel; then sampling=1; fi
if [[ ${RUSTC_WRAPPER:-} == sccache ]] && ! sccache --start-server; then
  echo "::warning title=sccache unavailable::server startup failed; building without cache"
  export RUSTC_WRAPPER="" SCCACHE_GHA_ENABLED=""
  printf "RUSTC_WRAPPER=\nSCCACHE_GHA_ENABLED=\n" >> "$GITHUB_ENV"
fi
CARGO_TARGET_DIR="$target" cargo test -p agentdesk --test e2e --no-run &
test_pid=$!
CARGO_TARGET_DIR="$bin_target" cargo build -p agentdesk --bin agentdesk --features fake-e2e &
bin_pid=$!
test_rc=0 bin_rc=0
wait "$test_pid" || test_rc=$?
wait "$bin_pid" || bin_rc=$?
printf 'fake_e2e_builds test_exit=%s bin_exit=%s\n' "$test_rc" "$bin_rc"
if ! { (( sampling )) && monitor end && monitor finish &&
    jq -er '.phases.parallel.max as $m | ($m.cgroup_current_bytes // $m.rss_sum_bytes // error("no peak")) as $peak |
      "fake_e2e_parallel_peak sampled_cgroup_bytes=\($m.cgroup_current_bytes) sampled_rss_bytes=\($m.rss_sum_bytes) limit_bytes=14000000000 over_limit=\($peak > 14000000000)"' "$scratch/runner-memory/summary.json"; }; then
  echo '::warning::fake_e2e_parallel_peak unavailable limit_bytes=14000000000 over_limit=unknown'
fi
(( test_rc == 0 )) || exit "$test_rc"
(( bin_rc == 0 )) || exit "$bin_rc"
mapfile -t tests < <(find "$target/debug/deps" -maxdepth 1 -type f -executable -name 'e2e-*')
[[ ${#tests[@]} == 1 ]]
out="$RUNNER_TEMP/fake-e2e-bin"
install -Dm700 "${tests[0]}" "$out/e2e"
install -m700 "$bin_target/debug/agentdesk" "$out/agentdesk"
