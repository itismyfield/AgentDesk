if run_check guards "Environment bool single parser"; then
"$PYTHON" scripts/check_env_flag.py
"$PYTHON" -m unittest tests.test_check_env_flag
fi
