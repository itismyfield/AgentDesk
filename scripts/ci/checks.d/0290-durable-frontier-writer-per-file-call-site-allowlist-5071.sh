if run_check guards "Durable frontier writer per-file call-site allowlist (#5071)"; then
# Fixes an exact per-file count for each completed-turn ledger writer over all of
# src/. Lexical scan: it does not see name-constructing macros -- the script's
# docstring declares its holes and the unittest module measures each one.
"$PYTHON" scripts/check_durable_frontier_writer_call_sites.py
"$PYTHON" -m unittest tests.test_durable_frontier_writer_call_sites
"$PYTHON" -m unittest tests.test_durable_frontier_writer_cfg_carriers
fi
