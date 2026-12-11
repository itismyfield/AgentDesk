if run_check guards "CI runner hardening guard"; then
./scripts/check-ci-runner-hardening.sh
"$PYTHON" -m unittest tests.test_discord_thread_create_ci_wiring
# Nightly #6006 profiles, tmux and executable selection contracts.
"$PYTHON" -m unittest tests.test_nightly_repair
"$PYTHON" -m unittest tests.test_pg_boundary_diagnostics
fi
