use super::session_override_cluster_characterization_tests::test_rt as runtime;
use super::*;
use crate::config::{TestEnvVarGuard, TestRuntimeRootGuard};
use crate::services::discord::{
    SharedData, make_shared_data_for_tests, settings::direct_role_binding,
};
use std::path::Path;

const TOKEN: &str = "effort-fixture-token";
const ASTRA: &str = "gpt-6-astra";
const SOL: &str = "gpt-6.1-sol";
const LUNA: &str = "gpt-6-luna";

fn fixture(check: impl FnOnce(&Arc<SharedData>, serenity::ChannelId, &Path)) {
    let _hosting = crate::services::provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = TestRuntimeRootGuard::new();
    let set = TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _config = set("AGENTDESK_CONFIG", &root.path().join("effort-fixture.yaml"));
    let home = root.path().join("codex");
    std::fs::create_dir_all(&home).unwrap();
    let _home = set("CODEX_HOME", &home);
    let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
    std::fs::write(home.join("models_cache.json"), serde_json::to_vec(&serde_json::json!({
        "models": [
            {"slug": ASTRA, "display_name": "Astra", "visibility": "list",
             "supported_reasoning_levels": [{"effort":"low"},{"effort":"high"},{"effort":"max"},{"effort":"ultra"}]},
            {"slug": SOL, "display_name": "Sol", "visibility": "list",
             "supported_reasoning_levels": [{"effort":"low"},{"effort":"high"},{"effort":"max"},{"effort":"ultra"}]},
            {"slug": "gpt-5.5", "display_name": "Old", "visibility": "list",
             "supported_reasoning_levels": [{"effort":"low"},{"effort":"high"},{"effort":"xhigh"}]},
            {"slug": LUNA, "display_name": "Luna", "visibility": "list",
             "supported_reasoning_levels": [{"effort":"low"},{"effort":"high"},{"effort":"max"}]}
        ]
    })).unwrap()).unwrap();
    let _restore =
        crate::services::discord::health::test_support::HostingConfig::tui(&["claude", "codex"]);
    let shared = make_shared_data_for_tests();
    check(&shared, serenity::ChannelId::new(8109101), &home);
}

fn on_hosted(channel: serenity::ChannelId) -> impl Sized {
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    (crate::config::session_hosts::force_for_test(
        Some(&local),
        &[(channel.get(), &local)],
    ),)
}

fn codex_channel(channel: serenity::ChannelId, model: &str, effort: &str) {
    let yaml = format!(
        "server: {{}}\nagents:\n  - id: lane\n    name: Lane\n    provider: codex\n    channels:\n      codex: {{id: '{channel}', model: {model}, reasoning_effort: {effort}}}\n"
    );
    std::fs::write(crate::config::resolved_config_path(), yaml).unwrap();
}

#[test]
fn codex_effort_persists_and_restores_on_its_channel() {
    fixture(|shared, channel, _| {
        let _hosted = on_hosted(channel);
        codex_channel(channel, LUNA, "low");
        runtime().block_on(async {
            let provider = ProviderKind::Codex;
            assert!(
                update_channel_model_override(
                    shared,
                    TOKEN,
                    channel,
                    &provider,
                    Some(ASTRA.into())
                )
                .await
                .unwrap()
                .is_some()
            );
            assert_eq!(
                resolve_model_for_turn(shared, channel, &provider)
                    .await
                    .as_deref(),
                Some(ASTRA)
            );
            assert!(
                update_channel_effort(shared, TOKEN, channel, &ProviderKind::Codex, "ultra")
                    .await
                    .unwrap()
            );
            let stored = crate::services::discord::settings::load_bot_settings(TOKEN);
            assert_eq!(
                stored
                    .channel_effort_levels
                    .get(&channel.to_string())
                    .map(String::as_str),
                Some("ultra")
            );
            assert_eq!(
                channel_model_and_effort(shared, &ProviderKind::Codex, channel)
                    .await
                    .1
                    .as_deref(),
                Some("ultra")
            );
            assert!(
                !update_channel_effort(shared, TOKEN, channel, &ProviderKind::Codex, "ultra")
                    .await
                    .unwrap()
            );
            assert!(
                update_channel_effort(shared, TOKEN, channel, &ProviderKind::Codex, "high")
                    .await
                    .unwrap()
            );
            assert_eq!(
                channel_model_and_effort(shared, &ProviderKind::Codex, channel)
                    .await
                    .1
                    .as_deref(),
                Some("high")
            );
        })
    });
}

#[cfg(unix)]
#[test]
fn hosted_claude_offers_and_saves_ultra_for_a_supported_model() {
    use crate::services::claude::capability_probe::tests::{answer, stand_in};
    use crate::services::discord::host_defer_gate::tests::map_channel;

    fixture(|shared, channel, home| {
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        let _hosts =
            crate::config::session_hosts::force_for_test(Some(&local), &[(channel.get(), &local)]);
        let command = tempfile::tempdir().unwrap();
        let cli = stand_in(command.path(), &answer(true, true, true));
        let _bin =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &cli);
        runtime().block_on(async {
            let provider = ProviderKind::Claude;
            map_channel(shared, channel, "hosted-ultra").await;
            shared
                .core
                .lock()
                .await
                .sessions
                .get_mut(&channel)
                .unwrap()
                .current_path = Some(home.display().to_string());
            let choose =
                |model| update_channel_model_override(shared, TOKEN, channel, &provider, model);
            choose(Some("claude-opus-4-8".into()))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                effort_entry_choices(shared, &provider, channel, "u").await,
                ["ultra"]
            );
            let notice = super::super::tui_passthrough::effort_save_notice;
            let saved = notice(shared, TOKEN, channel, &provider, "ultra").await;
            assert!(
                saved.contains("다음 Claude TUI 기동부터 적용합니다"),
                "{saved}"
            );
            assert_eq!(
                channel_model_and_effort(shared, &provider, channel)
                    .await
                    .1
                    .as_deref(),
                Some("ultra")
            );

            std::fs::write(command.path().join("answer"), answer(true, false, false)).unwrap();
            assert!(choose(Some("claude-sonnet-4-6".into())).await.is_err());
            assert!(choose(None).await.unwrap().unwrap().effort_reset);
            assert_eq!(
                channel_model_and_effort(shared, &provider, channel).await,
                (None, None)
            );
            choose(Some("claude-sonnet-4-6".into()))
                .await
                .unwrap()
                .unwrap();
            assert!(
                effort_entry_choices(shared, &provider, channel, "u")
                    .await
                    .is_empty()
            );
            assert!(
                validate_effort_entry(shared, &provider, channel, "ultra")
                    .await
                    .is_err()
            );
        });
    });
}

#[test]
fn a_launch_drops_a_saved_level_the_current_model_lacks() {
    fixture(|shared, channel, _| {
        let _hosted = on_hosted(channel);
        runtime().block_on(async {
            let codex = ProviderKind::Codex;
            let model = |slug: &str| {
                shared
                    .overrides
                    .model_overrides
                    .insert(channel, slug.into());
            };
            model(ASTRA);
            assert!(
                update_channel_effort(shared, TOKEN, channel, &codex, "ultra")
                    .await
                    .unwrap()
            );
            let launched = || async { channel_model_and_effort(shared, &codex, channel).await.1 };
            assert_eq!(launched().await.as_deref(), Some("ultra"));
            model(LUNA);
            assert_eq!(
                launched().await,
                None,
                "luna lists its levels without ultra"
            );
            codex_channel(channel, LUNA, "low");
            assert_eq!(launched().await.as_deref(), Some("low"));
            model("unlisted-model");
            assert_eq!(launched().await.as_deref(), Some("ultra"));
            model(ASTRA);
            assert_eq!(launched().await.as_deref(), Some("ultra"));
            let key = channel.to_string();
            let saved = shared.settings.read().await;
            let level = saved.channel_effort_levels.get(&key);
            assert_eq!(level.map(String::as_str), Some("ultra"));
        })
    });
}

#[test]
fn a_thread_launches_with_its_own_then_its_parents_then_the_yaml_model_and_effort() {
    fixture(|shared, parent, _| {
        let thread = serenity::ChannelId::new(8109111);
        let _hosted = on_hosted(thread);
        crate::services::channel_roles::config_projection::remember_thread_parent(thread, parent);
        codex_channel(parent, LUNA, "low");
        runtime().block_on(async {
            let provider = ProviderKind::Codex;
            let fast =
                |id, enabled| update_channel_fast_mode(shared, TOKEN, id, &provider, enabled, id);
            let binding = direct_role_binding(parent, None);
            let launched = || async {
                let turn = turn_launch_settings(shared, thread, binding.as_ref()).await;
                let turn = turn.model_and_effort(&provider).await;
                let shown = channel_model_and_effort(shared, &provider, thread).await;
                assert_eq!(turn, shown, "a turn launches with what /model shows");
                (turn.0.unwrap(), turn.1.unwrap())
            };
            assert_eq!(launched().await, (LUNA.into(), "low".into()));
            assert!(
                validate_effort_entry(shared, &provider, thread, "ultra")
                    .await
                    .is_err()
            );

            {
                let _parent = on_hosted(parent);
                assert!(fast(parent, true).await.unwrap());
                update_channel_model_override(shared, TOKEN, parent, &provider, Some(ASTRA.into()))
                    .await
                    .unwrap()
                    .unwrap();
                update_channel_effort(shared, TOKEN, parent, &provider, "ultra")
                    .await
                    .unwrap();
            }
            assert_eq!(launched().await, (ASTRA.into(), "ultra".into()));
            assert_eq!(channel_fast_mode_setting(shared, thread).await, Some(true));
            assert!(fast(thread, false).await.unwrap());
            assert_eq!(channel_fast_mode_setting(shared, thread).await, Some(false));
            assert_eq!(channel_fast_mode_setting(shared, parent).await, Some(true));
            let picker = effective_model_snapshot(shared, thread).await;
            assert_eq!(picker.override_model, None);
            assert_eq!(picker.default_model, ASTRA);
            assert_eq!(
                validate_effort_entry(shared, &provider, thread, "ultra").await,
                Ok("ultra")
            );

            update_channel_model_override(shared, TOKEN, thread, &provider, Some(SOL.into()))
                .await
                .unwrap()
                .unwrap();
            update_channel_effort(shared, TOKEN, thread, &provider, "high")
                .await
                .unwrap();
            assert_eq!(launched().await, (SOL.into(), "high".into()));
            update_channel_effort(shared, TOKEN, thread, &provider, "기본값")
                .await
                .unwrap();
            assert_eq!(launched().await, (SOL.into(), "ultra".into()));
            update_channel_model_override(shared, TOKEN, thread, &provider, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(launched().await, (ASTRA.into(), "ultra".into()));
            let path = crate::config::resolved_config_path();
            let yaml = std::fs::read_to_string(&path).unwrap();
            let stopped = yaml.replace("model:", "thread_inherit: false, model:");
            std::fs::write(&path, stopped).unwrap();
            let unbound = serenity::ChannelId::new(8109112);
            assert_eq!(
                channel_model_and_effort(shared, &provider, thread).await,
                channel_model_and_effort(shared, &provider, unbound).await
            );
        })
    });
}

#[test]
fn default_settings_round_trip_without_a_session() {
    for (provider, chosen) in [
        (ProviderKind::Codex, ASTRA),
        (ProviderKind::Claude, "claude-opus-4-8"),
        (ProviderKind::Antigravity, "gemini-pro"),
    ] {
        fixture(|shared, channel, home| {
            let _hosted = on_hosted(channel);
            std::fs::write(home.join("config.toml"), "model_reasoning_effort = 'low'").unwrap();
            runtime().block_on(async {
                shared
                    .settings
                    .read()
                    .await
                    .try_save_bot_settings(TOKEN)
                    .unwrap();
                let file = || {
                    std::fs::read(
                        crate::services::discord::runtime_store::bot_settings_path().unwrap(),
                    )
                    .unwrap()
                };
                let initial = file();
                let launch = || channel_model_and_effort(shared, &provider, channel);
                let before = launch().await;
                let model =
                    |next| update_channel_model_override(shared, TOKEN, channel, &provider, next);
                let effort = async |value: &str| {
                    let level = validate_effort_entry(shared, &provider, channel, value)
                        .await
                        .unwrap();
                    assert!(
                        update_channel_effort(shared, TOKEN, channel, &provider, level)
                            .await
                            .unwrap()
                    );
                };
                effort("high").await;
                assert_eq!(launch().await, (None, Some("high".into())));
                model(Some(chosen.into())).await.unwrap().unwrap();
                assert_eq!(launch().await, (Some(chosen.into()), Some("high".into())));
                assert!(!model(None).await.unwrap().unwrap().effort_reset);
                assert_eq!(launch().await, (None, Some("high".into())));
                model(Some(chosen.into())).await.unwrap().unwrap();
                if provider == ProviderKind::Claude {
                    let notice = super::super::tui_passthrough::effort_save_notice(
                        shared,
                        TOKEN,
                        channel,
                        &provider,
                        "기본값",
                    )
                    .await;
                    assert!(notice.contains("다음 세션부터"), "{notice}");
                } else {
                    effort("기본값").await;
                }
                assert_eq!(launch().await, (Some(chosen.into()), None));
                assert!(!model(None).await.unwrap().unwrap().effort_reset);
                assert_eq!(launch().await, before);
                assert_eq!(file(), initial);
            });
        });
    }
}
