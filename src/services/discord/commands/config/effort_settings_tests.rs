use super::session_override_cluster_characterization_tests::test_rt as runtime;
use super::*;
use crate::config::{TestEnvVarGuard, TestRuntimeRootGuard};
use crate::domain::ids::ChannelId;
use crate::services::chat::actions::config_channel::current_working_dir;
use crate::services::chat::actions::effort::{
    channel_model_and_effort, effort_entry_choices, update_channel_effort, validate_effort_entry,
};
use crate::services::chat::actions::provider_settings::{
    update_channel_fast_mode, update_channel_model_override,
};
use crate::services::chat::discord_fixture::make_shared_data_for_tests;
use crate::services::chat::models::launch::{
    channel_effort_level, effective_model_snapshot, resolve_model_for_turn, turn_launch_settings,
};
use crate::services::chat::settings::{SettingsChannel, resolve_role_binding};
use crate::services::chat::{SharedData, settings::direct_role_binding};
use std::path::Path;
use std::time::{Duration, Instant};

const TOKEN: &str = "effort-fixture-token";
const ASTRA: &str = "gpt-6-astra";
const SOL: &str = "gpt-6.1-sol";
const LUNA: &str = "gpt-6-luna";

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn last_session_path_uses_scoped_pool_without_bridge_pg() {
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::host_defer_gate::tests::map_channel;
    use crate::services::chat::local_api::with_scoped_for_tests;

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let public = db.connect_and_migrate().await;
    let local = db.connect_and_migrate_with_max_connections(1).await;
    let shared = make_shared_data_for_tests_with_storage(Some(public.clone()));
    let fallback = make_shared_data_for_tests_with_storage(Some(local.clone()));
    let [path, missing, blank, stale] = [819101, 819102, 819103, 819104].map(ChannelId::new);
    let key = |channel: ChannelId| {
        format!(
            "discord:last_session:{}:{}",
            shared.token_hash,
            channel.get()
        )
    };
    sqlx::query(
        "INSERT INTO public.kv_meta (key, value)
         VALUES ($1, '/public'), ($2, '/public'), ($3, '/public'), ($4, '/public')",
    )
    .bind(key(path))
    .bind(key(missing))
    .bind(key(blank))
    .bind(key(stale))
    .execute(&public)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TEMP TABLE kv_meta AS
         SELECT key, setting_name, scope_key, paths.value, paths.expires_at
         FROM public.kv_meta
         JOIN (VALUES ($1, ' /local ', NULL), ($2, '   ', NULL), ($3, '/stale', NOW()))
             AS paths(key, value, expires_at) USING (key)",
    )
    .bind(key(path))
    .bind(key(blank))
    .bind(key(stale))
    .execute(&local)
    .await
    .unwrap();

    let read = |channel| {
        with_scoped_for_tests(
            0,
            Some(local.clone()),
            current_working_dir(&shared, channel),
        )
    };
    let unscoped = with_scoped_for_tests(0, None, current_working_dir(&shared, path)).await;
    let scoped = read(path).await;
    let absent = [read(missing).await, read(blank).await, read(stale).await];
    let explicit = with_scoped_for_tests(0, None, current_working_dir(&fallback, stale)).await;
    let expired = {
        let _deadline =
            crate::utils::bridge_deadline::ScopedBridgeDeadline::install(Instant::now());
        read(path).await
    };
    map_channel(&shared, path, "saved-path").await;
    shared
        .core
        .lock()
        .await
        .sessions
        .get_mut(&path)
        .unwrap()
        .current_path = Some("/memory".into());
    let memory = read(path).await;
    local.close().await;
    public.close().await;
    db.drop().await;

    assert_eq!(unscoped.as_deref(), Some("/public"));
    assert_eq!(scoped.as_deref(), Some(" /local "));
    assert_eq!(absent, [None, None, None]);
    assert_eq!(explicit.as_deref(), Some("/stale"));
    assert_eq!(expired, None);
    assert_eq!(memory.as_deref(), Some("/memory"));
}

fn fixture(provider: ProviderKind, check: impl FnOnce(&Arc<SharedData>, ChannelId, &Path)) {
    let _hosting = crate::services::provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = TestRuntimeRootGuard::with_env_lock();
    let set = TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _config = set("AGENTDESK_CONFIG", &root.path().join("effort-fixture.yaml"));
    let home = root.path().join("codex");
    std::fs::create_dir_all(&home).unwrap();
    let _home = set("CODEX_HOME", &home);
    let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
    std::fs::write(home.join("models_cache.json"), serde_json::to_vec(&serde_json::json!({
        "models": [
            {"slug": ASTRA, "display_name": "Astra", "visibility": "list", "service_tiers": [{"id": "priority"}],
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
        crate::services::chat::status::test_support::HostingConfig::tui(&["claude", "codex"]);
    let mut shared = make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().provider = provider;
    check(&shared, ChannelId::new(8109101), &home);
}

fn on_hosted(channel: ChannelId) -> impl Sized {
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    (
        crate::config::session_hosts::force_for_test(Some(&local), &[(channel.get(), &local)])
            .with_screen(),
    )
}

#[test]
fn capability_false_or_unknown_has_zero_save_stop() {
    fixture(ProviderKind::Claude, |shared, channel, home| {
        let _hosted = on_hosted(channel);
        runtime().block_on(async {
            for (provider, model) in [
                (ProviderKind::Claude, "claude-opus-4-8"),
                (ProviderKind::Codex, LUNA),
                (ProviderKind::Codex, "unlisted-model"),
            ] {
                shared
                    .overrides
                    .model_overrides
                    .insert(channel, model.into());
                let result =
                    update_channel_effort(shared, TOKEN, channel, &provider, "ultra").await;
                assert!(result.is_err(), "{provider:?}/{model}: {result:?}");
                let settings = shared.settings.read().await;
                assert!(
                    !settings
                        .channel_effort_levels
                        .contains_key(&channel.to_string())
                );
                assert!(
                    !settings
                        .channel_relaunch_pending
                        .contains(&channel.to_string())
                );
            }
            assert!(
                !crate::services::chat::runtime_store::bot_settings_path()
                    .unwrap()
                    .exists()
            );
            assert!(home.join("models_cache.json").is_file());
        })
    });
}

#[test]
fn codex_fast_requires_advertised_priority_and_launch_requests_the_selected_tier() {
    use crate::services::chat::actions::fast_mode_save::fast_save_notice;
    use crate::services::codex::{CodexLaunchOptions, tui_option_args};

    fixture(ProviderKind::Codex, |shared, channel, home| {
        let _hosted = on_hosted(channel);
        codex_channel(channel, LUNA, "low");
        std::fs::write(
            home.join("models_cache.json"),
            serde_json::json!({"models": [
                {"slug": ASTRA, "service_tiers": []},
                {"slug": LUNA, "service_tiers": [{"id": "priority"}]},
                {"slug": SOL},
                {"slug": "malformed", "service_tiers": [{}]}
            ]})
            .to_string(),
        )
        .unwrap();
        runtime().block_on(async {
            let provider = ProviderKind::Codex;
            let toggle =
                || fast_save_notice(shared, TOKEN, (42, channel), &provider, async { channel });
            for (model, notice) in [
                (ASTRA, "이 모델에서는 빠른 모드를 켤 수 없어요."),
                (SOL, "현재 모델의 빠른 모드 지원 여부를 확인하지 못했어요."),
                (
                    "absent",
                    "현재 모델의 빠른 모드 지원 여부를 확인하지 못했어요.",
                ),
                (
                    "malformed",
                    "현재 모델의 빠른 모드 지원 여부를 확인하지 못했어요.",
                ),
            ] {
                shared
                    .overrides
                    .model_overrides
                    .insert(channel, model.into());
                assert_eq!(toggle().await.unwrap(), notice);
                assert_eq!(shared.channel_fast_mode_setting(channel).await, None);
                assert!(
                    !crate::services::chat::runtime_store::bot_settings_path()
                        .unwrap()
                        .exists()
                );
            }
            shared
                .overrides
                .model_overrides
                .insert(channel, LUNA.into());
            assert!(toggle().await.unwrap().contains("저장했어요."));
            assert_eq!(shared.channel_fast_mode_setting(channel).await, Some(true));
            std::fs::remove_file(home.join("models_cache.json")).unwrap();
            assert!(toggle().await.unwrap().contains("저장했어요."));
            assert_eq!(shared.channel_fast_mode_setting(channel).await, Some(false));
        });

        for (fast, tier) in [
            (Some(true), Some("fast")),
            (Some(false), Some("default")),
            (None, None),
        ] {
            let options = CodexLaunchOptions::new("fixture")
                .with_model(Some(LUNA))
                .with_fast_mode_enabled(fast);
            let resumed = options
                .clone()
                .with_resume_session_id(Some("fixture-session"));
            for (options, resume) in [(options, false), (resumed, true)] {
                let args = tui_option_args(&options, false);
                assert_eq!(args.first().map(String::as_str) == Some("resume"), resume);
                let found = args
                    .windows(2)
                    .find(|pair| pair[0] == "-c" && pair[1].starts_with("service_tier="));
                assert_eq!(
                    found.map(|pair| pair[1].clone()),
                    tier.map(|tier| format!("service_tier={tier:?}"))
                );
                let feature = args
                    .windows(2)
                    .find(|pair| pair[0] == "-c" && pair[1].starts_with("features.fast_mode="));
                assert_eq!(
                    feature.map(|pair| pair[1].clone()),
                    (fast == Some(true)).then(|| "features.fast_mode=true".to_string())
                );
            }
        }
    });
}

fn codex_channel(channel: ChannelId, model: &str, effort: &str) {
    let yaml = format!(
        "server: {{}}\nagents:\n  - id: lane\n    name: Lane\n    provider: codex\n    channels:\n      codex: {{id: '{channel}', model: {model}, reasoning_effort: {effort}}}\n"
    );
    std::fs::write(crate::config::resolved_config_path(), yaml).unwrap();
}

#[test]
fn codex_channel_yaml_effort_reaches_launch_without_a_saved_level() {
    use crate::services::codex::{CodexLaunchOptions, tui_option_args};

    fixture(ProviderKind::Codex, |shared, channel, _| {
        codex_channel(channel, LUNA, "low");
        runtime().block_on(async {
            let provider = ProviderKind::Codex;
            let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
            let binding = direct_role_binding(channel, None);
            let launch = turn_launch_settings(shared, channel, binding.as_ref()).await;
            let model = launch.model_for_turn(&provider);
            codex_channel(channel, ASTRA, "ultra");
            let reload = crate::config_live_reload::reload_from_path(
                &crate::config::resolved_config_path(),
                crate::services::tui_o::channel_policy::writer_boot,
            );
            assert!(
                matches!(
                    reload,
                    crate::config_live_reload::ReloadOutcome::Applied { .. }
                ),
                "{reload:?}"
            );
            let effort = channel_effort_level(launch, &provider, model.as_deref()).await;
            assert_eq!(
                channel_model_and_effort(shared, &provider, channel).await,
                (Some(ASTRA.into()), Some("ultra".into()))
            );
            let options = CodexLaunchOptions::new("hello")
                .with_model(model.as_deref())
                .with_reasoning_effort(effort.as_deref());
            let args = tui_option_args(&options, false);
            assert!(args.windows(2).any(|pair| pair == ["-m", LUNA]), "{args:?}");
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["-c", "model_reasoning_effort=\"low\""]),
                "{args:?}"
            );
        })
    });
}

#[test]
fn e2e_codex_launch_uses_yaml_instead_of_persisted_model_and_effort() {
    use crate::services::chat::e2e_control::TestControlGuard;

    fixture(ProviderKind::Codex, |shared, channel, _| {
        let _hosted = on_hosted(channel);
        let _ordinary = TestControlGuard::set(false, []);
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        codex_channel(channel, LUNA, "low");
        let (config, _) = crate::config::config_path::load_runtime_config_file().unwrap();
        crate::config_live_reload::install(config);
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
            assert!(
                update_channel_effort(shared, TOKEN, channel, &provider, "ultra")
                    .await
                    .unwrap()
            );
            let saved = crate::services::chat::settings::load_bot_settings(TOKEN);
            let key = channel.to_string();
            assert_eq!(
                saved.channel_model_overrides.get(&key).map(String::as_str),
                Some(ASTRA)
            );
            assert_eq!(
                saved.channel_effort_levels.get(&key).map(String::as_str),
                Some("ultra")
            );

            let binding = direct_role_binding(channel, None).unwrap();
            let launch = || async {
                turn_launch_settings(shared, channel, Some(&binding))
                    .await
                    .model_and_effort(&provider)
                    .await
            };
            assert_eq!(launch().await, (Some(ASTRA.into()), Some("ultra".into())));
            {
                let _e2e = TestControlGuard::set(true, [channel.get()]);
                assert_eq!(launch().await, (Some(LUNA.into()), Some("low".into())));
            }
            assert_eq!(launch().await, (Some(ASTRA.into()), Some("ultra".into())));
        });
    });
}

#[test]
fn codex_effort_persists_and_restores_on_its_channel() {
    fixture(ProviderKind::Codex, |shared, channel, _| {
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
            let stored = crate::services::chat::settings::load_bot_settings(TOKEN);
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
    use crate::services::chat::host_defer_gate::tests::map_channel;
    use crate::services::claude::capability_probe::tests::{answer, stand_in};

    fixture(ProviderKind::Claude, |shared, channel, home| {
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        let _hosts =
            crate::config::session_hosts::force_for_test(Some(&local), &[(channel.get(), &local)])
                .with_screen();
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
            let notice = crate::services::chat::actions::tui_effort::effort_save_notice;
            let saved = notice(shared, TOKEN, channel, &provider, "ultra").await;
            assert!(
                saved.contains("다음에 Claude TUI를 시작할 때 적용돼요."),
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
fn invalid_raw_effort_cannot_be_saved_or_promoted() {
    fixture(ProviderKind::Claude, |shared, channel, _| {
        runtime().block_on(async {
            for raw in ["ultracode", "ULTRA", "invalid"] {
                assert!(
                    update_channel_effort(shared, TOKEN, channel, &ProviderKind::Claude, raw)
                        .await
                        .is_err(),
                    "{raw}"
                );
                assert!(
                    !shared
                        .settings
                        .read()
                        .await
                        .channel_effort_levels
                        .contains_key(&channel.to_string())
                );
            }
        })
    });
}

#[test]
fn ultra_saved_model_change_rejects_unsupported_model() {
    for (level, model, supported) in [
        ("ultra", LUNA, false),
        ("ultra", SOL, true),
        ("max", "gpt-5.5", false),
        ("high", "gpt-5.5", true),
    ] {
        fixture(ProviderKind::Codex, |shared, channel, _| {
            runtime().block_on(async {
                let key = channel.to_string();
                shared
                    .overrides
                    .model_overrides
                    .insert(channel, ASTRA.into());
                shared
                    .settings
                    .write()
                    .await
                    .channel_effort_levels
                    .insert(key.clone(), level.into());
                let result = update_channel_model_override(
                    shared,
                    TOKEN,
                    channel,
                    &ProviderKind::Codex,
                    Some(model.into()),
                )
                .await;
                if supported {
                    assert!(result.unwrap().is_some(), "{level} on {model}");
                } else {
                    let error = result.expect_err("unsupported effort must prevent a model change");
                    if level == "ultra" {
                        assert!(error.to_string().contains("ultra"));
                    }
                }
                assert_eq!(
                    shared
                        .overrides
                        .model_overrides
                        .get(&channel)
                        .unwrap()
                        .as_str(),
                    if supported { model } else { ASTRA },
                    "{level} on {model}",
                );
                let settings = shared.settings.read().await;
                assert_eq!(settings.channel_effort_levels[&key], level);
                if level == "ultra" {
                    assert!(!settings.channel_relaunch_pending.contains(&key));
                    if !supported {
                        assert!(!settings.channel_model_overrides.contains_key(&key));
                    }
                }
                let saved = crate::services::chat::settings::load_bot_settings(TOKEN);
                assert_eq!(
                    saved.channel_model_overrides.get(&key).map(String::as_str),
                    supported.then_some(model)
                );
            })
        });
    }
}

#[test]
fn effort_rechecks_the_role_after_waiting_for_settings() {
    fixture(ProviderKind::Codex, |shared, channel, _| {
        let _hosted = on_hosted(channel);
        runtime().block_on(async {
            codex_channel(channel, ASTRA, "ultra");
            let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
            assert_eq!(
                resolve_role_binding(&SettingsChannel::of(channel, None))
                    .unwrap()
                    .model
                    .as_deref(),
                Some(ASTRA)
            );
            let lock = shared.settings.write().await;
            let change =
                update_channel_effort(shared, TOKEN, channel, &ProviderKind::Codex, "ultra");
            tokio::pin!(change);
            let pending = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(std::future::Future::poll(change.as_mut(), cx).is_pending())
            })
            .await;
            assert!(pending, "the settings writer must be waiting for its lock");
            codex_channel(channel, LUNA, "low");
            let reload = crate::config_live_reload::reload_from_path(
                &crate::config::resolved_config_path(),
                crate::services::tui_o::channel_policy::writer_boot,
            );
            assert!(
                matches!(
                    reload,
                    crate::config_live_reload::ReloadOutcome::Applied { .. }
                ),
                "{reload:?}"
            );
            assert_eq!(
                resolve_role_binding(&SettingsChannel::of(channel, None))
                    .unwrap()
                    .model
                    .as_deref(),
                Some(LUNA)
            );
            drop(lock);
            assert!(
                change.await.is_err(),
                "the current Luna role must reject ultra"
            );
            assert!(
                !shared
                    .settings
                    .read()
                    .await
                    .channel_effort_levels
                    .contains_key(&channel.to_string())
            );
            let saved = crate::services::chat::settings::load_bot_settings(TOKEN);
            assert!(saved.channel_effort_levels.is_empty());
        })
    });
}

#[test]
fn a_launch_drops_a_saved_level_the_current_model_lacks() {
    fixture(ProviderKind::Codex, |shared, channel, _| {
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

#[cfg(unix)]
#[test]
fn a_bound_codex_thread_under_a_hosted_parent_accepts_effort_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    fixture(ProviderKind::Claude, |_, _, _| {
        runtime().block_on(async {
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let shared =
                crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                    Some(pool.clone()),
                );
            let (parent, thread, tmux) = (8_118_490, 8_118_491, "AgentDesk-codex-s2a1-effort");
            let node =
                crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
            let hosts = [(parent, node.as_str())];
            let rig = crate::services::session_host::session_fixture_tests::SessionFixture::start();
            let _hosts = crate::config::session_hosts::force_at_for_test(
                Some(&node),
                &hosts,
                rig.socket(),
                None,
            );
            let _thread = force_relation_for_test(thread, Relation::Child { parent });
            let mut owner = test_support::owner(&thread.to_string());
            (owner.provider, owner.logical_key) = ("codex".into(), tmux.into());
            (owner.discord_token_hash, owner.owner_node) =
                (shared.token_hash.clone(), node.clone());
            owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
            let mut bound = test_support::record(&owner, "nonce-effort", HostedState::Bound);
            let mut expected = rig.expected(&bound.execution_nonce);
            expected.binding_provider = "codex".into();
            bound.expected = Some(expected);
            let at = bound.location.as_mut().unwrap();
            (at.execution_node, at.endpoint_config_key) =
                (node.clone(), format!("{node}-endpoint"));
            at.host = rig.core.kind().as_str().into();
            at.named_session = crate::domain::provider::naming::build_hosted_session_name(thread);
            at.pane_id = crate::services::session_host::session_fixture_tests::PANE.into();
            at.socket_addr = rig.socket().display().to_string();
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                       discord_token_hash, channel_id, hosted_execution)
                 VALUES ($1, 'codex', 'idle', 'discord_channel', $2, $3, $4)",
            )
            .bind(
                crate::services::chat::adk_session::build_namespaced_session_key(
                    &shared.token_hash,
                    &ProviderKind::Codex,
                    tmux,
                ),
            )
            .bind(&shared.token_hash)
            .bind(thread.to_string())
            .bind(test_support::wire(&bound))
            .execute(&pool)
            .await
            .unwrap();
            let (codex, channel) = (ProviderKind::Codex, ChannelId::new(thread));
            shared
                .overrides
                .model_overrides
                .insert(channel, ASTRA.into());

            let level = validate_effort_entry(&shared, &codex, channel, "ultra")
                .await
                .unwrap();
            assert_eq!(level, "ultra");
            assert!(
                update_channel_effort(&shared, TOKEN, channel, &codex, level)
                    .await
                    .unwrap()
            );
            assert!(
                shared
                    .settings
                    .read()
                    .await
                    .channel_effort_levels
                    .contains_key(&thread.to_string())
            );
            pool.close().await;
            db.drop().await;
        })
    });
}

#[test]
fn a_thread_launches_with_its_own_then_its_parents_then_the_yaml_model_and_effort() {
    use crate::services::chat::e2e_control::TestControlGuard;

    fixture(ProviderKind::Codex, |shared, parent, _| {
        let thread = ChannelId::new(8109111);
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
            assert_eq!(shared.channel_fast_mode_setting(thread).await, Some(true));
            assert!(fast(thread, false).await.unwrap());
            assert_eq!(shared.channel_fast_mode_setting(thread).await, Some(false));
            assert_eq!(shared.channel_fast_mode_setting(parent).await, Some(true));
            let picker = effective_model_snapshot(shared, thread).await;
            assert_eq!(picker.override_model, None);
            assert_eq!(picker.default_model, ASTRA);
            assert_eq!(
                validate_effort_entry(shared, &provider, thread, "ultra").await,
                Ok("ultra")
            );

            let pick =
                |model| update_channel_model_override(shared, TOKEN, thread, &provider, model);
            let think = |level| update_channel_effort(shared, TOKEN, thread, &provider, level);
            for (e2e, model, effort) in [(true, LUNA, "low"), (false, ASTRA, "ultra")] {
                let _control = TestControlGuard::set(e2e, e2e.then_some(parent.get()));
                assert_eq!(launched().await, (model.into(), effort.into()));
                pick(Some(SOL.into())).await.unwrap().unwrap();
                think("high").await.unwrap();
                assert_eq!(launched().await, (SOL.into(), "high".into()));
                think("기본값").await.unwrap();
                assert_eq!(launched().await, (SOL.into(), effort.into()));
                pick(None).await.unwrap().unwrap();
                assert_eq!(launched().await, (model.into(), effort.into()));
            }
            let path = crate::config::resolved_config_path();
            let yaml = std::fs::read_to_string(&path).unwrap();
            let stopped = yaml.replace("model:", "thread_inherit: false, model:");
            std::fs::write(&path, stopped).unwrap();
            let unbound = ChannelId::new(8109112);
            assert_eq!(
                channel_model_and_effort(shared, &provider, thread).await,
                channel_model_and_effort(shared, &provider, unbound).await
            );
        })
    });
}

#[cfg(unix)]
#[test]
fn a_thread_takes_the_settings_of_the_computer_that_owns_its_parent_pg() {
    use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
    use serde_json::json;
    for (offset, provider, effort) in [
        (0, ProviderKind::Claude, None),
        (2, ProviderKind::Codex, Some("ultra")),
        (4, ProviderKind::Antigravity, None),
    ] {
        fixture(provider.clone(), |_, first, _| {
            let parent = ChannelId::new(first.get() + 100 + offset);
            let thread = ChannelId::new(parent.get() + 1);
            crate::services::channel_roles::config_projection::remember_thread_parent(
                thread, parent,
            );
            let local =
                crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
            let _hosts = crate::config::session_hosts::force_for_test(
                Some(&local),
                &[(thread.get(), &local), (parent.get(), "parent-owner")],
            );
            let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
            runtime().block_on(async {
                let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
                let pool = db.connect_and_migrate().await;
                let mut shared =
                    crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                        Some(pool.clone()),
                    );
                Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
                let models = &shared.overrides.model_overrides;
                models.insert(parent, LUNA.into());
                let stale = (parent.to_string(), "low".to_owned());
                let mut settings = shared.settings.write().await;
                settings.channel_effort_levels.extend([stale]);
                drop(settings);

                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let origin = format!("http://{address}");
                let _seam = allow_loopback_for_test(address);
                let mut config = crate::config::Config::default();
                let node = crate::config::ClusterNodeConfig {
                    trusted_forward_origin: Some(origin.clone()),
                    allow_private_forwarding: true,
                    allow_insecure_http_forwarding: true,
                };
                config.cluster.nodes.insert("parent-owner".into(), node);
                crate::config_live_reload::install(config);
                sqlx::query("INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at) VALUES ('parent-owner', 'online', $1, NOW())")
                    .bind(json!({"agentdesk_api":{"base_url":origin,"session_forwarding":true}}))
                    .execute(&pool).await.unwrap();
                let view = json!({"channel_id":parent.to_string(),"provider":provider.as_str(),
                    "model":ASTRA,"effort":effort,"available_models":[]});
                let app = axum::Router::new().route(
                    &format!("/api/channels/{parent}/settings"),
                    axum::routing::get(move || std::future::ready(axum::Json(view))),
                );
                let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
                let launched = || channel_model_and_effort(&shared, &provider, thread);

                assert_eq!(
                    launched().await,
                    (Some(ASTRA.into()), effort.map(str::to_owned))
                );
                let own = shared.overrides.model_overrides.insert(thread, SOL.into());
                assert_eq!((own, launched().await.0), (None, Some(SOL.into())));

                sqlx::query("UPDATE worker_nodes SET status='offline', last_heartbeat_at=NOW()-INTERVAL '1 day'")
                    .execute(&pool).await.unwrap();
                server.abort();
                assert_eq!(launched().await.0, Some(SOL.into()));
                shared.overrides.model_overrides.remove(&thread);
                let unread = launched().await;
                assert_ne!(unread.0, Some(LUNA.into()));
                assert_eq!(unread.1, None);
                pool.close().await;
                db.drop().await;
            })
        });
    }
}

#[cfg(unix)]
#[test]
fn setting_notices_across_providers_pg() {
    use crate::services::chat::actions::fast_mode_save::fast_save_notice;
    use crate::services::chat::actions::tui_effort::effort_save_notice;
    use crate::services::chat::models::settings::save_model;

    fixture(ProviderKind::Claude, |_, first, home| {
        std::fs::write(home.join("config.toml"), format!("model = '{ASTRA}'")).unwrap();
        runtime().block_on(async {
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let shared =
                &crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                    Some(pool.clone()),
                );
            let mut mismatches = Vec::new();
            let next = "다음 글부터 적용돼요.";
            for (offset, provider, model, timing) in [
                (0, ProviderKind::Claude, "claude-opus-4-8", next),
                (
                    1,
                    ProviderKind::Codex,
                    ASTRA,
                    "실행 중인 TUI가 없어요. 다음에 Codex TUI를 시작할 때 적용돼요.",
                ),
                (2, ProviderKind::Antigravity, "gemini-pro", next),
            ] {
                let channel = ChannelId::new(first.get() + offset);
                let _hosted = on_hosted(channel);
                let effort = effort_save_notice(shared, TOKEN, channel, &provider, "high").await;
                let again = effort_save_notice(shared, TOKEN, channel, &provider, "high").await;
                assert!(
                    again.contains("`high`")
                        && again
                            .contains(crate::services::chat::actions::channel_settings::NO_CHANGE),
                    "{provider:?}: {again}"
                );
                let selected =
                    save_model(shared, TOKEN, channel, &provider, Some(Some(model.into())))
                        .await
                        .unwrap_or_else(|(_, e)| panic!("{e}"))
                        .1;
                if effort != format!("추론 강도를 `high`로 저장했어요. {timing}")
                    || !selected.starts_with(&format!("모델을 `{model}`로 저장했어요. {next}"))
                {
                    mismatches.push((provider.clone(), effort, selected));
                }
                let fast =
                    fast_save_notice(shared, TOKEN, (42, channel), &provider, async { channel })
                        .await;
                if provider == ProviderKind::Antigravity {
                    let reason = fast.unwrap_err().to_string();
                    if !reason.contains("빠른 모드")
                        || reason.contains("ACP")
                        || !reason.ends_with("없어요.")
                    {
                        mismatches.push((provider, reason, String::new()));
                    }
                    continue;
                }
                let fast = fast.unwrap();
                if !fast.starts_with("빠른 모드를 켜짐으로 저장했어요.")
                    || provider == ProviderKind::Claude && !fast.contains(next)
                {
                    mismatches.push((provider, fast, String::new()));
                }
            }
            pool.close().await;
            db.drop().await;
            assert!(mismatches.is_empty(), "{mismatches:?}");
        });
    });
}

#[test]
fn default_settings_round_trip_without_a_session() {
    use crate::services::chat::recovery::boot::restored_state::{
        restore_model_overrides, restored_model_overrides,
    };
    use crate::services::chat::settings::load_bot_settings;

    for (provider, chosen) in [
        (ProviderKind::Codex, ASTRA),
        (ProviderKind::Claude, "claude-opus-4-8"),
        (ProviderKind::Antigravity, "gemini-pro"),
    ] {
        fixture(provider.clone(), |shared, channel, home| {
            let _hosted = on_hosted(channel);
            std::fs::write(home.join("config.toml"), "model_reasoning_effort = 'low'").unwrap();
            runtime().block_on(async {
                shared
                    .settings
                    .read()
                    .await
                    .try_save_bot_settings(TOKEN)
                    .unwrap();
                let launch = async || {
                    let current = channel_model_and_effort(shared, &provider, channel).await;
                    let saved = load_bot_settings(TOKEN);
                    let restored = make_shared_data_for_tests();
                    restore_model_overrides(
                        &restored.overrides.model_overrides,
                        &restored_model_overrides(&saved),
                    );
                    *restored.settings.write().await = saved;
                    assert_eq!(
                        channel_model_and_effort(&restored, &provider, channel).await,
                        current,
                        "{provider:?}"
                    );
                    current
                };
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
                    let notice = crate::services::chat::actions::tui_effort::effort_save_notice(
                        shared,
                        TOKEN,
                        channel,
                        &provider,
                        "기본값",
                    )
                    .await;
                    assert!(notice.contains("다음 세션부터 적용돼요."), "{notice}");
                } else {
                    effort("기본값").await;
                }
                assert_eq!(launch().await, (Some(chosen.into()), None));
                assert!(!model(None).await.unwrap().unwrap().effort_reset);
                assert_eq!(launch().await, before);
            });
        });
    }
}

#[test]
fn default_settings_codex_uses_launch_home_on_reset() {
    fixture(ProviderKind::Codex, |shared, channel, home| {
        let _hosted = on_hosted(channel);
        runtime().block_on(async {
            let provider = ProviderKind::Codex;
            let model =
                |next| update_channel_model_override(shared, TOKEN, channel, &provider, next);
            let config = |slug| {
                std::fs::write(home.join("config.toml"), format!("model = '{slug}'")).unwrap()
            };
            config(ASTRA);
            model(Some(SOL.into())).await.unwrap().unwrap();
            update_channel_effort(shared, TOKEN, channel, &provider, "ultra")
                .await
                .unwrap();
            assert!(!model(None).await.unwrap().unwrap().effort_reset);
            assert_eq!(
                channel_model_and_effort(shared, &provider, channel).await,
                (None, Some("ultra".into()))
            );
            assert_eq!(
                effort_entry_choices(shared, &provider, channel, "u").await,
                ["ultra"]
            );
            model(Some(SOL.into())).await.unwrap().unwrap();
            config(LUNA);
            let notice =
                crate::services::chat::actions::model_options::persist_model_picker_notice(
                    shared,
                    TOKEN,
                    channel,
                    &provider,
                    Some(None),
                )
                .await
                .unwrap();
            assert!(notice.contains("추론 강도도 기본값"), "{notice}");
            let saved = crate::services::chat::settings::load_bot_settings(TOKEN);
            assert!(
                !saved
                    .channel_model_overrides
                    .contains_key(&channel.to_string())
            );
            assert!(
                !saved
                    .channel_effort_levels
                    .contains_key(&channel.to_string())
            );
            assert!(
                validate_effort_entry(shared, &provider, channel, "ultra")
                    .await
                    .is_err()
            );
            update_channel_effort(shared, TOKEN, channel, &provider, "high")
                .await
                .unwrap();
            assert_eq!(
                channel_model_and_effort(shared, &provider, channel).await,
                (None, Some("high".into()))
            );
        });
    });
}
