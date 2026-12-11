if run_check guards "Lib test build and clippy swap + memory probe contract"; then
"$PYTHON" -m unittest tests.test_ensure_swap_ci_wiring tests.test_ci_runner_memory tests.test_runner_memory_wiring
fi
