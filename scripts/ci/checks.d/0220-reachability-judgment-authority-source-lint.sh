if run_check guards "Reachability judgment-authority source lint"; then
"$PYTHON" -m unittest tests.test_reachability_canonical_equivalence
fi
