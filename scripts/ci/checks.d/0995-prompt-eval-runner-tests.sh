if run_check contracts3 "Prompt correction evaluation runner tests"; then
# self-test-inputs: scripts/prompt_eval/** tests/test_prompt_eval.py
"$PYTHON" -m unittest tests.test_prompt_eval
fi
