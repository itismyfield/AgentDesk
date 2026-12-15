if run_check contracts "Dashboard Rust response contracts (#9108)"; then
"$PYTHON" scripts/check_dashboard_response_contract.py
fi
