if run_check guards "Const bool switch ratchet"; then
"$PYTHON" scripts/check_const_bool_switch_ratchet.py
"$PYTHON" -m unittest tests.test_const_bool_switch_ratchet
fi
