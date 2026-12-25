if run_check guards "Retired PostgreSQL bridge symbols"; then
if git grep -nE '(^|[^[:alnum:]_])(block_on_pg_result(_before)?|block_on_pg_until|build_bridge_pg_pool|run_pg_bridge_thread|run_async_bridge_pg)([^[:alnum:]_]|$)' -- '*.rs'; then
    echo "PostgreSQL work must await the owning runtime's shared pool." >&2
    exit 1
else
    status=$?
    if [ "$status" -ne 1 ]; then
        exit "$status"
    fi
fi
fi
