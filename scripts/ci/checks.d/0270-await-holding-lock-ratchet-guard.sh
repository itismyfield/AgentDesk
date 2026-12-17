if run_check guards "await_holding_lock ratchet guard"; then
"$PYTHON" scripts/check_await_holding_lock_ratchet.py --require-exact
"$PYTHON" -m unittest tests.test_await_holding_lock_ratchet
fi
