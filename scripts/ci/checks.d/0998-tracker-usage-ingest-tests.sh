if run_check contracts3 "Tracker usage ingest adapter"; then
"$PYTHON" -m unittest tests.test_tracker_usage_ingest
fi
