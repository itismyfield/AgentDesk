if run_check contracts "High-risk recovery path-filter selection contract (#5232)"; then
# self-test-inputs: tests/test_high_risk_recovery_path_filter.py docs/ci/release-gates.md
"$PYTHON" -m unittest tests.test_high_risk_recovery_path_filter
fi
