if run_check guards "Claude login binding tests"; then
# self-test-inputs: scripts/dev_instance/** tests/test_dev_instance.py tests/test_dev_instance_claude_login.py src/services/claude_tui/input.rs
"$PYTHON" -m unittest tests.test_dev_instance_claude_login
fi
