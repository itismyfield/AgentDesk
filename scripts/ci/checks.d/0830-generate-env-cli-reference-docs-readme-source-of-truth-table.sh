if run_check guards "Generate env + CLI reference docs (README source-of-truth tables)"; then
# serial-group: generated-docs
"$PYTHON" scripts/generate_env_reference.py
"$PYTHON" scripts/generate_cli_reference.py
fi
