if run_check contracts "Giant deadline warning reporter contract"; then
# Verbose output lets the shard contract confirm every acceptance test ran unskipped.
"$PYTHON" -m unittest -v tests.test_report_giant_deadlines
"$PYTHON" -m unittest tests.test_ci_check_0610_giant_deadline_warning_reporter_contract
fi
