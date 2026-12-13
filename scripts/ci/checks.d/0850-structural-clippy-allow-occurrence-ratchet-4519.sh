if run_check contracts "Structural Clippy allow occurrence ratchet (#4519)"; then
"$PYTHON" scripts/check_clippy_allow_ratchet.py
"$PYTHON" -m unittest tests.test_clippy_allow_ratchet
fi
