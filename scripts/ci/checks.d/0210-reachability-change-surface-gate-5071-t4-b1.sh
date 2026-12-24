if run_check guards "Reachability change-surface gate (#5071 T4-B1)"; then
"$PYTHON" scripts/check_reachability_change_surface.py
"$PYTHON" -m unittest tests.test_reachability_change_surface
fi
