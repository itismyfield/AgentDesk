if run_check guards "Dashboard response parser ratchet (#9108)"; then
"$PYTHON" scripts/check_dashboard_parser_ratchet.py
"$PYTHON" -m unittest tests.test_dashboard_parser_ratchet
fi
