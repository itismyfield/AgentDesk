if run_check guards "Discord log field-key drift guard (#4218)"; then
"$PYTHON" scripts/check_log_key_drift.py
"$PYTHON" -m unittest tests.test_log_key_drift
fi
