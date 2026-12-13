if run_check guards "Postgres migration checksum guard"; then
"$PYTHON" scripts/check_postgres_migration_checksums.py --require-base
"$PYTHON" -m unittest tests.test_postgres_migration_checksum_guard
fi
