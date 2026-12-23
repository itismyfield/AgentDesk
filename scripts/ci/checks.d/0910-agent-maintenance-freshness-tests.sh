if run_check guards "Agent maintenance freshness tests"; then
"$PYTHON" -m unittest tests.test_agent_maintenance_docs
fi
