if run_check guards "dashboard build/test"; then
if [[ -n "$script_check_title" ]]; then
  ./scripts/verify-dashboard.sh
fi
fi
