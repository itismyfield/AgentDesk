if run_check census "TUI O activation and retired panel boot wiring"; then
"$PYTHON" -m unittest tests.test_check_p5925_activation
"$PYTHON" -m unittest tests.test_retired_panel_boot_wiring
fi
