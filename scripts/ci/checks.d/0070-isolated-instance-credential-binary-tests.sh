if run_check cargo "Isolated instance credential binary tests"; then
# serial-group: cargo-target dev-instance-ports
# self-test-inputs: Cargo.toml Cargo.lock src/lib.rs src/config/test_instance* src/services/claude_tui/hook_relay* scripts/dev-instance.sh scripts/dev_instance/** src/cli/args.rs src/cli/dev_instance.rs src/cli/dev_instance/** src/cli/mod.rs src/cli/run.rs src/utils/secret_file.rs src/utils/secret_file/** tests/test_dev_instance*.py docs/dev-instance.md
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
