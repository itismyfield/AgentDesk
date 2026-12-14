use super::*;
use crate::services::discord::{session_identity::tmux_name_from_session_key, session_locator};
use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
use crate::services::turn_host::HerdrRefusal;

pub(in super::super) enum StartKey {
    Legacy,
    Thread(Option<String>),
}

pub(super) fn persistent_routine<'a>(
    source: Option<&str>,
    metadata: Option<&'a serde_json::Value>,
) -> Option<&'a serde_json::Value> {
    valid_routine_metadata(metadata)
        .filter(|_| source == Some("routine") && !fresh_routine_turn(metadata))
}

pub(super) fn owned_thread_metadata<'a>(
    source: Option<&str>,
    metadata: Option<&'a serde_json::Value>,
) -> Option<&'a serde_json::Value> {
    if source == Some(crate::services::agents::delegation::thread_worker::SOURCE) {
        return metadata;
    }
    persistent_routine(source, metadata)
}

pub(super) async fn resolve(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    metadata: &serde_json::Value,
    parent: Option<&(ChannelId, Option<String>)>,
    source: Option<&str>,
) -> StartKey {
    let worker = source == Some(crate::services::agents::delegation::thread_worker::SOURCE);
    if worker && !provider.uses_managed_tmux_backend() {
        return StartKey::Legacy;
    }
    let policy = parent_policy(channel.get());
    let hinted = metadata_parent_channel_id(Some(metadata));
    let herdr_parent = parent
        .map(|(id, _)| *id)
        .into_iter()
        .chain(hinted.filter(|_| !metadata["discord_thread_id"].is_null()))
        .any(|id| crate::config::session_hosts::has_herdr_endpoint(id.get()));
    if !worker
        && !matches!(
            policy,
            PolicyHost::Herdr {
                via_parent: Some(_),
                ..
            } | PolicyHost::Unknown(_)
        )
        && !herdr_parent
    {
        return StartKey::Legacy;
    }
    let Some((parent, name)) = parent.filter(|(id, _)| {
        matches!(policy, PolicyHost::Herdr { via_parent: Some(routed), .. } if routed == id.get())
            || (worker && !herdr_parent && matches!(policy, PolicyHost::Tmux))
    }) else {
        return StartKey::Thread(None);
    };
    let matches_hint = |field: &str, expected: &str| {
        metadata[field].is_null() || metadata[field].as_str() == Some(expected)
    };
    if !matches_hint("parent_channel_id", &parent.to_string())
        || !matches_hint("discord_thread_id", &channel.to_string())
        || !matches_hint("provider", provider.as_str())
        || settings::resolve_role_binding(*parent, name.as_deref())
            .and_then(|binding| binding.provider)
            .is_some_and(|registered| registered != *provider)
    {
        return StartKey::Thread(None);
    }
    // Use the same unique child-channel basis as Discord intake. The current row may still
    // name an older physical pane, even when neither the parent nor child has a cached name.
    let channel_name = session_runtime::synthetic_thread_channel_name(
        name.as_deref().unwrap_or(&parent.to_string()),
        channel,
    );
    let pane = provider.build_tmux_session_name(&channel_name);
    let preferred = build_namespaced_session_key(&shared.token_hash, provider, &pane);
    StartKey::Thread(
        session_locator::verified_thread_key(shared, provider, channel.get(), preferred).await,
    )
}

impl replay_start::Request<'_> {
    pub(in super::super) async fn start_key(
        &self,
        parent: Option<&(ChannelId, Option<String>)>,
    ) -> StartKey {
        match owned_thread_metadata(self.source, self.metadata) {
            Some(metadata) => {
                resolve(
                    self.shared,
                    self.provider,
                    self.channel,
                    metadata,
                    parent,
                    self.source,
                )
                .await
            }
            None => StartKey::Legacy,
        }
    }
}

impl StartKey {
    #[cfg(unix)]
    pub(in super::super) fn is_thread(&self) -> bool {
        matches!(self, Self::Thread(_))
    }

    pub(in super::super) fn label<'a>(&self, label: Option<&'a str>) -> Option<&'a str> {
        match self {
            Self::Legacy => label,
            Self::Thread(_) => None,
        }
    }

    pub(in super::super) async fn refusal(
        &self,
        request: &replay_start::Request<'_>,
        standing: admission::Standing,
    ) -> Option<HerdrRefusal> {
        if matches!(self, Self::Thread(None)) {
            return Some(HerdrRefusal::HostedRowUnreadable {
                detail: "persistent thread session identity is unresolved".into(),
            });
        }
        admission::refusal_before_start(
            request.shared.pg_pool.as_ref(),
            request.provider,
            request.channel.get(),
            || self.read(request),
            standing,
        )
        .await
    }

    async fn read(&self, request: &replay_start::Request<'_>) -> Option<String> {
        match self {
            Self::Legacy => {
                headless_session_key(
                    request.shared,
                    request.channel,
                    request.provider,
                    request.metadata,
                    request.tmux_label,
                )
                .await
            }
            Self::Thread(key) => key.clone(),
        }
    }

    pub(in super::super) async fn register(
        &self,
        request: &replay_start::Request<'_>,
        pane: &mut Option<String>,
    ) -> (Option<String>, bool) {
        let key = self.read(request).await;
        let canonical = match self {
            Self::Thread(_) => {
                *pane = key.as_deref().and_then(tmux_name_from_session_key);
                pane.is_some()
            }
            Self::Legacy => session_locator::headless_registration(
                pane,
                key.as_deref(),
                headless_session_basis(request.metadata, request.tmux_label).is_none()
                    && request.tmux_label.is_none(),
            ),
        };
        (key, canonical)
    }
}
