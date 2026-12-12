if run_check guards "Directory fsync single-path guard"; then
"$PYTHON" scripts/check_dir_fsync_single_path.py
"$PYTHON" -m unittest tests.test_dir_fsync_single_path
fi
