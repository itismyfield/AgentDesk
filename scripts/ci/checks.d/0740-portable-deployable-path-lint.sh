if run_check contracts "Portable deployable path lint"; then
# serial-group: generated-docs
"$PYTHON" -m unittest \
  tests.test_portable_path_lint \
  tests.test_install_bootstrap_portable \
  tests.test_script_python_policy \
  tests.test_portable_docs_examples \
  tests.test_operator_init_portable \
  tests.test_portable_operator_migration
"$PYTHON" -m unittest tests.test_ci_check_0740_portable_deployable_path_lint
fi
