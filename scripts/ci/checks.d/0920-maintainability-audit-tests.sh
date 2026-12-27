if run_check contracts "Maintainability audit tests"; then
"$PYTHON" -m unittest tests.test_audit_maintainability tests.test_module_layer_measurement tests.test_module_layer_ratchet tests.test_module_layer_classification tests.test_module_layer_gate
"$PYTHON" -m unittest tests.test_structure_ratchet
fi
