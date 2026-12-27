if run_check guards "Production-only Rust cfg ratchet (#9106)"; then
"$PYTHON" scripts/check_cfg_not_test_ratchet.py
fi
