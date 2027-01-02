if run_check contracts "Inventory prod/test split regression tests (#4394)"; then
"$PYTHON" -m unittest tests.test_giant_file_progress tests.test_inventory_giant_split tests.test_inventory_merge_driver
fi
