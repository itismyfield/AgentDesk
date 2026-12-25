use super::*;
use std::future::Future;
use std::io;

use super::super::session_owner::{check_settings_row_owner, reject_foreign_owner};

// Discord thread parents are immutable; retain only this lookup hint, never ownership.
static FEATURE_PARENTS: std::sync::LazyLock<
    dashmap::DashMap<serenity::ChannelId, serenity::ChannelId>,
> = std::sync::LazyLock::new(dashmap::DashMap::new);

pub(in crate::services::discord::commands) fn feature_settings_parent(
    channel: serenity::ChannelId,
) -> Option<serenity::ChannelId> {
    FEATURE_PARENTS.get(&channel).map(|parent| *parent)
}

type ResumeParent = (serenity::ChannelId, Option<String>);

pub(in crate::services::discord::commands) fn inherited_launch_role(
    channel: serenity::ChannelId,
    channel_name: Option<&str>,
    parent: Option<ResumeParent>,
) -> Option<crate::services::channel_roles::RoleProjection> {
    let inherited = parent
        .as_ref()
        .map(|(id, name)| (*id, name.as_deref()))
        .filter(|(id, name)| {
            crate::services::discord::agentdesk_config::thread_inheritance_enabled(*id, *name)
        });
    crate::services::discord::org_schema::launch_role(channel, channel_name, inherited)
}

pub(in crate::services::discord::commands) async fn resume_channel_labels(
    shared: &SharedData,
    channel: serenity::ChannelId,
) -> Result<(Option<String>, Option<ResumeParent>, bool), String> {
    use crate::services::discord::session_runtime::{
        known_thread_parent, resolve_thread_parent_and_record,
    };
    use crate::services::session_host::surface_policy::VerifiedSurface;
    use adk_runtime::services::discord_http::admitted;
    use poise::serenity_prelude::{Channel, ChannelType};

    let parent = known_thread_parent(channel)
        .map(serenity::ChannelId::new)
        .or_else(|| feature_settings_parent(channel));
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
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return Ok((channel_name, parent, false));
    };
    let refuse = || String::from("the Discord channel and its thread parent could not be verified");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let parent_id = parent.as_ref().map(|(id, _)| *id);
        let (channel_name, checked_parent) = if channel_name.is_none() || parent_id.is_none() {
            let read = admitted(channel.to_channel(&http))
                .await
                .map_err(|_| refuse())?;
            if read.id() != channel {
                return Err(refuse());
            }
            match read {
                Channel::Guild(guild) => {
                    let parent = match guild.kind {
                        ChannelType::PublicThread
                        | ChannelType::PrivateThread
                        | ChannelType::NewsThread => Some(serenity::ChannelId::new(
                            VerifiedSurface::checked_parent(&guild).ok_or_else(refuse)?,
                        )),
                        ChannelType::Unknown(_) => return Err(refuse()),
                        _ => None,
                    };
                    if parent_id.is_some() && parent_id != parent {
                        return Err(refuse());
                    }
                    (Some(guild.name), parent)
                }
                Channel::Private(_) if parent_id.is_none() => (channel_name, None),
                _ => return Err(refuse()),
            }
        } else {
            (channel_name, parent_id)
        };
        let parent = match (parent, checked_parent) {
            (Some((id, name @ Some(_))), _) => Some((id, name)),
            (Some((id, None)), _) => match admitted(id.to_channel(&http)).await {
                Ok(Channel::Guild(guild)) if guild.id == id => Some((id, Some(guild.name))),
                _ => return Err(refuse()),
            },
            (None, Some(expected)) => {
                let confirmed = resolve_thread_parent_and_record(&http, channel)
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

pub(in crate::services::discord) trait ProviderSettingsExt {
    fn settings_provider(
        self: &Arc<Self>,
        channel: serenity::ChannelId,
        provider: &ProviderKind,
    ) -> impl Future<Output = ProviderKind> + Send;

    fn feature_settings_channel_id(
        self: &Arc<Self>,
        channel_id: serenity::ChannelId,
        parent_id: Option<serenity::ChannelId>,
    ) -> impl Future<Output = serenity::ChannelId> + Send;

    fn feature_command_channel_id(
        self: &Arc<Self>,
        http: &Arc<serenity::Http>,
        channel_id: serenity::ChannelId,
    ) -> impl Future<Output = serenity::ChannelId> + Send;

    fn check_settings_owner(
        &self,
        provider: &ProviderKind,
        channel_id: serenity::ChannelId,
    ) -> impl Future<Output = io::Result<()>> + Send;
}

impl ProviderSettingsExt for SharedData {
    async fn settings_provider(
        self: &Arc<Self>,
        channel: serenity::ChannelId,
        provider: &ProviderKind,
    ) -> ProviderKind {
        effective_provider_for_channel(self, channel, provider, None).await
    }

    async fn feature_settings_channel_id(
        self: &Arc<Self>,
        channel_id: serenity::ChannelId,
        parent_id: Option<serenity::ChannelId>,
    ) -> serenity::ChannelId {
        if let Some(parent) = parent_id {
            FEATURE_PARENTS.insert(channel_id, parent);
        }
        let settings = self.settings.read().await;
        if settings
            .channel_fast_modes
            .contains_key(&channel_id.get().to_string())
        {
            channel_id
        } else {
            parent_id.unwrap_or(channel_id)
        }
    }

    async fn feature_command_channel_id(
        self: &Arc<Self>,
        http: &Arc<serenity::Http>,
        channel_id: serenity::ChannelId,
    ) -> serenity::ChannelId {
        let parent = super::super::super::resolve_thread_parent(http, channel_id)
            .await
            .map(|(parent, _)| parent);
        self.feature_settings_channel_id(channel_id, parent).await
    }

    async fn check_settings_owner(
        &self,
        provider: &ProviderKind,
        channel_id: serenity::ChannelId,
    ) -> io::Result<()> {
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        // The node of the execution this channel's setting reaches: a thread's own execution,
        // never its parent's policy alone.
        use crate::services::session_host::host_decision::{HoldReason, HostDecision};
        let host = super::super::super::admin_host_guard::host_decision_of;
        match host(self, provider, channel_id.get()).await {
            HostDecision::Herdr { execution_node, .. } => {
                reject_foreign_owner(&local, &[execution_node], "설정을 변경하세요")?;
            }
            HostDecision::Unconfigured | HostDecision::Hold(HoldReason::RelationUnresolved) => {}
            HostDecision::Hold(reason) => {
                return Err(io::Error::other(format!(
                    "실행 호스트를 확인하지 못해 설정 변경을 거절합니다({reason})"
                )));
            }
        }
        check_settings_row_owner(self, provider, channel_id, &local).await
    }
}

pub(super) fn tui_driver(provider: &ProviderKind, channel: serenity::ChannelId) -> bool {
    use crate::services::provider_hosting::{
        ProviderSessionDriver, resolve_provider_session_selection_with_channel,
    };
    resolve_provider_session_selection_with_channel(provider, true, Some(channel.get())).driver
        == ProviderSessionDriver::TuiHosting
}

pub(in crate::services::discord) fn herdr_codex(
    provider: &ProviderKind,
    channel: serenity::ChannelId,
    herdr: bool,
) -> bool {
    matches!(provider, ProviderKind::Codex)
        && herdr
        && crate::services::turn_host::herdr_turn_switched_on_for(provider)
        && tui_driver(provider, channel)
}

pub(in crate::services::discord::commands) fn herdr_claude_tui(
    provider: &ProviderKind,
    channel: serenity::ChannelId,
    herdr: bool,
) -> bool {
    matches!(provider, ProviderKind::Claude) && herdr && tui_driver(provider, channel)
}

pub(in crate::services::discord) async fn update_channel_model_override(
    shared: &Arc<SharedData>,
    token: &str,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
    next_override: Option<String>,
) -> io::Result<bool> {
    shared.check_settings_owner(provider, channel_id).await?;
    let (channel_name, cwd) = super::effort::session_facts(shared, channel_id).await;
    let host = super::super::super::admin_host_guard::host_decision_of;
    let host = host(shared, provider, channel_id.get()).await;
    let mut settings = shared.settings.write().await;
    let current = shared
        .overrides
        .model_overrides
        .get(&channel_id)
        .map(|v| v.clone());
    if same_model_override(current.as_deref(), next_override.as_deref()) {
        return Ok(false);
    }
    let role = shared.dispatch.role_overrides.entry(channel_id);
    let model = super::effort::model_for_write(
        provider,
        channel_id,
        channel_name.as_deref(),
        &role,
        next_override.as_deref(),
    );
    let next = (model.as_deref(), cwd.as_deref());
    super::effort::check_saved_model(&settings, channel_id, provider, next)?;
    let reset = !host.is_herdr()
        && session_reset_required_for_model_change(
            provider,
            current.as_deref(),
            next_override.as_deref(),
        );
    let mut candidate = settings.clone();
    let key = channel_id.get().to_string();
    candidate.channel_relaunch_pending.remove(&key);
    match &next_override {
        Some(model) => {
            candidate.channel_model_overrides.insert(key, model.clone());
        }
        None => {
            candidate.channel_model_overrides.remove(&key);
        }
    }
    candidate.try_save_bot_settings(token)?;
    *settings = candidate;
    match next_override {
        Some(model) => {
            shared.overrides.model_overrides.insert(channel_id, model);
        }
        None => {
            shared.overrides.model_overrides.remove(&channel_id);
        }
    }
    if reset {
        shared
            .overrides
            .model_session_reset_pending
            .insert(channel_id);
    } else {
        shared
            .overrides
            .model_session_reset_pending
            .remove(&channel_id);
    }
    sync_session_reset_pending(shared, channel_id);
    Ok(true)
}

pub(in crate::services::discord) async fn update_channel_fast_mode(
    shared: &Arc<SharedData>,
    token: &str,
    mut channel_id: serenity::ChannelId,
    provider: &ProviderKind,
    enabled: bool,
    runtime_channel_id: serenity::ChannelId,
) -> io::Result<bool> {
    shared
        .check_settings_owner(provider, runtime_channel_id)
        .await?;
    let host = super::super::super::admin_host_guard::host_decision_of;
    let herdr = host(shared, provider, runtime_channel_id.get())
        .await
        .is_herdr();
    let transition;
    let mut asleep = None;
    if matches!(provider, ProviderKind::Claude) && herdr {
        use super::super::tui_passthrough::herdr_settings;
        channel_id =
            super::super::fast_mode::herdr_store_channel(runtime_channel_id, async { channel_id })
                .await;
        transition = shared.session_transition_locks.lock(runtime_channel_id);
        let held = transition.lock().await;
        if !herdr_settings::dormant(shared, runtime_channel_id).await {
            drop(held);
            let channels = (runtime_channel_id, channel_id);
            return herdr_settings::fast(shared, token, channels, Some(enabled))
                .await
                .map(|(_, changed)| changed)
                .map_err(io::Error::other);
        }
        asleep = Some(held);
    }
    if runtime_channel_id != channel_id {
        shared.check_settings_owner(provider, channel_id).await?;
    }
    let mut settings = shared.settings.write().await;
    if channel_fast_mode_enabled(shared, channel_id) == enabled
        && settings
            .channel_fast_modes
            .get(&channel_id.get().to_string())
            .copied()
            == Some(enabled)
    {
        return Ok(false);
    }
    let mut candidate = settings.clone();
    candidate
        .channel_fast_modes
        .insert(channel_id.get().to_string(), enabled);
    candidate
        .channel_fast_mode_reset_pending
        .retain(|entry| !fast_mode_reset_entry_matches_provider(entry, channel_id, provider));
    let reset = asleep.is_none() && !herdr_codex(provider, runtime_channel_id, herdr);
    if reset {
        candidate
            .channel_fast_mode_reset_pending
            .insert(fast_mode_reset_pending_key(channel_id, provider));
    }
    candidate.try_save_bot_settings(token)?;
    *settings = candidate;
    if enabled {
        shared.overrides.fast_mode_channels.insert(channel_id);
    } else {
        shared.overrides.fast_mode_channels.remove(&channel_id);
    }
    clear_fast_mode_reset_pending_for_provider(shared, channel_id, provider);
    if reset {
        shared
            .overrides
            .fast_mode_session_reset_pending
            .insert(fast_mode_reset_pending_key(channel_id, provider));
    }
    sync_session_reset_pending(shared, channel_id);
    Ok(true)
}

#[cfg(test)]
mod truthful_tests {
    use super::super::session_override_cluster_characterization_tests::{
        isolate_persistence, test_rt,
    };
    use super::*;
    use crate::services::discord::make_shared_data_for_tests;

    #[test]
    fn truthful_failed_fast_save_never_publishes_or_resets() {
        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let root = tempfile::tempdir().unwrap();
        let _env = isolate_persistence(root.path());
        std::fs::create_dir_all(root.path().join("config/bot_settings.json")).unwrap();
        let shared = make_shared_data_for_tests();
        let channel = serenity::ChannelId::new(648611);
        let rt = test_rt();
        assert!(
            rt.block_on(update_channel_fast_mode(
                &shared,
                "test-token",
                channel,
                &ProviderKind::Codex,
                true,
                channel
            ))
            .is_err()
        );
        assert!(!channel_fast_mode_enabled(&shared, channel));
        assert!(!shared.overrides.session_reset_pending.contains(&channel));
        rt.block_on(async {
            let settings = shared.settings.read().await;
            assert!(
                !settings
                    .channel_fast_modes
                    .contains_key(&channel.get().to_string())
            );
        });

        let channel = serenity::ChannelId::new(6486);
        let result = rt.block_on(update_channel_model_override(
            &shared,
            "test-token",
            channel,
            &ProviderKind::Codex,
            Some("model-a".into()),
        ));
        assert!(result.is_err());
        assert!(!shared.overrides.model_overrides.contains_key(&channel));
        assert!(!shared.overrides.session_reset_pending.contains(&channel));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn truthful_foreign_database_owner_is_named_and_blocks_before_save_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _hosts = crate::config::session_hosts::force_for_test(Some("gateway"), &[]);
        let config_root = tempfile::tempdir().unwrap();
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &config_root.path().join("missing.yaml"),
        );
        let (db, pool) = crate::services::discord::host_defer_gate::tests::postgres().await;
        super::revision_tests::seed_worker(&pool, "remote-owner", "online").await;
        sqlx::query("INSERT INTO sessions (session_key, provider, channel_id, instance_id, status, last_heartbeat) VALUES ('settings-owner', 'codex', '648640', 'remote-owner', 'idle', NOW())")
            .execute(&pool).await.unwrap();
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let channel = serenity::ChannelId::new(648640);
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
            error.to_string().contains("노드 `remote-owner` 소유"),
            "{error}"
        );
        assert!(!shared.overrides.model_overrides.contains_key(&channel));
        assert!(!shared.overrides.session_reset_pending.contains(&channel));
        pool.close().await;
        db.drop().await;
    }
}

#[cfg(test)]
mod revision_tests;

#[cfg(test)]
#[path = "provider_settings_snapshot_tests.rs"]
mod snapshot_tests;

#[cfg(test)]
#[path = "provider_settings_thread_owner_tests.rs"]
mod thread_owner_tests;
