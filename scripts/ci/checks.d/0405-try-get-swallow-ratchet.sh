if run_check guards "try_get swallow ratchet (#9104)"; then
"$PYTHON" scripts/check_try_get_swallow_ratchet.py
"$PYTHON" -m unittest tests.test_try_get_swallow_ratchet
fi
