if run_check guards "Comment-only change checker self-tests"; then
# self-test-inputs: @script-tests src/services/discord/tui_prompt_relay/tests/scenario_census_e2e.rs .github/PULL_REQUEST_TEMPLATE.md
# scripts/check_comment_only_change.py decides whether a diff may skip human
# review, so a false "comment-only" verdict ships unread code. These tests are
# what stops that. ci-pr.yml's changes job also runs it, through
# scripts/ci/comment_only_gate.py, to skip the heavy test jobs.
"$PYTHON" -m unittest tests.test_comment_only_change
"$PYTHON" -m unittest tests.test_comment_only_ci_gate tests.test_ci_metadata_rust_gate tests.test_rust_include_reads tests.test_rust_runtime_reads
fi
