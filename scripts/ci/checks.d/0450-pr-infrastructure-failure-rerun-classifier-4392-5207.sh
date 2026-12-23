if run_check guards "PR infrastructure failure rerun classifier (#4392/#5207)"; then
# self-test-inputs: @script-tests .config/nextest.toml
# These self-tests also enforce the #5207 sibling-regex sync contract: the
# classifier's INFRA_TERMINATION_REGEX must stay byte-identical to
# log_has_infra_termination in scripts/main-ci-triage.sh, and drift fails here.
# tests/test_infra_failure_classifier_5207.sh (tests/*.sh loop below) carries
# the discriminating matrix and proves drift detection actually discriminates.
./scripts/ci/infra-failure-rerun.sh --self-test
"$PYTHON" -m unittest tests.test_known_flaky_retry
"$PYTHON" -m unittest tests.test_nextest_ci tests.test_nextest_ci_base_rerun tests.test_nextest_required tests.test_nextest_timings \
  tests.test_nextest_scope tests.test_pr_scope_core tests.test_pr_nextest tests.test_aggregate_pr_scope
"$PYTHON" -m unittest tests.test_rust_test_failure_history
bash scripts/main-ci-triage.sh --self-test

# Nightly notification contract (#6006).
"$PYTHON" -m unittest tests.test_nightly_ci_triage
# End nightly notification contract.
fi
