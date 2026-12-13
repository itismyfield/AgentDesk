if run_check census "Config snapshot disk-reader zero guard"; then
"$PYTHON" scripts/check_config_snapshot_readers.py
"$PYTHON" -m unittest tests.test_config_snapshot_readers
fi
