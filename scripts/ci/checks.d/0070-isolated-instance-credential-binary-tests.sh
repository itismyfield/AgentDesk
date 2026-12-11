if run_check cargo "Isolated instance credential binary tests"; then
cargo build --bin agentdesk
instance_test_bin="$(cd "${CARGO_TARGET_DIR:-$PWD/target}/debug" && pwd -P)"
export PATH="$instance_test_bin:$PATH"
"$PYTHON" -m unittest tests.test_dev_instance_credential
"$PYTHON" -m unittest -v tests.test_dev_instance_identity
"$PYTHON" -m unittest tests.test_dev_instance_lifecycle
"$PYTHON" -m unittest tests.test_dev_instance_completion tests.test_dev_instance_down
"$PYTHON" -m unittest tests.test_dev_instance_driver
"$PYTHON" -m unittest tests.test_dev_instance_runtime
fi
