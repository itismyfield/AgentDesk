if run_check contracts "Session anchor CLI tests"; then
"$PYTHON" -m unittest scripts.__tests__.test_session_anchor
"$PYTHON" -m unittest scripts.__tests__.test_token_daily_report
fi
