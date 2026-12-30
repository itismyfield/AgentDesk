if run_check guards "Dependency crate test-only cfg ratchet"; then
"$PYTHON" scripts/check_crate_cfg_test.py --base-ref "${TEST_LANE_BASELINE_REF:-HEAD^1}"
fi
