if run_check contracts "New production file comment-ratio gate"; then
# Diff comment growth blocks; the stricter new-file ratio is advisory.
"$PYTHON" scripts/check_new_file_comment_ratio.py --base-ref "$TEST_LANE_BASELINE_REF"
"$PYTHON" -m unittest tests.test_new_file_comment_ratio
fi
