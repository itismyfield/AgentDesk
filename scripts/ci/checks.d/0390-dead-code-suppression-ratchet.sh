if run_check guards "Dead-code suppression ratchet"; then
"$PYTHON" scripts/check_dead_code_allow_ratchet.py
"$PYTHON" -m unittest tests.test_dead_code_allow_ratchet
fi
