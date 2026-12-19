if run_check contracts2 "Maintainability audit tests"; then
"$PYTHON" -m unittest tests.test_audit_maintainability tests.test_module_layer_baseline_records tests.test_module_layer_measurement tests.test_module_layer_ratchet tests.test_module_layer_classification tests.test_module_layer_gate
"$PYTHON" -m unittest tests.test_ci_check_0920_maintainability_audit_tests tests.test_structure_ratchet tests.test_structure_public
fi
