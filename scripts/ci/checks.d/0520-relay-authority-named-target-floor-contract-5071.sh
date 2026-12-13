if run_check guards "Relay-authority named-target floor contract (#5071)"; then
"$PYTHON" scripts/check_relay_authority_contract.py --check-manifest
"$PYTHON" -m unittest tests.test_check_relay_authority_contract
fi
