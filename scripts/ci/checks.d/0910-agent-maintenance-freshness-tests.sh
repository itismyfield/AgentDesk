if run_check census "Agent maintenance freshness tests"; then
"$PYTHON" -m unittest tests.test_agent_maintenance_docs
fi
