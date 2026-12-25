if run_check guards "CI runner hardening guard"; then
if [[ -n "$script_check_title" ]]; then
  scripts/check-ci-runner-hardening.sh
  "$PYTHON" scripts/check_writer_gate_ci_wiring.py
fi
"$PYTHON" -m unittest tests.test_ci_script_check_shards.ActionsSupplyChainTests
"$PYTHON" -m unittest tests.test_writer_gate_ci_wiring
"$PYTHON" -m unittest tests.test_discord_thread_create_ci_wiring
# Nightly #6006 profiles, tmux and executable selection contracts.
"$PYTHON" -m unittest tests.test_nightly_repair
"$PYTHON" -m unittest tests.test_pg_boundary_diagnostics
fi
