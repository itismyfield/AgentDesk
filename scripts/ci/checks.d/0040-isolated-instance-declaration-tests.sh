if run_check guards "Isolated instance declaration tests"; then
"$PYTHON" -m unittest tests.test_dev_instance
"$PYTHON" -m unittest tests.test_dev_instance_files
fi
