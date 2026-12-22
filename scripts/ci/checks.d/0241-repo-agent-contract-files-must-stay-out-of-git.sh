if run_check guards "Repo agent contract files must stay out of git (docs/source-of-truth.md)"; then
"$PYTHON" scripts/check_repo_agent_contract_files.py
"$PYTHON" -m unittest tests.test_repo_agent_contract_files
fi
