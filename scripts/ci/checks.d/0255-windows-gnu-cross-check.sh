if run_check windows "Windows GNU workspace compile"; then
"$PYTHON" scripts/ci/windows_cross_check.py
fi
