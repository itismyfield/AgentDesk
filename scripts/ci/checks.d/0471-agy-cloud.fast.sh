if run_check guards "Antigravity project cloud adapter"; then
# self-test-inputs: scripts/agy_cloud.py tests/test_agy_cloud.py
"$PYTHON" -m unittest tests.test_agy_cloud
fi
