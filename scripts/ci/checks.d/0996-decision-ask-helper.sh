if run_check contracts3 "Decision ask recommendation helper tests (#8211)"; then
"$PYTHON" -m unittest tests.test_decision_ask
fi
