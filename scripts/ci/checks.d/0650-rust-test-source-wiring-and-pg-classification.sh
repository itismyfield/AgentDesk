if run_check contracts "Rust test source wiring and PG classification"; then
# Every reached test is in the single nextest run; an unlinked test file, unknown cfg or unreadable include fails.
"$PYTHON" scripts/ci/rust_test_sources.py check
# The native-OS split needs every PG test classified; an unanalyzable test fails instead of running as non-PG.
"$PYTHON" scripts/ci/pg_test_classifier.py classify --json-out "$(mktemp)"
fi
