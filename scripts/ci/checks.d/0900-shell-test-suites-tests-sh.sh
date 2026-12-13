if run_check contracts3 "Shell test suites (tests/*.sh)"; then
# self-test-inputs: @script-tests .github/** .config/** skills/** src/cli/build_info.rs Cargo.toml defaults.json Makefile .gitignore .githooks/** policies/**
# #4255: these suites existed but NOTHING executed them — `tests/**` appears in
# ci-pr.yml only as a path filter that triggers the Rust jobs. Their assertions
# had therefore never run on CI, so a shell guard could regress (or ship broken)
# while every required check stayed green. Run them here, in the job that already
# owns script-level gates.
SHELL_TESTS_FAILED=0
required_shell_suites=(
  tests/test_cluster_deploy_peer_transfer_7242.sh
  tests/test_cluster_deploy_peer_host_paths_6162.sh
  tests/test_cluster_deploy_peer_verdict_5189.sh
  tests/test_deploy_codesign_keychain_7775.sh
  tests/test_deploy_e2e_readers_gate_6577.sh
  tests/test_deploy_migration_floor_fail_forward_6090.sh
  tests/test_deploy_o_writer_rollback_guard_6325.sh
  tests/test_deploy_retired_relay_watchdog_6597.sh
  tests/test_deploy_rollback_policies_6355.sh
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
for shell_test in tests/*.sh; do
  [ -f "$shell_test" ] || continue
  case "$shell_test" in
    tests/test_doc_path_refs.sh|tests/test_t5_post_terminal_user_boundary_5464.sh|tests/test_prompt_api_routes.sh) continue ;;
  esac
  echo "--- $shell_test"
  bash "$shell_test" || SHELL_TESTS_FAILED=1
done
if [ "$SHELL_TESTS_FAILED" -ne 0 ]; then
  echo "one or more tests/*.sh suites failed" >&2
  exit 1
fi
"$PYTHON" -m unittest tests.test_ci_check_0900_shell_test_suites_tests_sh
fi
