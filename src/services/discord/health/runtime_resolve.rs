//! Extracted from `services::discord::health` (#3038 Phase A) — verbatim
//! move; behavior unchanged. Bot-HTTP resolution by name plus the
//! channel-aware direct channel runtime/shared resolver pair.

use std::sync::Arc;

use poise::serenity_prelude as serenity;
use serenity::ChannelId;

use super::HealthRegistry;
use crate::domain::bot_role::UtilityBotRole;
use crate::services::cluster::intake_worker::IntakeWorkerRuntime;
use crate::services::discord::SharedData;
use crate::services::discord::outbound::bot_http;
use crate::services::discord::shared_state::health_ports::RuntimeHealth;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::MailboxUnreachable;

/// Resolve the bot HTTP client by alias.
/// Utility aliases are parsed into a stable role before provider lookup.
pub async fn resolve_bot_http(
    registry: &HealthRegistry,
    bot: &str,
) -> Result<Arc<serenity::Http>, (&'static str, String)> {
    bot_http::resolve_bot_http(
        bot,
        |role| registry.utility_bot_http_clone(role),
        registry.provider_bot_http(bot),
    )
    .await
}

async fn live_parent_id(
    shared: &SharedData,
    channel: ChannelId,
) -> Result<Option<String>, MailboxUnreachable> {
    let Some(handle) = shared.mailbox_peek(channel) else {
        return Ok(None);
    };
    let snapshot = tokio::time::timeout(std::time::Duration::from_secs(2), handle.try_snapshot())
        .await
        .map_err(|_| MailboxUnreachable)??;
    if shared
        .mailbox_peek(channel)
        .is_none_or(|current| !current.same_actor(&handle))
    {
        return Err(MailboxUnreachable);
    }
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
    pub(crate) async fn active_turn_id_for_requester(
        &self,
        id: u64,
        provider: &ProviderKind,
        thread: Option<&super::ThreadTurnRuntime>,
    ) -> Option<String> {
        let channel = ChannelId::new(id);
        let shared = match thread {
            Some(thread) if thread.channel == channel => Arc::clone(&thread.shared),
            Some(_) => return None,
            None => resolve_direct_channel_shared(self, channel, provider)
                .await
                .ok()?,
        };
        if shared.provider != *provider {
            return None;
        }
        live_parent_id(&shared, channel).await.ok()?
    }

    pub(crate) async fn active_turn_id_for_agent_channels(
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
            let provider = bindings.provider_for_channel(|other| resolve(other) == Some(id))?;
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

    pub(super) async fn provider_bot_http(&self, bot: &str) -> Option<Arc<serenity::Http>> {
        let clients = self.discord_http.lock().await;
        for (name, http) in clients.iter() {
            if bot_names_match(name, bot) {
                return Some(http.clone());
            }
        }
        None
    }
}

pub(crate) async fn resolve_utility_bot_http(
    registry: &(impl RuntimeHealth + ?Sized),
    role: UtilityBotRole,
) -> Result<Arc<serenity::Http>, (&'static str, String)> {
    bot_http::resolve_utility_bot_http(role, registry.utility_bot_http_clone(role)).await
}

fn bot_names_match(registered: &str, requested: &str) -> bool {
    let registered = registered.trim();
    let requested = requested.trim();
    if registered == requested || registered.eq_ignore_ascii_case(requested) {
        return true;
    }

    match (
        ProviderKind::from_str(registered),
        ProviderKind::from_str(requested),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

pub(super) async fn collect_provider_runtimes(
    registry: &HealthRegistry,
    provider_name: &str,
) -> Vec<(usize, Arc<SharedData>)> {
    let providers = registry.providers.lock().await;
    named_entries(&providers, provider_name)
        .map(|(index, entry)| (index, entry.shared.clone()))
        .collect::<Vec<_>>()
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
    shared_candidates: &[(usize, Arc<SharedData>)],
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<Option<(Arc<SharedData>, bool)>, String> {
    let provider_name = owner_provider.as_str();
    let mut matches = Vec::new();
    let mut probes = Vec::new();
    for (_, shared) in shared_candidates {
        let settings = shared.settings.read().await;
        if settings.allowed_channel_ids.contains(&channel_id.get()) {
            matches.push(shared);
        } else if matches.is_empty()
            && let Some(ctx) = shared.http.cached_serenity_ctx.get()
        {
            probes.push((shared, ctx, settings.clone()));
        }
    }
    let explicit = !matches.is_empty();
    if !explicit {
        for (shared, ctx, settings) in probes {
            if crate::services::discord::provider_handles_channel(
                ctx,
                owner_provider,
                &settings,
                channel_id,
            )
            .await
            {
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
        return Err(serde_json::json!({
            "ok": false,
            "error": format!("multiple runtimes {action} channel {} for provider {provider_name}", channel_id.get()),
        }).to_string());
    }
    if let Some(shared) = matches.pop() {
        return Ok(Some((shared.clone(), false)));
    }

    if shared_candidates.len() == 1 && unbound_single_runtime_allowed(&shared_candidates[0].1).await
    {
        return Ok(Some((shared_candidates[0].1.clone(), true)));
    }

    Ok(None)
}

pub(super) async fn select_direct_channel_shared(
    shared_candidates: &[(usize, Arc<SharedData>)],
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<(Arc<SharedData>, bool), String> {
    let provider_name = owner_provider.as_str();
    if shared_candidates.is_empty() {
        return Err(serde_json::json!({
            "ok": false,
            "error": format!("provider runtime not registered: {}", provider_name),
        })
        .to_string());
    }
    if let Some(selected) =
        find_direct_channel_shared(shared_candidates, channel_id, owner_provider).await?
    {
        return Ok(selected);
    }

    Err(serde_json::json!({
        "ok": false,
        "error": format!(
            "could not resolve a unique runtime for provider {} on channel {}",
            provider_name,
            channel_id.get()
        ),
    })
    .to_string())
}

pub(super) async fn resolve_direct_channel_runtime(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<(Arc<serenity::Http>, Arc<SharedData>), String> {
    let provider_name = owner_provider.as_str();
    // Keep every candidate alive through HTTP resolution.
    let shared_candidates = collect_provider_runtimes(registry, provider_name).await;
    let (shared, unbound_fallback) =
        select_direct_channel_shared(&shared_candidates, channel_id, owner_provider).await?;
    if unbound_fallback {
        if let Some(http) = shared.serenity_http_or_token_fallback() {
            return Ok((http, shared));
        }
        let http = resolve_bot_http(registry, provider_name)
            .await
            .map_err(|(_, body)| body)?;
        return Ok((http, shared));
    }
    let http = shared.serenity_http_or_token_fallback().ok_or_else(|| {
        serde_json::json!({
            "ok": false,
            "error": format!(
                "matched runtime is not ready for provider {} on channel {}",
                provider_name,
                channel_id.get()
            ),
        })
        .to_string()
    })?;
    Ok((http, shared))
}

/// A provider queue may be polled by several bots. The claimant is not the
/// channel owner: all execution state and REST credentials must come from the
/// same channel-resolved runtime before the worker accepts the row.
pub(crate) async fn resolve_intake_worker_runtime(
    claimant: &SharedData,
    channel_id: ChannelId,
) -> Result<IntakeWorkerRuntime<SharedData>, String> {
    let registry = super::registry_for(claimant)
        .ok_or_else(|| "runner runtime registry unavailable".to_string())?;
    let (http, shared) =
        resolve_direct_channel_runtime(&registry, channel_id, &claimant.provider).await?;
    let token = shared
        .http
        .cached_bot_token
        .get()
        .cloned()
        .ok_or_else(|| "channel owner Discord REST credentials unavailable".to_string())?;
    Ok(IntakeWorkerRuntime {
        http,
        shared,
        token,
    })
}

pub(super) async fn find_waiting_channel_shared(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    provider: &ProviderKind,
) -> Result<Option<Arc<SharedData>>, String> {
    let candidates = collect_provider_runtimes(registry, provider.as_str()).await;
    let selected = find_direct_channel_shared(&candidates, channel_id, provider).await?;
    Ok(selected.map(|(shared, _)| shared))
}

#[cfg(unix)]
pub(super) async fn resolve_confirmed_gateway_channel_shared(
    entries: &[super::ProviderEntry],
    channel: ChannelId,
    provider: &ProviderKind,
) -> Option<Arc<SharedData>> {
    let candidates = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.name.eq_ignore_ascii_case(provider.as_str()))
        .map(|(index, entry)| (index, entry.shared.clone()))
        .collect::<Vec<_>>();
    let mut gateways = candidates
        .iter()
        .filter(|(index, _)| entries[*index].role.requires_gateway_connection());
    let (_, gateway) = gateways.next()?;
    if gateways.next().is_some() {
        return None;
    }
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
    let shared_candidates = collect_provider_runtimes(registry, owner_provider.as_str()).await;
    select_direct_channel_shared(&shared_candidates, channel_id, owner_provider)
        .await
        .map(|(shared, _)| shared)
}

async fn unbound_single_runtime_allowed(shared: &SharedData) -> bool {
    // During worker startup the eventual channel owner may not be registered
    // yet. A single restricted REST runtime is not proof that it owns every
    // channel. Preserve legacy gateway and unrestricted single-bot behavior.
    shared.http.cached_serenity_ctx.get().is_some()
        || shared.settings.read().await.allowed_channel_ids.is_empty()
}

#[cfg(test)]
mod direct_channel_candidate_tests {
    use poise::serenity_prelude::ChannelId;

    #[tokio::test]
    async fn delegation_parent_requires_one_active_bound_turn() {
        use crate::services::discord::{
            health::HealthRegistry, mailbox_try_start_turn, make_shared_data_for_tests,
        };
        use crate::services::provider::CancelToken;
        use poise::serenity_prelude::{MessageId, UserId};
        use std::sync::Arc;
        let registry = HealthRegistry::new();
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
    }

    #[tokio::test]
    async fn worker_claimant_uses_channel_owner_credentials_without_gateway() {
        use crate::services::discord::{health::HealthRegistry, make_shared_data_for_tests};
        use std::sync::Arc;
        for owner_has_credentials in [true, false] {
            let registry = Arc::new(HealthRegistry::new());
            let mut claimant = make_shared_data_for_tests();
            Arc::get_mut(&mut claimant).unwrap().health_registry = (&registry).into();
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
            assert!(runtime.shared.http.cached_serenity_ctx.get().is_none());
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
        let shared = crate::services::discord::make_shared_data_for_tests();
        assert!(super::unbound_single_runtime_allowed(&shared).await);
        shared.settings.write().await.allowed_channel_ids = vec![41];
        assert!(!super::unbound_single_runtime_allowed(&shared).await);
    }
}

/// A lone runtime with REST credentials, registered under `provider`, that an intake worker
/// resolves as any channel's owner.
#[cfg(test)]
pub(crate) mod owner_runtime_for_tests {
    use super::super::HealthRegistry;
    use crate::services::discord::{SharedData, make_shared_data_for_tests};
    use std::sync::Arc;

    pub(crate) async fn registered(provider: &str) -> (Arc<HealthRegistry>, Arc<SharedData>) {
        let registry = Arc::new(HealthRegistry::new());
        let mut shared = make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().health_registry = (&registry).into();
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
