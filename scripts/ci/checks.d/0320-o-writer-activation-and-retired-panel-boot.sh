if run_check guards "TUI O activation"; then
"$PYTHON" scripts/check_tui_o_admission.py
"$PYTHON" -m unittest tests.test_check_tui_o_admission
fi
