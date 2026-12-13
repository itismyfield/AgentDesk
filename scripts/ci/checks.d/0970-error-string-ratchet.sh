if run_check guards "Error string ratchet (#9101)"; then
"$PYTHON" scripts/check_error_string_ratchet.py
"$PYTHON" -m unittest tests.test_error_string_ratchet
fi
