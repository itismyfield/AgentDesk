if run_check census "Contract symbol-ref doc<->code sync gate (#4268)"; then
# Documentation references warn; unavailable inputs fail, and compilation verifies symbols.
"$PYTHON" scripts/check_contract_symbol_refs.py
"$PYTHON" -m unittest tests.test_contract_symbol_refs
fi
