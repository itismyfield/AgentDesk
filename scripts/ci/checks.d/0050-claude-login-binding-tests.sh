if run_check guards "Claude login binding tests"; then
"$PYTHON" -m unittest tests.test_dev_instance_claude_login
fi
