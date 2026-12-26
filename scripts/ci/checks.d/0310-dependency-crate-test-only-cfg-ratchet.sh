if run_check guards "Dependency crate test-only cfg ratchet"; then
"$PYTHON" scripts/check_crate_cfg_test.py --base-ref HEAD^1 --both
"$PYTHON" -m unittest tests.test_crate_cfg_test
fi
