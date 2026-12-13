if run_check contracts "CI list fragment contract"; then
"$PYTHON" -m scripts.ci.list_fragments --base-ref "${TEST_LANE_BASELINE_REF:-HEAD^1}"
fi
