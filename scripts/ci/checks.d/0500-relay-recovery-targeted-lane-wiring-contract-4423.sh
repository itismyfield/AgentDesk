if run_check guards "Relay recovery targeted-lane wiring contract (#4423)"; then
"$PYTHON" -m unittest tests.test_relay_recovery_ci_wiring
fi
