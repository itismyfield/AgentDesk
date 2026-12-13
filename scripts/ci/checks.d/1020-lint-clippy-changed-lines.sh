if run_check lint "Clippy changed-line diagnostics"; then
(
  observation="${CARGO_TARGET_DIR:-target}/clippy-observation"
  mkdir -p "$observation"
  cargo clippy --workspace --all-targets --features adk-base/test-support --message-format=json -- -W clippy::all | tee "$observation/diagnostics.jsonl"
  "$PYTHON" scripts/check_clippy_warning_count.py --input "$observation/diagnostics.jsonl" --output "$observation/report.json" --base-ref "${CLIPPY_BASE_REF:-${TEST_LANE_BASELINE_REF:-HEAD^1}}"
)
fi
