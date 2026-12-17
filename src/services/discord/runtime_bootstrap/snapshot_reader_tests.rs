use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};

#[cfg(unix)]
#[test]
fn http_input_bypasses_acp_only_without_a_direct_or_parent_endpoint() {
    use crate::services::imsg_reply::agy_input;

    isolated(|| {
        let mut config = crate::config::Config::default();
        config.agy_acp.enabled = true;
        crate::services::agy_acp::install(&config);
        let _hosts = crate::config::session_hosts::force_for_test(Some("home"), &[(42, "home")]);
        agy_input::install_writer_lookup(agy_imessage_writer);
        let gate =
            |channel, parent| agy_input::selected(&ProviderKind::Antigravity, channel, parent);
        assert!(gate(41, 41).is_none());
        assert!(gate(41, 43).is_none());
        assert!(gate(42, 42).unwrap().ready.is_none());
        assert!(gate(41, 42).unwrap().ready.is_none());
    });
}

#[test]
fn bot_boot_modules_keep_the_installed_config() {
    isolated(|| {
        let fixture = Fixture::new();
        fixture.install(
            "server: {}\n",
            "server: {}\ncluster: {enabled: true, role: runner, runtime_profile: runner, intake_routing: {enabled: true, mode: observe}}\n",
        );
        assert!(
            bot_boot_settings()
                .cluster
                .runtime_profile
                .modules()
                .gateway
        );
        fixture.reload();
        assert!(
            !bot_boot_settings()
                .cluster
                .runtime_profile
                .modules()
                .gateway
        );
    });
}

fn shared_with_configured_placeholder() -> Arc<SharedData> {
    run_bot_build_shared_data(
        DiscordBotSettings::default(),
        &ProviderKind::Claude,
        RuntimeServices {
            initial_skills: Vec::new(),
            token_hash: "snapshot-reader-shared".to_string(),
            api_port: 9,
            health_registry: Arc::new(health::HealthRegistry::new()),
            pg_pool: None,
        },
        ProcessLifecycleCounters {
            global_active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            global_finalizing: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            shutdown_remaining: Arc::new(std::sync::atomic::AtomicUsize::new(1)),
        },
        UiFeatureFlags {
            two_message_panel_enabled: false,
        },
        RestoredSessionState {
            model_overrides: &[],
            node_overrides: &[],
            fast_mode_channels: &[],
            fast_mode_reset_entries: &[],
            fast_mode_reset_channels: &[],
            codex_goals_reset_channels: &[],
        },
    )
}

fn configured_placeholder_footer() -> String {
    use crate::services::discord::placeholder_live_events::status_events_from_tool_use_with_id;
    let shared = shared_with_configured_placeholder();
    let channel = ChannelId::new(7_349_221);
    shared.ui.placeholder_live_events.push_status_events(
        channel,
        status_events_from_tool_use_with_id(
            "Bash",
            r#"{"command":"echo snapshot-display"}"#,
            Some("fixture-tool"),
        ),
    );
    shared
        .ui
        .placeholder_live_events
        .render_footer_status_panel(channel, &ProviderKind::Claude, 1_700_000_000, ("", "⠸"))
}

#[test]
fn shared_data_placeholder_uses_the_installed_display_mode() {
    isolated(|| {
        let fixture = Fixture::new();
        fixture.install(
            "server: {}\nplaceholder: {tool_activity_display: summary}\n",
            "server: {}\nplaceholder: {tool_activity_display: class}\n",
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let footer = configured_placeholder_footer();
            assert!(footer.contains("도구 1"), "{footer}");
            assert!(!footer.contains("마지막 도구"), "{footer}");
            fixture.reload();
            let footer = configured_placeholder_footer();
            assert!(footer.contains("마지막 도구 ([Bash])"), "{footer}");
            assert!(!footer.contains("도구 1"), "{footer}");
        });
    });
}
