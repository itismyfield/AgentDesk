pub(crate) use adk_engine::services::agent_channels;
pub(crate) mod agent_prompt;
pub(crate) use adk_chat::services::automation;
pub use adk_engine::services::agents;
pub use adk_engine::services::api_friction;
pub use adk_engine::services::decision_gate;
pub use adk_runtime::services::agent_protocol;
pub(crate) use adk_runtime::services::agy_acp;
pub use adk_runtime::services::analytics;
pub(crate) use adk_runtime::services::channel_roles;
#[cfg(test)]
pub use adk_runtime::services::claude;
pub(crate) use adk_runtime::services::claude_command;
pub use adk_runtime::services::claude_tui;
pub use adk_runtime::services::cluster;
#[cfg(test)]
pub use adk_runtime::services::codex;
#[cfg(test)]
pub use adk_runtime::services::codex_tui;
pub use adk_runtime::services::cswap;
pub(crate) use adk_runtime::services::dcserver_singleton;
pub mod chat;
pub(crate) mod google_calendar;
pub(crate) mod reminders;
pub use adk_engine::services::discord_config_audit;
pub use adk_engine::services::dispatched_sessions;
pub use adk_engine::services::github_issue_creation;
#[cfg(test)]
pub(crate) use adk_engine::services::hang_forensics;
pub use adk_engine::services::health_diagnostics;
pub(crate) use adk_engine::services::imsg_reply;
pub use adk_engine::services::maintenance;
pub use adk_runtime::services::disk_monitor;
pub use adk_runtime::services::git;
pub(crate) use adk_runtime::services::hosted_admission;
#[cfg(test)]
pub(crate) use adk_runtime::services::hosted_launch;
pub(crate) use adk_runtime::services::image_format;
pub use adk_runtime::services::mcp_config;
pub use adk_runtime::services::memory;
pub use adk_runtime::services::message_outbox;
#[cfg(test)]
pub(crate) use adk_runtime::services::runtime_store;
pub(crate) use adk_runtime::services::tui_input;

pub mod observability {
    #[allow(unused_imports)]
    pub use adk_runtime::services::observability::{
        AgentQualityEvent, InvariantSeverity, InvariantViolation, RecordedTurnCompletion, emit,
        emit_agent_quality_event, emit_intake_latency_spans, emit_relay_delete,
        emit_relay_delete_result, emit_turn_cancelled, emit_turn_finished, events,
        init_observability, record_campaign_node_limit_near, record_cluster_event,
        record_idle_cleanup_preserved, record_invariant_check,
        record_invariant_check_with_severity, record_turn_completion,
        report_relay_signal_threshold_crossings_pg, retention, session_inventory, turn_lifecycle,
    };
    #[cfg(any(test, feature = "test-support"))]
    #[allow(unused_imports)]
    pub use adk_runtime::services::observability::{
        async_test_runtime_lock, emit_fixtures, idle_cleanup_preserved_count,
        lock_env_then_runtime, reset_for_tests, test_runtime_lock,
    };

    #[cfg(test)]
    #[path = "env_runtime_lock_tests.rs"]
    mod test_support;
}
pub use adk_engine::services::onboarding;
pub use adk_engine::services::operator_connectors;
pub use adk_engine::services::project_engine;
#[cfg(test)]
pub use adk_engine::services::queue;
pub use adk_engine::services::routines;
pub(crate) use adk_engine::services::running_binary;
pub use adk_engine::services::session_activity;
pub use adk_engine::services::session_resume;
pub use adk_runtime::services::platform;
pub use adk_runtime::services::process;
pub(crate) use adk_runtime::services::process_boot;
pub use adk_runtime::services::provider;
pub use adk_runtime::services::provider_auth;
pub use adk_runtime::services::provider_auth_profile;
#[cfg(test)]
pub use adk_runtime::services::provider_cli;
pub use adk_runtime::services::provider_hosting;
#[cfg(test)]
pub(crate) use adk_runtime::services::provider_output_guard;
pub use adk_runtime::services::provider_usage;
pub(crate) mod skills_manifest_audit;
pub(crate) use adk_runtime::services::release_source;
pub(crate) use adk_runtime::services::resident_loops;
pub use adk_runtime::services::session_backend;
pub use adk_runtime::services::session_forwarding;
pub use adk_runtime::services::session_host;
pub use adk_runtime::services::settings;
pub use adk_runtime::services::termination_audit;
pub use adk_runtime::services::tmux_common;

#[cfg(test)]
pub use adk_engine::services::turn_cancel_finalizer;
#[cfg(test)]
pub use adk_engine::services::turn_cancel_queue_guard;
#[cfg(test)]
pub use adk_engine::services::turn_lifecycle;
pub use adk_engine::services::turn_orchestrator;
pub use adk_runtime::services::tui_o;
#[cfg(test)]
pub(crate) use adk_runtime::services::tui_prompt_dedupe;
pub(crate) use adk_runtime::services::turn_host;
pub(crate) use adk_runtime::services::turn_summary_line;

#[cfg(test)]
mod provider_output_guard_tests;

pub(crate) use adk_runtime::services::session_identity_metadata;

#[cfg(test)]
mod onboarding_tests {
    use super::chat::agentdesk_config::{
        AgentSetupConfigInput, AgentSetupConfigMutation, ensure_agent_setup_config,
    };
    use super::onboarding::{plan_completion, save_existing_for_test};
    use crate::config::config_path::load_agent_setup_config;

    #[tokio::test(flavor = "current_thread")]
    async fn onboarding_three_bots_share_one_agent_channel_pg() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let mut request = serde_json::json!({
            "token": "first", "provider": "codex", "guild_id": "100",
            "provider_token_2": "second", "provider_provider_2": "claude",
            "provider_token_3": "third", "provider_provider_3": "antigravity",
            "command_token": "command", "template": "solo",
            "channels": [{"role_id":"assistant", "channel_id":"101", "channel_name":"help"}]
        });
        let body: super::onboarding::CompleteBody =
            serde_json::from_value(request.clone()).unwrap();
        let load = || load_agent_setup_config(root.path()).unwrap().0;
        let mut single = body.clone();
        single.provider_provider_2 = None;
        single.provider_token_2 = None;
        single.provider_provider_3 = None;
        single.provider_token_3 = None;
        let (mut existing, path, _) = load_agent_setup_config(root.path()).unwrap();
        existing
            .discord
            .bots
            .entry("provider".into())
            .or_default()
            .provider = single.provider.clone();
        crate::runtime_layout::ensure_credential_layout(root.path()).unwrap();
        let file = crate::runtime_layout::credential_token_path(root.path(), "provider");
        std::fs::write(&file, &single.token).unwrap();
        crate::config::save_to_path(&path, &existing).unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut replacement = single.clone();
        replacement.token = "replacement".into();
        let plan = plan_completion(&load(), &replacement)
            .unwrap_or_else(|_| panic!("invalid replacement"));
        let Err((status, reply)) = save_existing_for_test(&pool, plan).await else {
            panic!("unexpected bot replacement");
        };
        assert_eq!(status.as_u16(), 409);
        assert!(
            serde_json::json!(reply)["error"]
                .as_str()
                .is_some_and(|error| error.contains("Confirm replacement"))
        );
        assert!(std::fs::read(path).unwrap() == before);
        assert!(std::fs::read_to_string(file).unwrap() == single.token);
        let initial = plan_completion(&load(), &single).unwrap_or_else(|_| panic!("invalid setup"));
        save_existing_for_test(&pool, initial)
            .await
            .unwrap_or_else(|_| panic!("initial save failed"));
        assert_eq!(
            super::chat::load_discord_bot_launch_configs(&load()).len(),
            1
        );
        let mut changed = single;
        changed.rerun_policy = Some("replace_existing".into());
        changed.channels[0].channel_id.clear();
        changed.channels[0].channel_name = "another".into();
        let _local = root.set_value("AGENTDESK_DISCORD_API_BASE_URL", "http://127.0.0.1:0");
        let rerun = plan_completion(&load(), &changed).unwrap_or_else(|_| panic!("invalid rerun"));
        assert!(matches!(
            save_existing_for_test(&pool, rerun).await,
            Err((status, _)) if status.as_u16() == 409
        ));
        let plan = plan_completion(&load(), &body).unwrap_or_else(|_| panic!("invalid request"));
        let (_, added) = save_existing_for_test(&pool, plan)
            .await
            .unwrap_or_else(|_| panic!("save failed"));
        assert_eq!(serde_json::json!(added)["channels_created"], 0);
        let mut config = load();
        assert!(config.discord.channel_ai_switch.is_empty());
        let default_launch = super::chat::load_discord_bot_launch_configs(&config);
        assert_eq!(default_launch.len(), 1);
        assert_eq!(default_launch[0].provider.as_str(), "codex");
        config.discord.channel_ai_switch.push("assistant".into());
        let [agent] = config.agents.as_slice() else {
            panic!("expected one agent");
        };
        assert_eq!(
            agent.channels.get("codex").unwrap().channel_id().as_deref(),
            Some("101")
        );
        let launch = super::chat::load_discord_bot_launch_configs(&config);
        assert_eq!(launch.len(), 3, "expected one launch per selected AI bot");
        for (provider, token) in [
            ("codex", "first"),
            ("claude", "second"),
            ("antigravity", "third"),
        ] {
            assert!(
                launch
                    .iter()
                    .any(|bot| bot.provider.as_str() == provider && bot.token == token)
            );
        }
        assert!(config.discord.bots.values().all(|bot| {
            bot.auth
                .allowed_channel_ids
                .as_ref()
                .is_none_or(|ids| ids.is_empty() || ids.contains(&101))
        }));
        assert!(config.agy_acp.enabled);
        let mut moved = body.clone();
        moved.channels[0].channel_id = "102".into();
        let mut swapped = body.clone();
        swapped.provider_token_2 = Some("replacement".into());
        let mut omitted = body.clone();
        omitted.provider_provider_3 = None;
        omitted.provider_token_3 = None;
        for change in [moved, swapped, omitted] {
            let plan = plan_completion(&load(), &change)
                .unwrap_or_else(|_| panic!("invalid reuse request"));
            assert!(matches!(
                save_existing_for_test(&pool, plan).await,
                Err((status, _)) if status.as_u16() == 409
            ));
            let saved = load();
            assert_eq!(saved.agents, config.agents);
            assert!(saved.discord.bots == config.discord.bots);
        }
        let fields = request.as_object_mut().unwrap();
        fields.remove("provider_token_3");
        fields.remove("provider_provider_3");
        request["rerun_policy"] = "replace_existing".into();
        let reduced = serde_json::from_value(request).unwrap();
        let plan = plan_completion(&config, &reduced).unwrap_or_else(|_| panic!("invalid rerun"));
        save_existing_for_test(&pool, plan)
            .await
            .unwrap_or_else(|_| panic!("rerun failed"));
        let mut updated = load();
        updated.discord.channel_ai_switch.push("assistant".into());
        let remaining = super::chat::load_discord_bot_launch_configs(&updated);
        assert_eq!(remaining.len(), 2);
        assert!(
            remaining
                .iter()
                .all(|bot| bot.provider.as_str() != "antigravity")
        );
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn onboarding_channel_check_uses_the_configured_discord_address() {
        use axum::{Json, Router, http::Uri};
        use serde_json::json;
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let _discord = root.set_value("AGENTDESK_DISCORD_API_BASE_URL", &base);
        let _outside = root.set_value("HTTPS_PROXY", "http://127.0.0.1:0");
        let app = Router::new().fallback(|uri: Uri| async move {
            let bot = json!({"id":"300", "username":"helper", "bot":true});
            Json(match uri.path() {
                "/api/v10/guilds/100" => json!({
                    "id":"100", "name":"home", "owner_id":"300", "verification_level":0,
                    "default_message_notifications":0, "explicit_content_filter":0,
                    "roles":[], "emojis":[], "features":[], "mfa_level":0,
                    "system_channel_flags":0, "premium_tier":0, "preferred_locale":"ko",
                    "nsfw_level":0, "stickers":[], "premium_progress_bar_enabled":false
                }),
                "/api/v10/guilds/100/channels" => json!([{
                    "id":"101", "type":0, "guild_id":"100", "name":"help",
                    "position":0, "permission_overwrites":[]
                }]),
                "/api/v10/users/@me" => bot,
                "/api/v10/guilds/100/members/300" => json!({
                    "user":bot, "roles":[], "deaf":false, "mute":false, "flags":0
                }),
                _ => json!(null),
            })
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        super::chat::outbound::install_engine_ports();
        let (channels, _) = adk_runtime::services::discord_http::guild_channel_access(
            100,
            "command",
            &[Some("command")],
            None,
            "denied",
        )
        .await
        .unwrap();
        assert_eq!(channels[0].id, 101);
        assert!(channels[0].use_allowed);
        server.abort();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn web_onboarding_keeps_new_agent_channels_authorized_pg() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let body = serde_json::from_value(serde_json::json!({
            "token": "fixture", "provider": "codex", "guild_id": "100",
            "provider_token_2": "other", "provider_provider_2": "claude",
            "channels": [{"role_id":"assistant", "channel_id":"101", "channel_name":"help"}]
        }))
        .unwrap();
        let save = || async {
            let (config, _, _) = load_agent_setup_config(root.path()).unwrap();
            let plan =
                plan_completion(&config, &body).unwrap_or_else(|_| panic!("invalid web request"));
            save_existing_for_test(&pool, plan)
                .await
                .unwrap_or_else(|_| panic!("web save failed"));
            load_agent_setup_config(root.path()).unwrap()
        };
        let (mut config, path, _) = save().await;
        assert!(
            config
                .discord
                .bots
                .values()
                .all(|bot| bot.auth.allowed_channel_ids.is_none())
        );
        let input = AgentSetupConfigInput {
            agent_id: "developer".into(),
            provider: "codex".into(),
            channel_id: "202".into(),
            prompt_file: "developer.md".into(),
            workspace: "workspaces/developer".into(),
            display: None,
        };
        assert_eq!(
            ensure_agent_setup_config(&mut config, &input),
            AgentSetupConfigMutation::Created
        );
        assert_eq!(
            config.discord.bots["provider"].auth.allowed_channel_ids,
            None
        );
        config
            .discord
            .bots
            .get_mut("provider")
            .unwrap()
            .auth
            .allowed_channel_ids = Some(vec![303]);
        config
            .discord
            .bots
            .get_mut("provider_2")
            .unwrap()
            .auth
            .allowed_channel_ids = Some(vec![]);
        crate::config::save_to_path(&path, &config).unwrap();
        let (saved, _, _) = save().await;
        assert_eq!(
            saved.discord.bots["provider"].auth.allowed_channel_ids,
            Some(vec![101, 303])
        );
        assert_eq!(
            saved.discord.bots["provider_2"].auth.allowed_channel_ids,
            Some(vec![])
        );
        pool.close().await;
        fixture.drop().await;
    }
}
