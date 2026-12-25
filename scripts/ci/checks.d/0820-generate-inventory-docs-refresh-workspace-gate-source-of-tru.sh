if run_check guards "Generate inventory docs (refresh workspace; gate source-of-truth invariants, #3036)"; then
# serial-group: generated-docs
# Report giant raw growth and planning metadata warnings before refreshing snapshots.
GFP_REFRESH_DOCS=1 "$PYTHON" scripts/giant_file_progress.py
_module_inventory_refreshed=1
"$PYTHON" -m unittest tests.test_refresh_giant_file_issue_metadata
fi
