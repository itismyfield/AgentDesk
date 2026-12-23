if run_check guards "Giant script line caps (#9110)"; then
# self-test-inputs: @script-tests
"$PYTHON" -m scripts.check_giant_script_lines
"$PYTHON" -m unittest tests.test_giant_script_lines
fi
