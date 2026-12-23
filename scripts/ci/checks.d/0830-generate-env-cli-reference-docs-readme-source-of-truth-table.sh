if run_check guards "Generate env + CLI reference docs (README source-of-truth tables)"; then
# serial-group: generated-docs
"$PYTHON" scripts/generate_env_reference.py
"$PYTHON" scripts/generate_cli_reference.py
"$PYTHON" -m unittest tests.test_generate_env_reference tests.test_generate_cli_reference
"$PYTHON" -m unittest tests.test_gate_review_wiring tests.test_prepare_gate_review
fi
