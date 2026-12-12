if run_check contracts2 "Fast compile check PR/main/nightly split contract (#4747)"; then
"$PYTHON" -m unittest tests.test_fast_check_ci_wiring
"$PYTHON" -m unittest tests.test_ci_check_0550_fast_compile_check_pr_main_nightly_split_contract_4747
fi
