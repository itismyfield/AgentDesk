if run_check guards "DeliveryJournal raw-writer allowlist"; then
"$PYTHON" scripts/check_delivery_journal_raw_writer.py
"$PYTHON" -m unittest tests.test_delivery_journal_raw_writer
fi
