if run_check contracts "Statechart index generator tests"; then
"$PYTHON" -m unittest tests.test_statechart_index
fi
