if run_check contracts "Union list merge guard and required CI contract"; then
"$PYTHON" scripts/ci/list_merge_guard.py --ci
"$PYTHON" -m unittest tests.test_list_merge_guard
"$PYTHON" -m unittest scripts.ci.test_list_merge
fi
