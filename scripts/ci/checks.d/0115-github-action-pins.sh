if run_check guards "GitHub Actions are pinned to commit SHAs"; then
"$PYTHON" scripts/ci/check_action_pins.py
"$PYTHON" -m unittest tests.test_ci_action_pins
fi
