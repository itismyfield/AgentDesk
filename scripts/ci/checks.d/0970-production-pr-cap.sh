if run_check cargo "Production PR cap"; then
if [[ ${GITHUB_EVENT_NAME:-} == pull_request ]]; then
  PR_CAP_CI=1 bash scripts/pr_cap_check.sh
fi
fi
