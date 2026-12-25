if run_check guards "Agent maintenance freshness gate (warn, #1432; targeted hard gates)"; then
# serial-group: generated-docs
# Freshness and frozen descriptions warn; migration recovery content blocks.
"$PYTHON" scripts/check_agent_maintenance_docs.py --warning-only --line-count-gate \
  --migration-0093-rollout-gate ${_module_inventory_refreshed:+--reuse-module-inventory}
fi
