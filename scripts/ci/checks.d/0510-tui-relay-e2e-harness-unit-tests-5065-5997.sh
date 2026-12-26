if run_check guards "TUI relay e2e harness unit tests (#5065/#5997)"; then
# self-test-inputs: @script-tests docs/e2e-continuous/bundles.schema1.json src/services/discord/session_notice/injected_prompt_policy.rs src/services/discord/commands/**
# #5997: only test_assertions was wired here, so eight sibling modules covering
# the same scenario machinery compiled in review and executed nowhere.
[[ ${GFP_EVENT_NAME:-} == pull_request ]] || "$PYTHON" scripts/e2e/generate_continuous_catalog.py --check
unittest_log="$(mktemp)" unittest_rc=0
"$PYTHON" -m unittest scripts.e2e.tui_relay.test_post_deploy_turn_smoke >"$unittest_log" 2>&1 &
"$PYTHON" -m unittest \
  scripts.e2e.tui_relay.test_assertions \
  scripts.e2e.tui_relay.test_replay_bundles \
  scripts.e2e.tui_relay.test_bulk_assertions \
  scripts.e2e.tui_relay.test_source_compare \
  scripts.e2e.tui_relay.test_cell_resolution \
  scripts.e2e.tui_relay.test_channel_reset \
  scripts.e2e.tui_relay.test_discord_client \
  scripts.e2e.tui_relay.test_driver_health \
  scripts.e2e.tui_relay.test_herdr_observe \
  scripts.e2e.tui_relay.test_herdr_interrupt \
  tests.test_herdr_provider_input \
  scripts.e2e.tui_relay.test_presence_health \
  scripts.e2e.tui_relay.test_durable_delivery \
  scripts.e2e.tui_relay.test_durable_delivery_tool_cards \
  scripts.e2e.tui_relay.test_tool_cards \
  scripts.e2e.tui_relay.test_turn_summary \
  scripts.e2e.tui_relay.test_footer_retirement \
  scripts.e2e.tui_relay.test_fixtures \
  scripts.e2e.tui_relay.test_known_gap \
  scripts.e2e.tui_relay.test_matrix_runner \
  scripts.e2e.tui_relay.test_post_deploy_relay_continuity \
  scripts.e2e.tests.test_smoke_replay \
  scripts.e2e.tests.test_continuous_catalog \
  scripts.e2e.tests.test_continuous_runner \
  scripts.e2e.tests.test_continuous_release_host \
  scripts.e2e.tests.test_agy_daily \
  tests.test_e2e_continuous_manifest \
  scripts.e2e.tui_relay.test_restart_queued_inputs \
  scripts.e2e.tui_relay.test_surface_assertions \
  tests.test_e2e_scenario_lane_wiring || unittest_rc=$?
wait "$!" || unittest_rc=$?
cat "$unittest_log" >&2 && rm -f "$unittest_log"
[ "$unittest_rc" -eq 0 ]
fi
