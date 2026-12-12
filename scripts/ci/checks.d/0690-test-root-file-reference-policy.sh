if run_check contracts "Test ROOT file-reference policy"; then
# Require canonical shared-lock references in discovered ROOT-mutating files.
"$PYTHON" scripts/check_test_env_lock_references.py
"$PYTHON" -m unittest tests.test_test_env_lock_references
fi
