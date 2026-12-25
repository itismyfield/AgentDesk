if run_check contracts "Build token fairness tests (#5968)"; then
# self-test-inputs: @script-tests
# The token is handed out first-come-first-served; before #5968 it was not, and
# a lane that released and re-entered starved a waiter for 49 minutes. Same
# reason as above -- Python, so only this unittest run gates it.
"$PYTHON" -m unittest tests.test_build_token_fairness_5968
fi
