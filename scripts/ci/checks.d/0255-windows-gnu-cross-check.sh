if run_check cargo "Windows GNU workspace compile"; then
"$PYTHON" scripts/ci/windows_cross_check.py
fi
