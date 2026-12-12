if run_check guards "MCP credential watch scope"; then
"$PYTHON" -m unittest tests.test_mcp_credential_watch_scope
fi
