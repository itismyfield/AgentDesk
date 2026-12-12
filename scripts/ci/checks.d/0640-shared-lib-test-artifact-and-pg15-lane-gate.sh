if run_check cargo "Shared lib test artifact and PG15 lane gate"; then
if [[ -n "$script_check_title" ]]; then
  "$PYTHON" scripts/ci/lib-test-artifact.py prepare --directory "$ADK_LIB_TEST_ARTIFACT"
fi
"$PYTHON" -m unittest tests.test_lib_test_artifact tests.test_run_test_lane
fi
