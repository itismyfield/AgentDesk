if run_check guards "GitHub Actions are pinned to commit SHAs"; then
"$PYTHON" -m unittest tests.test_ci_action_pins
fi
