if run_check guards "Inflight blind-save ratchet guard (#4259)"; then
"$PYTHON" scripts/check_inflight_blind_save_ratchet.py
"$PYTHON" -m unittest tests.test_inflight_blind_save_ratchet

"$PYTHON" -m unittest tests.test_refresh_release_launchd_plist
"$PYTHON" -m unittest tests.test_manage_dawn_launchdaemons
fi
