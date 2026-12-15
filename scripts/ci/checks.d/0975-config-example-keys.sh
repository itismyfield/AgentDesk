if run_check contracts "Config example top-level keys (#9111)"; then
"$PYTHON" -m scripts.check_config_example_keys
"$PYTHON" -m unittest tests.test_check_config_example_keys
fi
