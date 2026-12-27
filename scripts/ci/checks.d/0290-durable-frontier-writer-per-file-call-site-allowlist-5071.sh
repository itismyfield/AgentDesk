if run_check guards "Durable frontier writer per-file call-site allowlist (#5071)"; then
"$PYTHON" scripts/check_durable_frontier_writer_call_sites.py
"$PYTHON" -m unittest tests.test_durable_frontier_writer_call_sites
"$PYTHON" -m unittest tests.test_skip_pin_fragments
fi
