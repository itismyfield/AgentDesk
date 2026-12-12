if run_check guards "Run-owner raw owner-write allowlist"; then
# Flags raw owner writes outside the run-owner guard's write module; the PG
# contention tests, not this lexical scan, prove the guard serializes with cancel.
"$PYTHON" scripts/check_run_owner_raw_writer_call_sites.py
"$PYTHON" -m unittest tests.test_check_run_owner_raw_writer_call_sites
fi
