if run_check guards "Test wait cap source check"; then
"$PYTHON" -m unittest tests.test_rust_test_wait_caps
fi
