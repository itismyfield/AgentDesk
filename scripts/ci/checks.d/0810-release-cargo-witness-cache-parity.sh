if run_check cargo "Release Cargo witness cache parity"; then
# serial-group: cargo-target
"$PYTHON" -m unittest tests.test_release_cargo_freshness
fi
