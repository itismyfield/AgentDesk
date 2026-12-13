if run_check guards "CI setup-node reads .nvmrc"; then
"$PYTHON" -m unittest tests.test_ci_node_version_file
fi
