if run_check contracts "Unfiltered cargo test in main, nightly and Windows warm"; then
# self-test-inputs: @script-tests
"$PYTHON" -m unittest tests.test_cargo_test_filters
fi
