if run_check contracts "PG tunnel supervisor tests"; then
# self-test-inputs: @script-tests
"$PYTHON" -m unittest tests.test_pg_tunnel
fi
