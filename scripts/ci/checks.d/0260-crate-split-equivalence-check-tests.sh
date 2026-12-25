if run_check guards "Crate split equivalence check tests"; then
"$PYTHON" -m unittest tests.test_crate_split_equiv_check tests.test_windows_cross_check
fi
