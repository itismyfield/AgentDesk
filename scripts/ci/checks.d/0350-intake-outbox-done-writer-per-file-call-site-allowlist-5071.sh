if run_check guards "Intake-outbox done writer per-file call-site allowlist (#5071 T2)"; then
# Pins the pre-T2 `mark_done` owner by exact per-file textual count over src/;
# the script docstring declares the lexical forms and semantic facts it cannot see.
"$PYTHON" scripts/check_intake_outbox_done_writer_call_sites.py
"$PYTHON" -m unittest tests.test_intake_outbox_done_writer_call_sites
"$PYTHON" -m unittest tests.test_rust_lex tests.test_rust_cfg_module_subtree
fi
