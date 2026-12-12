if run_check guards "Relay recovery targeted-lane wiring contract (#4423)"; then
# self-test-inputs: tests/test_relay_recovery_ci_wiring.py
"$PYTHON" -m unittest tests.test_relay_recovery_ci_wiring
fi
