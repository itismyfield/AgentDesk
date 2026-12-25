if run_check guards "dashboard build/test"; then
if [[ -n "$SCRIPT_CHECK_SHARD" ]]; then
  script_check_timing_skip "handled by the dashboard job"
else
  ./scripts/verify-dashboard.sh
fi
fi
