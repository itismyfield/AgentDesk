if run_check cargo "Windows GNU workspace compile"; then
# serial-group: cargo-target
"$PYTHON" scripts/ci/windows_cross_check.py
fi
