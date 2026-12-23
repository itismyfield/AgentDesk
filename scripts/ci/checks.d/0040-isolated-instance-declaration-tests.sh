if run_check guards "Isolated instance declaration tests"; then
# serial-group: dev-instance-ports
# self-test-inputs: scripts/dev-instance.sh scripts/dev_instance/** tests/test_dev_instance.py tests/test_dev_instance_files.py docs/dev-instance.md
"$PYTHON" -m unittest tests.test_dev_instance
"$PYTHON" -m unittest tests.test_dev_instance_files
fi
