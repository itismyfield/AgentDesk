if run_check contracts "User feature map source contract"; then
feature_map_base="${TEST_LANE_BASELINE_REF:-${GFP_BASE_SHA:-}}"
if [ -z "$feature_map_base" ]; then
  if [ -n "${CI:-}${GITHUB_ACTIONS:-}${GFP_EVENT_NAME:-}${GITHUB_EVENT_NAME:-}" ]; then
    echo "ERROR: CI feature map check requires TEST_LANE_BASELINE_REF or GFP_BASE_SHA" >&2
    exit 1
  fi
  feature_map_base=origin/main
fi
if [ "${GITHUB_ACTIONS:-}" = true ] || [ -n "${GENERATED_ARTIFACT_REPORT_DIR:-}" ]; then
  "$PYTHON" -m scripts.ci.user_feature_map_report --base-ref "$feature_map_base" \
    --output-dir "${GENERATED_ARTIFACT_REPORT_DIR:?}/user-feature-map"
else
  "$PYTHON" scripts/generate_user_feature_map.py --validate --base-ref "$feature_map_base"
fi
fi
