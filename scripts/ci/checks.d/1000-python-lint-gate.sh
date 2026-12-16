if run_check guards "Python syntax and unused import ratchet (#9107)"; then
"$PYTHON" scripts/check_py_lint_gate.py
"$PYTHON" -m unittest tests.test_py_lint_gate
fi
