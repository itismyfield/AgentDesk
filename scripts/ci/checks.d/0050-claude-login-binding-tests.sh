if run_check guards "Claude login binding tests"; then
# serial-group: dev-instance-ports
# self-test-inputs: scripts/dev_instance/** tests/test_dev_instance.py tests/test_dev_instance_claude_login.py
"$PYTHON" -m unittest tests.test_dev_instance_claude_login
fi
