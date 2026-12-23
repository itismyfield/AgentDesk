if run_check contracts "API docs coverage gate (#3719)"; then
# serial-group: generated-docs
"$PYTHON" -m unittest tests.test_api_docs_coverage
fi
