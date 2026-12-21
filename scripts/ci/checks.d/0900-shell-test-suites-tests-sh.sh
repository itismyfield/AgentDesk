if run_check contracts3 "Shell test suites (tests/*.sh)"; then
# self-test-inputs: @script-tests .github/** .config/** skills/** src/cli/build_info.rs Cargo.toml defaults.json Makefile .gitignore .githooks/**
# #4255: these suites existed but NOTHING executed them — `tests/**` appears in
# ci-pr.yml only as a path filter that triggers the Rust jobs. Their assertions
# had therefore never run on CI, so a shell guard could regress (or ship broken)
# while every required check stayed green. Run them here, in the job that already
# owns script-level gates.
SHELL_TESTS_FAILED=0
shell_test_jobs="${SHELL_TEST_JOBS:-${SCRIPT_CHECK_INNER_JOBS:-4}}"
if [[ ! "$shell_test_jobs" =~ ^[1-9][0-9]*$ ]]; then
  echo "ERROR: invalid shell test concurrency '$shell_test_jobs' (expected positive integer)" >&2
  exit 1
fi
required_shell_suites=(
  tests/test_cluster_deploy_peer_transfer_7242.sh
  tests/test_cluster_deploy_peer_host_paths_6162.sh
  tests/test_cluster_deploy_peer_verdict_5189.sh
  tests/test_deploy_codesign_keychain_7775.sh
  tests/test_deploy_e2e_readers_gate_6577.sh
  tests/test_deploy_migration_floor_fail_forward_6090.sh
  tests/test_deploy_o_writer_rollback_guard_6325.sh
  tests/test_deploy_retired_relay_watchdog_6597.sh
  tests/test_deploy_smoke_scope.sh
  tests/test_deploy_smoke_runner_profile.sh
  tests/test_deploy_smoke_warn_scope_4511.sh
  tests/test_deploy_smoke_wedge_coverage_5244.sh
  tests/test_deploy_smoke_turn_scenarios_6561.sh
  tests/test_deploy_verdict_health_axis_6092.sh
  tests/test_required_check_mirror.sh
)
for required_suite in "${required_shell_suites[@]}"; do
  [ -f "$required_suite" ] || { echo "✗ required shell suite missing: $required_suite" >&2; SHELL_TESTS_FAILED=1; }
done
shell_test_dir="$(mktemp -d)"
mkfifo "$shell_test_dir/done"
exec 9<>"$shell_test_dir/done"
shell_test_running=0
shell_test_idx=0
reap_shell_test() {
  local idx=""
  IFS= read -r idx <&9
  shell_test_running=$((shell_test_running - 1))
  echo "--- $(cat "$shell_test_dir/$idx.name")"
  cat "$shell_test_dir/$idx.log"
  [ "$(cat "$shell_test_dir/$idx.rc")" -eq 0 ] || SHELL_TESTS_FAILED=1
}
for shell_test in tests/*.sh; do
  [ -f "$shell_test" ] || continue
  case "$shell_test" in
    tests/test_doc_path_refs.sh|tests/test_prompt_api_routes.sh) continue ;;
  esac
  while [ "$shell_test_running" -ge "$shell_test_jobs" ]; do reap_shell_test; done
  shell_test_idx=$((shell_test_idx + 1))
  printf '%s' "$shell_test" > "$shell_test_dir/$shell_test_idx.name"
  (
    rc=0
    bash "$shell_test" >"$shell_test_dir/$shell_test_idx.log" 2>&1 9>&- || rc=$?
    printf '%s' "$rc" > "$shell_test_dir/$shell_test_idx.rc"
    printf '%s\n' "$shell_test_idx" >&9
  ) &
  shell_test_running=$((shell_test_running + 1))
done
while [ "$shell_test_running" -gt 0 ]; do reap_shell_test; done
exec 9>&-
wait
rm -rf "$shell_test_dir"
if [ "$SHELL_TESTS_FAILED" -ne 0 ]; then
  echo "one or more tests/*.sh suites failed" >&2
  exit 1
fi
"$PYTHON" -m unittest tests.test_ci_check_0900_shell_test_suites_tests_sh
fi
