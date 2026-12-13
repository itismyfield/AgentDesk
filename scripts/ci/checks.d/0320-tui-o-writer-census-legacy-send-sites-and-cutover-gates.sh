if run_check census "TUI O writer census: Legacy send sites and cutover gates"; then
# Pins every Discord send site's census row and every O cutover gate by exact
# per-file count; the script docstring declares its lexical limits.
"$PYTHON" scripts/check_tui_o_writer_census.py
"$PYTHON" -m unittest tests.test_check_tui_o_writer_census
"$PYTHON" -m unittest tests.test_tui_o_body_probes_7651
"$PYTHON" -m unittest tests.test_check_p5925_activation
"$PYTHON" -m unittest tests.test_terminal_notice_census
"$PYTHON" -m unittest tests.test_retired_panel_boot_wiring
fi
