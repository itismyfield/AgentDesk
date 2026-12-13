if run_check contracts "Script checks input selection contract"; then
# self-test-inputs: scripts/ci/script_check_inputs.py tests/test_script_check_inputs.py tests/test_high_risk_recovery_path_filter.py tests/fixtures/dashboard-api/** src/server/dashboard_contract_tests.rs
"$PYTHON" -m unittest tests.test_script_check_inputs
fi
