if run_check guards "External toolchain draft/approval/smoke tests (#4555)"; then
# self-test-inputs: @script-tests
"$PYTHON" -m unittest tests.test_toolchain_update
fi
