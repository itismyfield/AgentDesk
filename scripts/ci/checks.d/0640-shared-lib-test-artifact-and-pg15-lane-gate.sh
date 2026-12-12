if run_check cargo "Shared lib test artifact and PG15 lane gate"; then
"$PYTHON" -m unittest tests.test_lib_test_artifact tests.test_run_test_lane
fi
