if run_check contracts "API docs coverage gate (#3719)"; then
"$PYTHON" scripts/check_api_docs_coverage.py
"$PYTHON" -m unittest tests.test_api_docs_coverage
fi
