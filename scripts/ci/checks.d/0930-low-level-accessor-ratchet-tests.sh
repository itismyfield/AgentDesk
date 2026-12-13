if run_check guards "Low-level accessor ratchet tests"; then
"$PYTHON" -m unittest tests.test_low_level_accessors
"$PYTHON" -m unittest tests.test_low_level_accessor_baseline
"$PYTHON" -m unittest tests.test_low_level_accessor_wiring
fi
