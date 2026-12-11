if run_check guards "CI timeout wrapper tests (#4413)"; then
"$PYTHON" -m unittest tests.test_ci_timeout
fi
