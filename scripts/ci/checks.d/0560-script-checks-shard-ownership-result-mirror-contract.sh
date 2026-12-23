if run_check contracts "Script checks shard ownership + result mirror contract"; then
"$PYTHON" -m unittest tests.test_ci_script_check_shards tests.test_ci_script_checks_registry tests.test_script_check_base_rerun
fi
