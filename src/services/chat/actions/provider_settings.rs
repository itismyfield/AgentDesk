pub use self::access::{
    feature_settings_parent, inherited_launch_role, resume_channel_labels, session_endpoint,
    settings_store_channel,
};
use super::config_channel::session_reset_required_for_model_change;
use crate::domain::ids::{ChannelId, UserId};
use crate::domain::provider::ProviderKind;
use crate::services::chat::models::launch::{replaces_own_effort, same_model_override};
use crate::services::chat::settings::check_owner;
use crate::services::chat::{Data, SharedData, runtime_store};
use std::io;
use std::sync::Arc;

pub async fn public_access(
    data: &Data,
    (request, channel, user): (u64, ChannelId, UserId),
    wanted: Option<bool>,
) -> String {
    if !check_owner(user, &data.shared).await {
        return "공개 접근 권한은 소유자만 바꿀 수 있어요.".into();
    }
    let mut settings = data.shared.settings.write().await;
    if let Some(enabled) = wanted {
        if let Err(error) = settings.set_allow_all_users(&data.token, enabled) {
            tracing::warn!(request, %error, "public access save failed");
            return "공개 접근 설정을 저장하지 못했어요. 이전 설정을 유지해요.".into();
        }
        crate::log_info_event!(
            "discord_public_access_changed",
            request,
            channel_id = channel.get(),
            status = if enabled { "enabled" } else { "disabled" },
        );
    }
    let state = if settings.allow_all_users {
        "공개 접근이 켜져 있어요. 허용된 채널에서는 누구나 이 봇과 대화할 수 있어요."
    } else {
        "공개 접근이 꺼져 있어요. 소유자와 허용된 사용자만 이 봇과 대화할 수 있어요."
    };
    format!(
        "{state}\n\n**주의** 이 설정은 이 컴퓨터의 이 봇에만 적용돼요. 에이전트가 권한을 다시 묻지 않아 대화할 수 있는 사람은 누구나 이 컴퓨터에서 명령을 실행시킬 수 있어요. `/allowall`은 소유자만 쓸 수 있어요."
    )
}

pub async fn usage_footer(
    pool: Option<&sqlx::PgPool>,
    (request, channel): (u64, ChannelId),
    wanted: Option<bool>,
) -> &'static str {
    let channel = channel.get();
    let saved = runtime_store::usage_footer::update(pool, channel, wanted).await;
    match saved {
        Ok(true) => "이 채널의 턴 끝 한도 표시를 켰어요.",
        Ok(false) => "이 채널의 턴 끝 한도 표시를 껐어요.",
        Err(error) => {
            tracing::warn!(request, channel, %error, "usage footer preference write failed");
            "공유 저장소에 설정을 저장하지 못했어요. 턴 끝 한도 표시 적용 여부를 확인하지 못했어요."
        }
    }
}
#[path = "provider_settings/access"]
mod access {
    use super::super::config_channel::channel_target;
    use super::{ChannelId, ProviderKind, SharedData};
    use std::io;
    use std::sync::Arc;

    use crate::domain::channel::ChannelKind;
    use crate::services::channel_roles::config_projection::known_thread_parent;

    use crate::services::chat::actions::session_owner::check_settings_row_owner;

    pub fn feature_settings_parent(
        channel: crate::domain::ids::ChannelId,
    ) -> Option<crate::domain::ids::ChannelId> {
        known_thread_parent(channel).map(crate::domain::ids::ChannelId::new)
    }

    pub async fn settings_store_channel(
        channel: crate::domain::ids::ChannelId,
        settings_channel: impl std::future::Future<Output = crate::domain::ids::ChannelId>,
    ) -> crate::domain::ids::ChannelId {
        use crate::services::session_host::surface_policy::{Relation, relation};
        match relation(channel.get()) {
            Relation::Child { .. } => settings_channel.await,
            Relation::NotChild | Relation::Unresolved => channel,
        }
    }

    type ResumeParent = (crate::domain::ids::ChannelId, Option<String>);

    pub fn inherited_launch_role(
        channel: crate::domain::ids::ChannelId,
        channel_name: Option<&str>,
        parent: Option<ResumeParent>,
    ) -> Option<crate::services::channel_roles::RoleProjection> {
        use crate::services::channel_roles::{SettingsChannel, resolve_role_binding};
        resolve_role_binding(&SettingsChannel::under(
            channel,
            channel_name,
            parent.as_ref(),
        ))
    }

    pub async fn resume_channel_labels(
        shared: &SharedData,
        channel: crate::domain::ids::ChannelId,
    ) -> Result<(Option<String>, Option<ResumeParent>, bool), String> {
        use crate::services::chat::session_runtime::resolve_thread_parent_and_record;
        use crate::services::session_host::surface_policy::VerifiedSurface;

        let parent = feature_settings_parent(channel);
        let (channel_name, parent) = {
            let data = shared.core.lock().await;
            let name = |id| {
                data.sessions
                    .get(&id)
                    .and_then(|session| session.channel_name.clone())
            };
            (name(channel), parent.map(|id| (id, name(id))))
        };
        if channel_name.is_some() && parent.as_ref().is_some_and(|(_, name)| name.is_some()) {
            return Ok((channel_name, parent, false));
        }
        let Some(io) = shared.turn_io(channel) else {
            return Ok((channel_name, parent, false));
        };
        let refuse = || String::from("디스코드 채널과 스레드의 부모 채널을 확인하지 못했어요.");
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let parent_id = parent.as_ref().map(|(id, _)| *id);
            let (channel_name, checked_parent) = if channel_name.is_none() || parent_id.is_none() {
                let read = shared.channel(channel).await;
                match read.map_err(|_| refuse())? {
                    Some(info) if info.id == channel => {
                        let parent = match info.kind {
                            ChannelKind::Thread => Some(
                                VerifiedSurface::checked_parent(&info)
                                    .ok_or_else(refuse)?
                                    .into(),
                            ),
                            ChannelKind::Unknown => return Err(refuse()),
                            ChannelKind::Other => None,
                        };
                        if parent_id.is_some() && parent_id != parent {
                            return Err(refuse());
                        }
                        (Some(info.name), parent)
                    }
                    None if parent_id.is_none() => (channel_name, None),
                    _ => return Err(refuse()),
                }
            } else {
                (channel_name, parent_id)
            };
            let parent = match (parent, checked_parent) {
                (Some((id, name @ Some(_))), _) => Some((id, name)),
                (Some((id, None)), _) => match shared.channel(id).await {
                    Ok(Some(info)) if info.id == id => Some((id, Some(info.name))),
                    _ => return Err(refuse()),
                },
                (None, Some(expected)) => {
                    let confirmed = resolve_thread_parent_and_record(&io, channel)
                        .await
                        .filter(|(id, name)| *id == expected && name.is_some())
                        .ok_or_else(refuse)?;
                    Some(confirmed)
                }
                (None, None) => None,
            };
            Ok((channel_name, parent, true))
        })
        .await
        .map_err(|_| refuse())?
    }

    impl SharedData {
        pub(in crate::services::chat) async fn resume_after_settings(
            self: &Arc<Self>,
            channel: ChannelId,
        ) {
            self.resume_settings(channel, false).await;
            if let Some(pool) = &self.pg_pool {
                let _ = crate::db::agents::wake_switch_receiver(pool, channel.get()).await;
            }
        }

        pub async fn resume_settings(self: &Arc<Self>, changed: ChannelId, notified: bool) {
            use crate::services::channel_roles::config_projection::inherited_settings_parent;
            use crate::services::chat::queue::schedule_deferred_idle_queue_kickoff as kick;
            for (channel, _) in self.mailboxes.snapshot_all().await {
                let child = inherited_settings_parent(channel).is_some_and(|p| p.0 == changed);
                if !child && channel != changed {
                    continue;
                }
                let own = self.overrides.model_overrides.contains_key(&channel);
                let told = if child { own } else { notified };
                let mailbox = self.mailbox(channel);
                let resumed = mailbox.v2_request(move |slot| match slot.as_mut() {
                    Some(queue) if told => queue.resume_setup_wait(),
                    Some(queue) => queue.resume_waiting(),
                    None => Ok(false),
                });
                match resumed.await {
                    Ok(true) => kick(self.clone(), self.provider.clone(), channel, "settings"),
                    Ok(false) => {}
                    Err(error) => tracing::warn!(%channel, %error, "queue resume failed"),
                }
            }
        }

        pub async fn settings_provider(
            self: &Arc<Self>,
            channel: crate::domain::ids::ChannelId,
            provider: &ProviderKind,
        ) -> ProviderKind {
            channel_target(self, channel, provider, None).await.0
        }

        pub async fn feature_command_channel_id(
            self: &Arc<Self>,
            io: &crate::services::chat::shared_state::TurnIo,
            channel_id: crate::domain::ids::ChannelId,
        ) -> crate::domain::ids::ChannelId {
            let parent =
                crate::services::chat::session_runtime::resolve_thread_parent(io, channel_id)
                    .await
                    .map(|(parent, _)| parent);
            self.feature_settings_channel_id(channel_id, parent).await
        }

        pub async fn check_settings_owner(
            &self,
            provider: &ProviderKind,
            channel_id: crate::domain::ids::ChannelId,
        ) -> io::Result<()> {
            let local =
                crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
            use crate::services::session_host::host_decision::{HoldReason, HostDecision};
            let host = crate::services::chat::admin_host_guard::host_decision_of;
            let configured_node = match host(self, provider, channel_id.get()).await {
                HostDecision::Hosted { execution_node, .. } => Some(execution_node),
                HostDecision::Unconfigured | HostDecision::Hold(HoldReason::RelationUnresolved) => {
                    None
                }
                HostDecision::Hold(reason) => {
                    use crate::services::chat::actions::channel_settings::notices::NO_HOST;
                    return Err(io::Error::other(format!(
                        "{NO_HOST} 설정을 바꾸지 않았어요. {reason}"
                    )));
                }
            };
            check_settings_row_owner(self, provider, channel_id, &local, configured_node).await
        }
    }

    pub async fn session_endpoint(
        shared: &SharedData,
        provider: &ProviderKind,
        channel: crate::domain::ids::ChannelId,
    ) -> Option<String> {
        let decide = crate::services::chat::admin_host_guard::host_decision_of;
        decide(shared, provider, channel.get()).await.endpoint()
    }
}
#[derive(Debug)]
pub struct ModelChange {
    pub effort_reset: bool,
    pub auto_disabled: bool,
}

async fn fence_manual_model(pool: Option<&sqlx::PgPool>, channel: ChannelId) -> io::Result<bool> {
    let Some(pool) = pool else {
        return Ok(false);
    };
    let parent = crate::services::chat::session_runtime::known_thread_parent(channel)
        .unwrap_or(channel.get());
    crate::db::agents::set_auto_channel_mode(pool, channel.get(), parent, false)
        .await
        .map_err(|_| io::Error::other("수동 선택을 저장하지 못했어요."))
}

pub async fn update_channel_model_override(
    shared: &Arc<SharedData>,
    token: &str,
    channel_id: crate::domain::ids::ChannelId,
    provider: &ProviderKind,
    next_override: Option<String>,
) -> io::Result<Option<ModelChange>> {
    shared.check_settings_owner(provider, channel_id).await?;
    let (channel_name, cwd) = super::effort::session_facts(shared, channel_id).await;
    let endpoint = session_endpoint(shared, provider, channel_id).await;
    let inherited = shared.inherited_overrides(channel_id).await.0;
    let mut settings = shared.settings.write().await;
    let current = shared
        .overrides
        .model_overrides
        .get(&channel_id)
        .map(|v| v.clone());
    let key = channel_id.get().to_string();
    let has_own_effort = settings.channel_effort_levels.contains_key(&key);
    let regraded = replaces_own_effort(provider, next_override.as_deref(), has_own_effort);
    if !regraded && same_model_override(current.as_deref(), next_override.as_deref()) {
        let auto_disabled = fence_manual_model(shared.pg_pool.as_ref(), channel_id).await?;
        if !auto_disabled {
            return Ok(None);
        }
        drop(settings);
        shared.resume_after_settings(channel_id).await;
        return Ok(Some(ModelChange {
            effort_reset: false,
            auto_disabled,
        }));
    }
    let model = super::effort::model_for_write(
        provider,
        channel_id,
        channel_name.as_deref(),
        next_override.as_deref().or(inherited.as_deref()),
    );
    let next = (model.as_deref(), cwd.as_deref());
    let resetting = next_override.is_none();
    let effort_reset = regraded
        || super::effort::check_saved_model(&settings, channel_id, provider, next, resetting)?;
    let reset = endpoint.is_none()
        && session_reset_required_for_model_change(
            provider,
            current.as_deref(),
            next_override.as_deref(),
        );
    let mut candidate = settings.clone();
    if effort_reset {
        candidate.channel_effort_levels.remove(&key);
    }
    candidate.channel_relaunch_pending.remove(&key);
    match &next_override {
        Some(model) => {
            candidate.channel_model_overrides.insert(key, model.clone());
        }
        None => {
            candidate.channel_model_overrides.remove(&key);
        }
    }
    let auto_disabled = fence_manual_model(shared.pg_pool.as_ref(), channel_id).await?;
    candidate.try_save_bot_settings(token).map_err(|error| {
        if auto_disabled {
            io::Error::new(
                error.kind(),
                format!("오토를 껐지만 모델은 저장하지 못했어요. {error}"),
            )
        } else {
            error
        }
    })?;
    *settings = candidate;
    match next_override {
        Some(model) => {
            shared.overrides.model_overrides.insert(channel_id, model);
        }
        None => {
            shared.overrides.model_overrides.remove(&channel_id);
        }
    }
    let pending = &shared.overrides.model_session_reset_pending;
    if reset {
        pending.insert(channel_id);
    } else {
        pending.remove(&channel_id);
    }
    drop(settings);
    shared.resume_after_settings(channel_id).await;
    Ok(Some(ModelChange {
        effort_reset,
        auto_disabled,
    }))
}

pub async fn update_channel_fast_mode(
    shared: &Arc<SharedData>,
    token: &str,
    mut channel_id: crate::domain::ids::ChannelId,
    provider: &ProviderKind,
    enabled: bool,
    runtime_channel_id: crate::domain::ids::ChannelId,
) -> io::Result<bool> {
    shared
        .check_settings_owner(provider, runtime_channel_id)
        .await?;
    let endpoint = session_endpoint(shared, provider, runtime_channel_id).await;
    let transition;
    let mut _held = None;
    if provider.session_feature(|f| f.fast) == Ok(crate::domain::provider::TuiSetting::LiveTui)
        && endpoint.is_some()
    {
        use super::tui_hosted_settings;
        channel_id = settings_store_channel(runtime_channel_id, async { channel_id }).await;
        transition = shared.session_transition_locks.lock(runtime_channel_id);
        let held = transition.lock().await;
        if !tui_hosted_settings::dormant(shared, runtime_channel_id).await {
            drop(held);
            let command = tui_hosted_settings::Command::begin(shared, runtime_channel_id).await;
            let applied = command.fast(token, channel_id, Some(enabled), None).await;
            return applied
                .map(|(_, applied)| applied.changed)
                .map_err(io::Error::other);
        }
        _held = Some(held);
    }
    if runtime_channel_id != channel_id {
        shared.check_settings_owner(provider, channel_id).await?;
    }
    let mut settings = shared.settings.write().await;
    let key = channel_id.to_string();
    if settings.channel_fast_modes.get(&key) == Some(&enabled) {
        return Ok(false);
    }
    let mut candidate = settings.clone();
    candidate.channel_fast_modes.insert(key, enabled);
    candidate.clear_fast_reset(channel_id, Some(provider));
    if endpoint.is_none() {
        candidate
            .channel_fast_mode_reset_pending
            .insert(format!("{}:{channel_id}", provider.as_str()));
    }
    candidate.try_save_bot_settings(token)?;
    *settings = candidate;
    drop(settings);
    shared.resume_after_settings(runtime_channel_id).await;
    Ok(true)
}

#[cfg(test)]
#[path = "../../discord/commands/config"]
mod config_tests {
    use super::*;
    use crate::domain::ids::ChannelId;
    use crate::services::chat::outbound::channel::turn_io;

    #[path = "."]
    mod provider_settings_host {
        use super::*;
        pub(crate) use crate::services::chat::actions::provider_settings::*;
        mod truthful_tests {
            use super::super::session_override_cluster_characterization_tests::{
                isolate_persistence, test_rt,
            };
            use super::*;
            use crate::services::chat::discord_fixture::make_shared_data_for_tests;

            #[test]
            fn truthful_failed_fast_save_never_publishes_or_resets() {
                let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
                let root = tempfile::tempdir().unwrap();
                let _env = isolate_persistence(root.path());
                std::fs::create_dir_all(root.path().join("config/bot_settings.json")).unwrap();
                let shared = make_shared_data_for_tests();
                let rt = test_rt();
                let [fast, channel] = [648611, 6486].map(crate::domain::ids::ChannelId::new);
                let provider = ProviderKind::Codex;
                let save =
                    update_channel_fast_mode(&shared, "test-token", fast, &provider, true, fast);
                assert!(rt.block_on(save).is_err());
                let current = shared.channel_fast_mode_setting(fast);
                assert!(rt.block_on(current).is_none());

                let result = rt.block_on(update_channel_model_override(
                    &shared,
                    "test-token",
                    channel,
                    &ProviderKind::Codex,
                    Some("model-a".into()),
                ));
                assert!(result.is_err());
                assert!(!shared.overrides.model_overrides.contains_key(&channel));
                #[cfg(unix)]
                rt.block_on(async {
                    let discord =
                        crate::services::chat::admin_host_guard::tests::Recorder::start().await;
                    let _rest =
                        crate::services::chat::state::test_rest::install(discord.http.clone());
                    let reset =
                        crate::services::chat::actions::control::reset_provider_session_if_pending;
                    for id in [fast, channel] {
                        assert!(
                            reset(turn_io(&discord.http), &shared, &provider, id, id, None)
                                .await
                                .is_none()
                        );
                    }
                    assert!(discord.take().is_empty());
                });
            }

            #[cfg(unix)]
            #[tokio::test]
            async fn truthful_foreign_database_owner_is_named_and_blocks_before_save_pg() {
                let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
                let _hosts = crate::config::session_hosts::force_for_test(Some("gateway"), &[]);
                let config_root = tempfile::tempdir().unwrap();
                let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                    "AGENTDESK_CONFIG",
                    &config_root.path().join("missing.yaml"),
                );
                let (db, pool) = crate::services::chat::host_defer_gate::tests::postgres().await;
                super::revision_tests::seed_worker(&pool, "remote-owner", "online").await;
                sqlx::query("INSERT INTO sessions (session_key, provider, channel_id, instance_id, status, last_heartbeat) VALUES ('settings-owner', 'codex', '648640', 'remote-owner', 'idle', NOW())")
            .execute(&pool).await.unwrap();
                let shared =
                    crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                        Some(pool.clone()),
                    );
                let channel = crate::domain::ids::ChannelId::new(648640);
                let error = update_channel_model_override(
                    &shared,
                    "test-token",
                    channel,
                    &ProviderKind::Codex,
                    Some("model-a".into()),
                )
                .await
                .unwrap_err();
                assert!(
                    error.to_string().contains("컴퓨터 `remote-owner`가 맡은"),
                    "{error}"
                );
                assert!(!shared.overrides.model_overrides.contains_key(&channel));
                let saved = crate::services::chat::settings::load_bot_settings("test-token");
                assert!(saved.channel_model_overrides.is_empty());
                pool.close().await;
                db.drop().await;
            }
        }

        #[path = "provider_settings/revision_tests.rs"]
        mod revision_tests;

        #[path = "provider_settings_snapshot_tests.rs"]
        mod snapshot_tests;

        #[path = "provider_settings_thread_owner_tests.rs"]
        mod thread_owner_tests;
    }
    mod session_override_cluster_characterization_tests {
        use super::*;
        use crate::services::chat::actions::provider_settings::update_channel_fast_mode;

        use crate::services::chat::discord_fixture::make_shared_data_for_tests;

        const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";
        const AGENTDESK_CONFIG_ENV: &str = "AGENTDESK_CONFIG";

        pub(super) struct EnvGuard;

        impl Drop for EnvGuard {
            fn drop(&mut self) {
                unsafe {
                    std::env::remove_var(AGENTDESK_ROOT_DIR_ENV);
                    std::env::remove_var(AGENTDESK_CONFIG_ENV);
                }
            }
        }

        pub(super) fn isolate_persistence(tmp: &std::path::Path) -> EnvGuard {
            unsafe {
                std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.to_str().unwrap());
                std::env::set_var(
                    AGENTDESK_CONFIG_ENV,
                    tmp.join("config").join("agentdesk.yaml"),
                );
            }
            EnvGuard
        }

        pub(super) fn test_rt() -> tokio::runtime::Runtime {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        }

        #[test]
        fn truthful_foreign_owner_cannot_publish_a_setting() {
            let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
            let tmp = tempfile::tempdir().unwrap();
            let _env = isolate_persistence(tmp.path());
            let _hosts =
                crate::config::session_hosts::force_for_test(Some("local"), &[(6487, "remote")]);
            let shared = make_shared_data_for_tests();
            let channel = ChannelId::new(6487);
            let rt = test_rt();
            let result = rt.block_on(update_channel_fast_mode(
                &shared,
                "test-token",
                channel,
                &ProviderKind::Codex,
                true,
                channel,
            ));
            assert!(result.is_err());
            let current = shared.channel_fast_mode_setting(channel);
            assert!(rt.block_on(current).is_none());
            let saved = crate::services::chat::settings::load_bot_settings("test-token");
            assert!(saved.channel_fast_modes.is_empty());
            assert!(saved.channel_fast_mode_reset_pending.is_empty());
        }
    }

    #[path = "effort_settings_tests.rs"]
    mod effort_settings_tests;
}
