if run_check guards "Reachability judgment-authority source lint"; then
# Keep consumer and threshold ownership independent of the retired Python input.
"$PYTHON" scripts/check_reachability_canonical_equivalence.py
"$PYTHON" -m unittest tests.test_reachability_canonical_equivalence
fi
