if run_check guards "Writer namespace Windows exact-target runner fixtures (#5670)"; then
# self-test-inputs: @script-tests
"$PYTHON" -m unittest tests.test_writer_namespace_windows_targets
fi
