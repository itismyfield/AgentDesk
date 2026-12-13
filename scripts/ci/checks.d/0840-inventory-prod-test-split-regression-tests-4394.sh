if run_check contracts2 "Inventory prod/test split regression tests (#4394)"; then
"$PYTHON" -m unittest tests.test_giant_file_progress tests.test_inventory_giant_split tests.test_giant_deadline_entrypoints
fi
