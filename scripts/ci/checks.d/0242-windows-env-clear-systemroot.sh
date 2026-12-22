if run_check guards "Windows env_clear children that open HTTP keep SystemRoot"; then
"$PYTHON" scripts/check_windows_env_clear_systemroot.py
"$PYTHON" -m unittest tests.test_windows_env_clear_systemroot
fi
