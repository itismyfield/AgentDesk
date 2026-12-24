if run_check guards "Release launchd plist and dawn daemon tests"; then
"$PYTHON" -m unittest tests.test_refresh_release_launchd_plist
"$PYTHON" -m unittest tests.test_manage_dawn_launchdaemons
fi
