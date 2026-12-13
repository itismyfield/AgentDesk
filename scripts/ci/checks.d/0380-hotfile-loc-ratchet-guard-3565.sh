if run_check guards "Hotfile LOC ratchet guard (#3565)"; then
"$PYTHON" scripts/check_hotfile_ratchet.py
"$PYTHON" -m unittest scripts.test_ratchet_admission
"$PYTHON" -m unittest scripts.test_pr_cap_check
"$PYTHON" -m unittest tests.test_pr_cap_ci_wiring tests.test_clippy_warning_count tests.test_rust_quality_gates
"$PYTHON" -m unittest scripts.test_intervention_log
"$PYTHON" -m unittest tests.test_ci_check_0380_hotfile_loc_ratchet_guard_3565
fi
