use super::session_override_cluster_characterization_tests::test_rt as runtime;
use super::*;
use crate::config::{TestEnvVarGuard, TestRuntimeRootGuard};
use crate::services::discord::{SharedData, make_shared_data_for_tests};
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
    let mut config = crate::config::Config::default();
    for provider in ["claude", "codex"] {
        config.providers.insert(
            provider.into(),
            crate::config::ProviderConfig {
                tui_hosting: Some(true),
                ..Default::default()
            },
        );
    }
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::services::provider_hosting::install_provider_hosting_config(
                &crate::config::Config::default(),
            );
        }
    }
    let _restore = Restore;
    crate::services::provider_hosting::install_provider_hosting_config(&config);
    let shared = make_shared_data_for_tests();
    check(&shared, serenity::ChannelId::new(8109101), &home);
}

#[test]
fn capability_false_or_unknown_has_zero_save_stop() {
    fixture(|shared, channel, home| {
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
                assert!(!shared.overrides.session_reset_pending.contains(&channel));
            }
            assert!(
                !crate::services::discord::runtime_store::bot_settings_path()
                    .unwrap()
                    .exists()
            );
            assert!(home.join("models_cache.json").is_file());
        })
    });
}

#[test]
fn codex_effort_persists_and_restores_on_its_channel() {
    fixture(|shared, channel, _| {
        runtime().block_on(async {
            shared
                .overrides
                .model_overrides
                .insert(channel, ASTRA.into());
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
                channel_effort_level(shared, &ProviderKind::Codex, channel)
                    .await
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
                channel_effort_level(shared, &ProviderKind::Codex, channel)
                    .await
                    .as_deref(),
                Some("high")
            );
        })
    });
}

#[cfg(unix)]
#[test]
fn herdr_claude_offers_and_saves_ultra_for_a_supported_model() {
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
            map_channel(shared, channel, "herdr-ultra").await;
            shared
                .core
                .lock()
                .await
                .sessions
                .get_mut(&channel)
                .unwrap()
                .current_path = Some(home.display().to_string());
            shared
                .overrides
                .model_overrides
                .insert(channel, "claude-opus-4-8".into());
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
                channel_effort_level(shared, &provider, channel)
                    .await
                    .as_deref(),
                Some("ultra")
            );

            std::fs::write(command.path().join("answer"), answer(true, false, false)).unwrap();
            shared
                .overrides
                .model_overrides
                .insert(channel, "claude-sonnet-4-6".into());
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
fn legacy_five_levels_restore() {
    fixture(|shared, channel, _| {
        runtime().block_on(async {
            for level in ["low", "medium", "high", "xhigh", "max"] {
                shared
                    .settings
                    .write()
                    .await
                    .channel_effort_levels
                    .insert(channel.to_string(), level.into());
                assert_eq!(
                    channel_effort_level(shared, &ProviderKind::Claude, channel)
                        .await
                        .as_deref(),
                    Some(level)
                );
            }
            for raw in ["ultracode", "ULTRA", "invalid"] {
                shared
                    .settings
                    .write()
                    .await
                    .channel_effort_levels
                    .insert(channel.to_string(), raw.into());
                assert_eq!(
                    channel_effort_level(shared, &ProviderKind::Claude, channel).await,
                    None,
                    "{raw}"
                );
            }
        })
    });
}

#[test]
fn invalid_raw_effort_cannot_be_saved_or_promoted() {
    fixture(|shared, channel, _| {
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
        fixture(|shared, channel, _| {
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
                    assert!(result.unwrap(), "{level} on {model}");
                    assert!(
                        shared
                            .overrides
                            .model_session_reset_pending
                            .contains(&channel)
                    );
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
                if level != "high" {
                    assert_eq!(
                        shared.overrides.session_reset_pending.contains(&channel),
                        supported
                    );
                }
            })
        });
    }
}

#[test]
fn effort_rechecks_the_role_after_waiting_for_settings() {
    fixture(|shared, channel, _| {
        runtime().block_on(async {
            let org = crate::services::discord::runtime_store::org_schema_path_for_root(
                &crate::config::runtime_root().unwrap(),
            );
            std::fs::create_dir_all(org.parent().unwrap()).unwrap();
            std::fs::write(
                &org,
                serde_yaml::to_string(&serde_json::json!({
                    "version":1,
                    "agents":{
                        "astra":{"display_name":"Astra","provider":"codex","model":ASTRA},
                        "luna":{"display_name":"Luna","provider":"codex","model":LUNA}
                    },
                    "channels":{"by_id":{
                        "8109102":{"agent":"astra"},"8109103":{"agent":"luna"}
                    }}
                }))
                .unwrap(),
            )
            .unwrap();
            shared
                .dispatch
                .role_overrides
                .insert(channel, serenity::ChannelId::new(8109102));
            let lock = shared.settings.write().await;
            let change =
                update_channel_effort(shared, TOKEN, channel, &ProviderKind::Codex, "ultra");
            tokio::pin!(change);
            let pending = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(std::future::Future::poll(change.as_mut(), cx).is_pending())
            })
            .await;
            assert!(pending, "the settings writer must be waiting for its lock");
            shared
                .dispatch
                .role_overrides
                .insert(channel, serenity::ChannelId::new(8109103));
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
            assert!(!shared.overrides.session_reset_pending.contains(&channel));
        })
    });
}

// A model that changes under a saved level without the save check, as a role's does, never
// launches with a level it is known to lack; unknown support and the saved value are left alone.
#[test]
fn a_launch_drops_a_saved_level_the_current_model_lacks() {
    fixture(|shared, channel, _| {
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
            let launched = || channel_effort_level(shared, &codex, channel);
            assert_eq!(launched().await.as_deref(), Some("ultra"));
            model(LUNA);
            assert_eq!(
                launched().await,
                None,
                "luna lists its levels without ultra"
            );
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

/// `/effort` restarts only a Herdr Codex TUI channel; a Herdr Claude pane takes the level in place.
#[cfg(unix)]
#[test]
fn only_a_herdr_codex_tui_channel_restarts_for_effort() {
    let _hosting = crate::services::provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut config = crate::config::Config::default();
    for provider in ["claude", "codex"] {
        let hosted = crate::config::ProviderConfig {
            tui_hosting: Some(true),
            ..Default::default()
        };
        config.providers.insert(provider.into(), hosted);
    }
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            let default = crate::config::Config::default();
            crate::services::provider_hosting::install_provider_hosting_config(&default);
        }
    }
    let _restore = Restore;
    crate::services::provider_hosting::install_provider_hosting_config(&config);
    let channel = serenity::ChannelId::new(821_740);
    let _hosts =
        crate::config::session_hosts::force_for_test(Some("node-a"), &[(channel.get(), "node-a")]);
    let _on = crate::services::turn_host::force_codex_switch_for_test(Some(true));
    // The Claude Herdr turn is on too, so only the provider keeps a Claude pane off the restart.
    let _claude = crate::services::turn_host::force_switch_for_test(Some(true));
    assert!(herdr_codex(&ProviderKind::Codex, channel, true));
    assert!(
        !herdr_codex(&ProviderKind::Claude, channel, true),
        "a Herdr Claude pane is never restarted for effort"
    );
    let elsewhere = serenity::ChannelId::new(821_741);
    assert!(
        !herdr_codex(&ProviderKind::Codex, elsewhere, false),
        "a local TUI keeps the tmux path"
    );
    let _off = crate::services::turn_host::force_codex_switch_for_test(Some(false));
    assert!(
        !herdr_codex(&ProviderKind::Codex, channel, true),
        "the Codex Herdr switch gates it"
    );
}

/// A Codex thread's Bound pane on its Herdr parent's endpoint is not restarted for effort yet: the
/// capability, the save and the restart refuse with the reason, and the pane stays Bound.
#[cfg(unix)]
#[test]
fn a_bound_codex_thread_under_a_herdr_parent_keeps_its_pane_on_effort_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    fixture(|_, _, _| {
        runtime().block_on(async {
            let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
            let (parent, thread, tmux) = (8_118_490, 8_118_491, "AgentDesk-codex-s2a1-effort");
            // The settings owner check compares the pane's node with this instance.
            let node =
                crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
            let hosts = [(parent, node.as_str())];
            let _hosts = crate::config::session_hosts::force_for_test(Some(&node), &hosts);
            let _thread = force_relation_for_test(thread, Relation::Child { parent });
            let _codex = crate::services::turn_host::force_codex_switch_for_test(Some(true));
            let mut owner = test_support::owner(&thread.to_string());
            (owner.provider, owner.logical_key) = ("codex".into(), tmux.into());
            (owner.discord_token_hash, owner.owner_node) =
                (shared.token_hash.clone(), node.clone());
            owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
            let mut bound = test_support::record(&owner, "nonce-effort", HostedState::Bound);
            // A Bound record is read only when its process evidence names the owner's provider.
            bound.expected.as_mut().unwrap().binding_provider = "codex".into();
            let at = bound.location.as_mut().unwrap();
            (at.execution_node, at.endpoint_config_key) =
                (node.clone(), format!("{node}-endpoint"));
            at.socket_addr = "/adk/herdr/agentdesk.sock".into();
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                       discord_token_hash, channel_id, hosted_execution)
                 VALUES ($1, 'codex', 'idle', 'discord_channel', $2, $3, $4)",
            )
            .bind(
                crate::services::discord::adk_session::build_namespaced_session_key(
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
            let (codex, channel) = (ProviderKind::Codex, serenity::ChannelId::new(thread));
            shared
                .overrides
                .model_overrides
                .insert(channel, ASTRA.into());

            let not_yet = "아직 /effort 변경을 적용할 수 없습니다";
            let level = validate_effort_entry(&shared, &codex, channel, "ultra").await;
            assert!(level.unwrap_err().contains(not_yet));
            let saved = update_channel_effort(&shared, TOKEN, channel, &codex, "ultra").await;
            assert!(saved.unwrap_err().to_string().contains(not_yet));
            let notice = super::super::tui_passthrough::effort_save_notice;
            let notice = notice(&shared, TOKEN, channel, &codex, "ultra").await;
            assert!(notice.contains(not_yet), "{notice}");
            let state: String = sqlx::query_scalar(
                "SELECT hosted_execution->>'state' FROM sessions WHERE channel_id = $1",
            )
            .bind(thread.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(state, "bound", "the pane is kept");
            let saved = shared.settings.read().await;
            assert!(
                !saved
                    .channel_effort_levels
                    .contains_key(&thread.to_string())
            );
            drop(saved);
            pool.close().await;
            db.drop().await;
        })
    });
}

/// An effort restart's end spends the Codex goals reset it reflects, as it spends `/fast` and `/model`.
#[cfg(unix)]
#[tokio::test]
async fn an_effort_restart_spends_the_codex_goals_reset() {
    let shared = make_shared_data_for_tests();
    let channel = serenity::ChannelId::new(821_742);
    shared
        .overrides
        .codex_goals_session_reset_pending
        .insert(channel);
    shared
        .settings
        .write()
        .await
        .channel_codex_goals_reset_pending
        .insert(channel.get().to_string());
    sync_session_reset_pending(&shared, channel);
    assert!(shared.overrides.session_reset_pending.contains(&channel));
    super::super::control::consume_reflected(&shared, &ProviderKind::Codex, channel).await;
    assert!(
        !shared
            .overrides
            .codex_goals_session_reset_pending
            .contains(&channel)
    );
    assert!(
        !shared
            .settings
            .read()
            .await
            .channel_codex_goals_reset_pending
            .contains(&channel.get().to_string())
    );
    assert!(
        !shared.overrides.session_reset_pending.contains(&channel),
        "no later turn repeats the Herdr reset refusal"
    );
}
