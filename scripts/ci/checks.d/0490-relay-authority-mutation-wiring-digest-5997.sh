if run_check guards "Relay-authority mutation wiring digest (#5997)"; then
"$PYTHON" -m unittest tests.test_relay_mutation_wiring_digest
fi
