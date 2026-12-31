use std::sync::Arc;

use crate::domain::ids::ChannelId;
use crate::services::chat::shared_state::TurnIo;

use super::HealthRegistry;
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::cluster::intake_worker::IntakeWorkerRuntime;
use crate::services::turn_orchestrator::MailboxUnreachable;

pub(super) async fn live_parent_id(
    shared: &SharedData,
    channel: ChannelId,
) -> Result<Option<String>, MailboxUnreachable> {
    let Some(snapshot) = shared.observed_mailbox(channel).await? else {
        return Ok(None);
    };
    Ok(
        match (snapshot.cancel_token, snapshot.active_user_message_id) {
            (Some(token), Some(message))
                if !snapshot.active_turn_kind.is_background()
                    && !crate::services::provider::cancel_requested(Some(&token)) =>
            {
                Some(crate::db::turns::discord_turn_id(
                    channel.get(),
                    message.get(),
                ))
            }
            _ => None,
        },
    )
}

impl HealthRegistry {
    pub async fn active_turn_id_for_channel(
        &self,
        id: u64,
        provider: &ProviderKind,
    ) -> Option<String> {
        let channel = ChannelId::new(id);
        let shared = resolve_direct_channel_shared(self, channel, provider)
            .await
            .ok()?;
        if shared.provider != *provider {
            return None;
        }
        live_parent_id(&shared, channel).await.ok()?
    }

    pub async fn active_turn_id_for_agent_channels(
        &self,
        bindings: &crate::db::agents::AgentChannelBindings,
    ) -> Option<String> {
        let resolve = |raw: &str| {
            crate::config::resolve_channel_alias(raw)
                .or_else(|| raw.parse::<u64>().ok())
                .filter(|id| *id != 0)
        };
        let mut active = None;
        for binding in bindings.all_channels() {
            let id = resolve(&binding)?;
            let provider = bindings.provider_for_request(bindings.previous.as_ref(), |other| {
                resolve(other) == Some(id)
            })?;
            let channel = ChannelId::new(id);
            let shared = resolve_direct_channel_shared(self, channel, &provider)
                .await
                .ok()?;
            if let Some(turn) = live_parent_id(&shared, channel).await.ok()? {
                if active.as_ref().is_some_and(|known| known != &turn) {
                    return None;
                }
                active = Some(turn);
            }
        }
        active
    }
}

pub(super) fn named_entries<'a>(
    entries: &'a [super::ProviderEntry],
    provider: &'a str,
) -> impl Iterator<Item = (usize, &'a super::ProviderEntry)> {
    entries
        .iter()
        .enumerate()
        .filter(move |(_, entry)| entry.name.eq_ignore_ascii_case(provider))
}

async fn find_direct_channel_shared(
    shared_candidates: &[Arc<SharedData>],
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<Option<(Arc<SharedData>, bool)>, String> {
    use crate::services::chat::{provider_handles_channel, settings as routing};
    let provider_name = owner_provider.as_str();
    let parent = ChannelId::new(crate::services::tui_o::cutover::writer_policy_channel(
        channel_id.get(),
    ));
    let mut matches = Vec::new();
    let mut probes = Vec::new();
    for shared in shared_candidates {
        let settings = shared.settings.read().await;
        if settings.allowed_channel_ids.contains(&channel_id.get()) {
            matches.push(shared);
        } else if matches.is_empty() {
            probes.push((shared, settings.clone()));
        }
    }
    let explicit = !matches.is_empty();
    if !explicit {
        let name = crate::services::channel_roles::config_projection::channel_name(parent.get());
        let bound = routing::direct_role_binding(parent, name.as_deref()).is_some();
        for (shared, s) in probes {
            let admitted = if bound || s.allowed_channel_ids.contains(&parent.get()) {
                routing::validate_bot_channel_routing(
                    &s,
                    owner_provider,
                    parent,
                    name.as_deref(),
                    false,
                )
                .is_ok()
            } else if let Some(ctx) = shared.gateway_io() {
                provider_handles_channel(&ctx, owner_provider, &s, channel_id).await
            } else {
                false
            };
            if admitted {
                matches.push(shared);
            }
        }
    }
    if matches.len() > 1 {
        let action = if explicit {
            "explicitly allow"
        } else {
            "can handle"
        };
        return Err(runtime_error(format!(
            "multiple runtimes {action} channel {channel_id} for provider {provider_name}"
        )));
    }
    if let Some(shared) = matches.pop() {
        return Ok(Some((shared.clone(), false)));
    }

    if let [shared] = shared_candidates
        && unbound_single_runtime_allowed(shared).await
    {
        return Ok(Some((shared.clone(), true)));
    }

    Ok(None)
}

fn runtime_error(error: String) -> String {
    serde_json::json!({"ok": false,"error": error}).to_string()
}

pub(super) async fn select_direct_channel_shared(
    shared_candidates: &[Arc<SharedData>],
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<(Arc<SharedData>, bool), String> {
    let provider_name = owner_provider.as_str();
    let selected =
        find_direct_channel_shared(shared_candidates, channel_id, owner_provider).await?;
    selected.ok_or_else(|| {
        runtime_error(if shared_candidates.is_empty() {
            format!("provider runtime not registered: {provider_name}")
        } else {
            format!("could not resolve a unique runtime for provider {provider_name} on channel {channel_id}")
        })
    })
}

pub(super) async fn resolve_direct_channel_runtime(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<(TurnIo, Arc<SharedData>), String> {
    let provider_name = owner_provider.as_str();
    let shared_candidates = registry.all_shared_for_provider(owner_provider).await;
    let (shared, unbound_fallback) =
        select_direct_channel_shared(&shared_candidates, channel_id, owner_provider).await?;
    let io = match shared.turn_io() {
        Some(io) => io,
        None if unbound_fallback => (registry.bots.channel)(registry, provider_name).await?,
        None => {
            return Err(runtime_error(format!(
                "matched runtime is not ready for provider {provider_name} on channel {channel_id}"
            )));
        }
    };
    Ok((io, shared))
}

pub async fn resolve_intake_worker_runtime(
    claimant: &SharedData,
    channel_id: ChannelId,
) -> Result<IntakeWorkerRuntime<SharedData>, String> {
    let registry = claimant
        .health_registry()
        .ok_or_else(|| "runner runtime registry unavailable".to_string())?;
    let shared = resolve_direct_channel_shared(&registry, channel_id, &claimant.provider).await?;
    let token = shared
        .http
        .cached_bot_token
        .get()
        .cloned()
        .ok_or_else(|| "channel owner Discord REST credentials unavailable".to_string())?;
    Ok(IntakeWorkerRuntime { shared, token })
}

impl HealthRegistry {
    pub async fn session_model(
        &self,
        channel: ChannelId,
        provider: &str,
    ) -> Option<Option<String>> {
        use crate::services::chat::models::launch::resolve_model_for_turn;
        use crate::services::session_host::surface_policy::project_status;
        if project_status(channel.get()) != Some(false) {
            return None;
        }
        let provider = ProviderKind::from_str(provider)?;
        let shared = match self.all_shared_for_provider(&provider).await.as_slice() {
            [only] => only.clone(),
            many => {
                find_direct_channel_shared(many, channel, &provider)
                    .await
                    .ok()??
                    .0
            }
        };
        Some(resolve_model_for_turn(&shared, channel, &provider).await)
    }
}

pub(super) async fn find_waiting_channel_shared(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    provider: &ProviderKind,
) -> Result<Option<Arc<SharedData>>, String> {
    let candidates = registry.all_shared_for_provider(provider).await;
    let selected = find_direct_channel_shared(&candidates, channel_id, provider).await?;
    Ok(selected.map(|(shared, _)| shared))
}

#[cfg(unix)]
pub(super) async fn resolve_confirmed_gateway_channel_shared(
    entries: &[super::ProviderEntry],
    channel: ChannelId,
    provider: &ProviderKind,
) -> Option<Arc<SharedData>> {
    let mut candidates = Vec::new();
    let mut gateway = None;
    for (_, entry) in named_entries(entries, provider.as_str()) {
        if entry.role.requires_gateway_connection() && gateway.replace(&entry.shared).is_some() {
            return None;
        }
        candidates.push(entry.shared.clone());
    }
    let gateway = gateway?;
    match find_direct_channel_shared(&candidates, channel, provider).await {
        Ok(Some((shared, false))) if Arc::ptr_eq(gateway, &shared) => Some(shared),
        _ => None,
    }
}

pub(super) async fn resolve_direct_channel_shared(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<Arc<SharedData>, String> {
    let shared_candidates = registry.all_shared_for_provider(owner_provider).await;
    select_direct_channel_shared(&shared_candidates, channel_id, owner_provider)
        .await
        .map(|(shared, _)| shared)
}

async fn unbound_single_runtime_allowed(shared: &SharedData) -> bool {
    shared.gateway_io().is_some() || shared.settings.read().await.allowed_channel_ids.is_empty()
}

#[cfg(test)]
mod direct_channel_candidate_tests {
    use crate::domain::ids::ChannelId;

    #[tokio::test]
    async fn delegation_parent_requires_one_active_bound_turn() {
        use crate::domain::ids::{MessageId, UserId};
        use crate::services::chat::{mailbox_try_start_turn, make_shared_data_for_tests};
        use crate::services::provider::CancelToken;
        use std::sync::Arc;
        let registry = crate::services::chat::outbound::registry::new_registry();
        let bindings = crate::db::agents::AgentChannelBindings {
            discord_channel_cc: Some("41".into()),
            discord_channel_cdx: Some("42".into()),
            ..Default::default()
        };
        let cc = make_shared_data_for_tests();
        let cdx = make_shared_data_for_tests();
        registry.register("claude".into(), cc.clone()).await;
        registry.register("codex".into(), cdx.clone()).await;
        assert_eq!(
            registry.active_turn_id_for_agent_channels(&bindings).await,
            None
        );
        for (shared, channel, expected) in [(&cc, 41, Some("discord:41:7")), (&cdx, 42, None)] {
            assert!(
                mailbox_try_start_turn(
                    shared,
                    ChannelId::new(channel),
                    Arc::new(CancelToken::new()),
                    UserId::new(1),
                    MessageId::new(7),
                )
                .await
            );
            assert_eq!(
                registry
                    .active_turn_id_for_agent_channels(&bindings)
                    .await
                    .as_deref(),
                expected
            );
        }
        use crate::domain::provider::ProviderKind;
        let switching = crate::db::agents::AgentChannelBindings {
            discord_channel_cc: Some("41".into()),
            selected: Some(ProviderKind::Codex),
            previous: Some(ProviderKind::Claude),
            ..Default::default()
        };
        assert_eq!(
            registry
                .active_turn_id_for_agent_channels(&switching)
                .await
                .as_deref(),
            Some("discord:41:7")
        );
    }

    #[tokio::test]
    async fn worker_claimant_uses_channel_owner_credentials_without_gateway() {
        use crate::services::chat::make_shared_data_for_tests;
        use std::sync::Arc;
        for owner_has_credentials in [true, false] {
            let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
            let mut claimant = make_shared_data_for_tests();
            Arc::get_mut(&mut claimant).unwrap().health_registry =
                std::sync::Arc::downgrade(&registry);
            let owner = make_shared_data_for_tests();
            claimant.settings.write().await.allowed_channel_ids = vec![41];
            owner.settings.write().await.allowed_channel_ids = vec![42];
            claimant
                .http
                .cached_bot_token
                .set("claimant-test-token".into())
                .unwrap();
            if owner_has_credentials {
                owner
                    .http
                    .cached_bot_token
                    .set("owner-test-token".into())
                    .unwrap();
            }
            registry.register("claude".into(), claimant.clone()).await;
            registry.register("claude".into(), owner.clone()).await;
            let resolved =
                super::resolve_intake_worker_runtime(&claimant, ChannelId::new(42)).await;
            if !owner_has_credentials {
                assert!(resolved.is_err());
                continue;
            }
            let runtime = resolved.unwrap();
            assert!(Arc::ptr_eq(&runtime.shared, &owner));
            assert_eq!(runtime.token, "owner-test-token");
            assert!(runtime.shared.http.gateway.get().is_none());
            claimant.settings.write().await.allowed_channel_ids.push(42);
            assert!(
                super::resolve_intake_worker_runtime(&claimant, ChannelId::new(42))
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn restricted_worker_cannot_take_an_unbound_channel_during_startup() {
        let shared = crate::services::chat::make_shared_data_for_tests();
        assert!(super::unbound_single_runtime_allowed(&shared).await);
        shared.settings.write().await.allowed_channel_ids = vec![41];
        assert!(!super::unbound_single_runtime_allowed(&shared).await);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod owner_runtime_for_tests {
    use super::super::HealthRegistry;
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::{SharedData, make_shared_data_for_tests};
    use std::sync::Arc;

    pub async fn registered(provider: &str) -> (Arc<HealthRegistry>, Arc<SharedData>) {
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let mut shared = make_shared_data_for_tests();
        let data = Arc::get_mut(&mut shared).unwrap();
        data.provider = ProviderKind::from_str_or_unsupported(provider);
        data.health_registry = std::sync::Arc::downgrade(&registry);
        shared
            .http
            .cached_bot_token
            .set("test-token".into())
            .unwrap();
        registry
            .register(provider.into(), Arc::clone(&shared))
            .await;
        (registry, shared)
    }
}
