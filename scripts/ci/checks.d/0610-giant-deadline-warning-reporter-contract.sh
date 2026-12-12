if run_check contracts "Giant deadline warning reporter contract"; then
# Verbose output lets the shard contract confirm every acceptance test ran unskipped.
"$PYTHON" -m unittest -v tests.test_report_giant_deadlines
fi
