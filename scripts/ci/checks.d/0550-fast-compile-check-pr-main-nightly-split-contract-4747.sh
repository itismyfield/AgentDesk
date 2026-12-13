if run_check contracts2 "Fast compile check PR/main/nightly split contract (#4747)"; then
"$PYTHON" -m unittest tests.test_fast_check_ci_wiring
fi
