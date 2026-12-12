if run_check guards "Operator routine scripts must stay out of git (docs/source-of-truth.md)"; then
"$PYTHON" scripts/check_operator_private_paths.py
"$PYTHON" -m unittest tests.test_operator_private_paths
fi
