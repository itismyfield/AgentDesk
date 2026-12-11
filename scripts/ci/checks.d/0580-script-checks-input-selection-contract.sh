if run_check contracts "Script checks input selection contract"; then
"$PYTHON" -m unittest tests.test_script_check_inputs
fi
