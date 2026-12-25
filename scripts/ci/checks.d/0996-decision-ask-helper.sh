if run_check cargo "Decision ask recommendation helper tests (#8211)"; then
"$PYTHON" -m unittest tests.test_decision_ask
fi
