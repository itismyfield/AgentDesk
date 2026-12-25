if run_check guards "CI Main wait and fallback contracts (#9807)"; then
"$PYTHON" -m unittest tests.test_ci_main_wait
fi
