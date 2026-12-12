if run_check contracts "Nested libtest declarations"; then
"$PYTHON" -m unittest tests.test_nested_libtest
fi
