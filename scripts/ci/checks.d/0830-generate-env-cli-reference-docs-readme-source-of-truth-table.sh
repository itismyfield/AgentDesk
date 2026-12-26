if run_check guards "Generate env + CLI reference docs (README source-of-truth tables)"; then
# serial-group: generated-docs
unittest_log="$(mktemp)" unittest_rc=0
"$PYTHON" -m unittest tests.test_generate_env_reference tests.test_generate_cli_reference \
  tests.test_gate_review_wiring tests.test_prepare_gate_review >"$unittest_log" 2>&1 &
"$PYTHON" scripts/generate_env_reference.py || unittest_rc=$?
"$PYTHON" scripts/generate_cli_reference.py || unittest_rc=$?
wait "$!" || unittest_rc=$?
cat "$unittest_log" >&2 && rm -f "$unittest_log"
[ "$unittest_rc" -eq 0 ]
fi
