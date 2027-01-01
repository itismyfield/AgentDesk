pub use self::access::{
    feature_settings_parent, inherited_launch_role, resume_channel_labels, session_endpoint,
    settings_store_channel,
};
use super::config_channel::session_reset_required_for_model_change;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::models::launch::{replaces_own_effort, same_model_override};
use std::io;
use std::sync::Arc;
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
            use crate::services::chat::queue::schedule_deferred_idle_queue_kickoff as kick;
            let Some(mailbox) = self.mailbox_peek(channel) else {
                return;
            };
            let resumed = mailbox
                .v2_request(|slot| slot.as_mut().map_or(Ok(false), |q| q.resume_waiting()))
                .await;
            match resumed {
                Ok(true) => kick(self.clone(), self.provider.clone(), channel, "settings"),
                Ok(false) => {}
                Err(error) => tracing::warn!(%channel, %error, "queue resume failed"),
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
        shared,
        provider,
        channel_id,
        channel_name.as_deref(),
        next_override.as_deref(),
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
    if matches!(provider, ProviderKind::Claude) && endpoint.is_some() {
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
