if run_check guards "State/lint hardening guard"; then
"$PYTHON" scripts/audit_state_lint_hardening.py
"$PYTHON" -m unittest tests.test_audit_state_lint_hardening
fi
