"""Resolver-classified whole-file test exclusions, shared by both writer gates."""

# Production-looking basenames classified as test-only by the shared resolver.
PINNED_RESOLVER_TEST_ONLY_FILES = frozenset(
    {
        "src/services/discord/queue_io/cancel_reclaim_support_test.rs",
        "src/services/discord/zombie_foreground_release/cancel_backstop_test_support.rs",
        "src/services/discord/recovery_engine/o_cut_recorder.rs",
        "src/services/discord/runtime_bootstrap/gateway_handback_mock.rs",
        "src/services/discord/inject_disposition_test_support.rs",
        "src/services/discord/router/intake_gate/busy_inject_test_support.rs",
        "src/config/test_env.rs",
        "src/config/test_env/teardown_probe.rs",
        "src/db/fixture_target.rs",
        "src/db/postgres/test_db_reclaim.rs",
        "src/services/cluster/intake_worker/test_executor.rs",
        "src/services/discord/tui_prompt_relay/relay_e2e/discord_mock.rs",
        "src/services/discord/tui_prompt_relay/tests/scenario_census_e2e.rs",
        "src/services/observability/events/test_capture.rs",
        "src/services/observability/test_support.rs",
        "src/services/process/stream_child/stream_queue/test_delay.rs",
        "src/services/process/stream_child/test_fixture.rs",
        "src/services/provider/read_fault.rs",
        "src/services/session_host/test_support.rs",
        "src/services/discord/host_teardown_gate/test_support.rs",
        "src/test_env_panic_probe.rs",
        "src/services/discord/health/recovery/self_watchdog/policy/tests/mod.rs",
        "src/services/discord/health/recovery/self_watchdog/tests/mod.rs",
        "src/services/hang_forensics/tests/mod.rs",
        "src/services/discord/health/turn_deliver/inject/test_hook.rs",
        "src/services/discord/health/test_support.rs",
    }
)
