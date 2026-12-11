if run_check contracts "Scheduled-message PG path-filter wiring contract"; then
"$PYTHON" -m unittest tests.test_scheduled_messages_ci_wiring
fi
