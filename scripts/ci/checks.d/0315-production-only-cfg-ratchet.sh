if run_check census "Production-only Rust cfg ratchet (#9106)"; then
"$PYTHON" scripts/check_cfg_not_test_ratchet.py
"$PYTHON" -m unittest tests.test_cfg_not_test_ratchet
fi
