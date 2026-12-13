if run_check guards "Policy DB capability manifest guard (#3734)"; then
"$PYTHON" scripts/check_policy_db_capabilities.py --no-silent-growth \
  --require-manifest policies/timeouts/active-monitor.cap.yaml \
  --require-manifest policies/review-automation.cap.yaml
"$PYTHON" -m unittest tests.test_policy_db_capabilities
fi
