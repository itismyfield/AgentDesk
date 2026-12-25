if run_check guards "Rust SQL inventory tests"; then
"$PYTHON" -m unittest tests.test_rust_sql_inventory
fi
