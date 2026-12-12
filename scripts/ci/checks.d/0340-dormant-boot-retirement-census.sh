if run_check census "Dormant boot retirement census"; then
"$PYTHON" scripts/check_legacy_supervision_census.py
"$PYTHON" -m unittest tests.test_check_legacy_supervision_census
"$PYTHON" -m unittest tests.test_registration_fragments tests.test_skip_pin_fragments
fi
