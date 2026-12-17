if run_check contracts3 "Prompt correction evaluation runner tests"; then
"$PYTHON" -m unittest tests.test_prompt_eval
fi
