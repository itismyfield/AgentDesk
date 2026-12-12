if run_check contracts "Statechart index generator tests"; then
# self-test-inputs: scripts/ci/statechart_index.py scripts/ci/statechart_index_report.py tests/test_statechart_index.py docs/statecharts/**
"$PYTHON" -m unittest tests.test_statechart_index
fi
