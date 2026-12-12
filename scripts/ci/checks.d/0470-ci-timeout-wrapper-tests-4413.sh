if run_check guards "CI timeout wrapper tests (#4413)"; then
# self-test-inputs: scripts/ci-timeout.py tests/test_ci_timeout.py
"$PYTHON" -m unittest tests.test_ci_timeout
fi
