if run_check guards "TUI O activation and retired panel boot wiring"; then
"$PYTHON" -m unittest tests.test_check_p5925_activation
"$PYTHON" -m unittest tests.test_retired_panel_boot_wiring
"$PYTHON" scripts/check_tui_o_admission.py
"$PYTHON" -m unittest tests.test_check_tui_o_admission
fi
