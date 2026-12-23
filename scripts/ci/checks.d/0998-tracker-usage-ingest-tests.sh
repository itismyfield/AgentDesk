if run_check cargo "Tracker usage ingest adapter"; then
"$PYTHON" -m unittest tests.test_tracker_usage_ingest
fi
