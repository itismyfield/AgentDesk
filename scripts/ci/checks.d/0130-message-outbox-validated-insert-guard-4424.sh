if run_check guards "message_outbox validated-insert guard (#4424)"; then
"$PYTHON" scripts/check_message_outbox_inserts.py
"$PYTHON" -m unittest tests.test_message_outbox_inserts
fi
