if run_check guards "Relay-authority fixed mutation gate (#5071)"; then
"$PYTHON" scripts/check_relay_mutation_sources.py
"$PYTHON" -m unittest tests.test_relay_authority_mutations \
  tests.test_relay_authority_mutation_coupling
fi
