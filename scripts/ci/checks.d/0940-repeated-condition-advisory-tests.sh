if run_check guards "Repeated condition advisory tests"; then
"$PYTHON" -m unittest tests.test_duplicate_conditions
fi
