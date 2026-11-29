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

impl HealthRegistry {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirectChannelRuntimeCandidate {
    index: usize,
    explicit_channel_match: bool,
    live_channel_match: bool,
}

fn select_direct_channel_runtime_candidate(
    provider_name: &str,
    channel_id: ChannelId,
    candidates: &[DirectChannelRuntimeCandidate],
) -> Result<Option<usize>, String> {
    let explicit_matches = candidates
        .iter()
        .filter(|candidate| candidate.explicit_channel_match)
        .map(|candidate| candidate.index)
        .collect::<Vec<_>>();
    if explicit_matches.len() > 1 {
        return Err(serde_json::json!({
            "ok": false,
            "error": format!(
                "multiple runtimes explicitly allow channel {} for provider {}",
                channel_id.get(),
                provider_name
            ),
        })
        .to_string());
    }
    if let Some(index) = explicit_matches.first().copied() {
        return Ok(Some(index));
    }

    let live_matches = candidates
        .iter()
        .filter(|candidate| candidate.live_channel_match)
        .map(|candidate| candidate.index)
        .collect::<Vec<_>>();
    if live_matches.len() > 1 {
        return Err(serde_json::json!({
            "ok": false,
            "error": format!(
                "multiple runtimes can handle channel {} for provider {}",
                channel_id.get(),
                provider_name
            ),
        })
        .to_string());
    }
    Ok(live_matches.first().copied())
}

/// Why the existing owner selection picked no runtime; each carries the unchanged error body.
#[derive(Debug)]
enum DirectChannelSelectError {
    NotRegistered(String),
    Ambiguous(String),
    Vanished(String),
    Unresolved(String),
}

impl From<DirectChannelSelectError> for String {
    fn from(error: DirectChannelSelectError) -> Self {
        match error {
            DirectChannelSelectError::NotRegistered(body)
            | DirectChannelSelectError::Ambiguous(body)
            | DirectChannelSelectError::Vanished(body)
            | DirectChannelSelectError::Unresolved(body) => body,
        }
    }
}

/// The candidate verdict, with two explicit or two live owners classed as ambiguous.
fn owner_candidate(
    provider_name: &str,
    channel_id: ChannelId,
    candidates: &[DirectChannelRuntimeCandidate],
) -> Result<Option<usize>, DirectChannelSelectError> {
    select_direct_channel_runtime_candidate(provider_name, channel_id, candidates)
        .map_err(DirectChannelSelectError::Ambiguous)
}

// Explicit channel ownership is authoritative. Do not wait for Discord
// lookups on unrelated bots before resolving a configured owner. In particular,
// health snapshots have a short deadline and would otherwise report a detached
// watcher when an unrelated bot's channel lookup stalls.
#[cfg(test)]
async fn select_candidate_with_live_probe<F, Fut>(
    provider_name: &str,
    channel_id: ChannelId,
    mut candidates: Vec<DirectChannelRuntimeCandidate>,
    mut probe: F,
) -> Result<Option<usize>, String>
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    if candidates
        .iter()
        .any(|candidate| candidate.explicit_channel_match)
    {
        return select_direct_channel_runtime_candidate(provider_name, channel_id, &candidates);
    }
    for candidate in &mut candidates {
        candidate.live_channel_match = probe(candidate.index).await;
    }
    select_direct_channel_runtime_candidate(provider_name, channel_id, &candidates)
}

async fn collect_provider_runtimes(
    registry: &HealthRegistry,
    provider_name: &str,
) -> Vec<(usize, Arc<SharedData>)> {
    let providers = registry.providers.lock().await;
    providers
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.name.eq_ignore_ascii_case(provider_name))
        .map(|(index, entry)| (index, entry.shared.clone()))
        .collect::<Vec<_>>()
}

async fn select_direct_channel_shared(
    shared_candidates: &[(usize, Arc<SharedData>)],
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<(Arc<SharedData>, bool), DirectChannelSelectError> {
    let provider_name = owner_provider.as_str();

    if shared_candidates.is_empty() {
        return Err(DirectChannelSelectError::NotRegistered(
            serde_json::json!({
                "ok": false,
                "error": format!("provider runtime not registered: {}", provider_name),
            })
            .to_string(),
        ));
    }

    let mut candidate_matches = Vec::with_capacity(shared_candidates.len());
    for (index, shared) in shared_candidates {
        let settings = shared.settings.read().await.clone();
        let explicit_channel_match = settings.allowed_channel_ids.contains(&channel_id.get());
        let live_channel_match = match shared.http.cached_serenity_ctx.get() {
            Some(ctx) => {
                crate::services::discord::provider_handles_channel(
                    ctx,
                    owner_provider,
                    &settings,
                    channel_id,
                )
                .await
            }
            None => false,
        };
        candidate_matches.push(DirectChannelRuntimeCandidate {
            index: *index,
            explicit_channel_match,
            live_channel_match,
        });
    }

    if let Some(selected_index) = owner_candidate(provider_name, channel_id, &candidate_matches)? {
        let (_, shared) = shared_candidates
            .iter()
            .find(|(index, _)| *index == selected_index)
            .cloned()
            .ok_or_else(|| {
                DirectChannelSelectError::Vanished(
                    serde_json::json!({
                        "ok": false,
                        "error": format!(
                            "selected runtime index vanished for provider {} on channel {}",
                            provider_name,
                            channel_id.get()
                        ),
                    })
                    .to_string(),
                )
            })?;
        return Ok((shared, false));
    }

    if shared_candidates.len() == 1 && unbound_single_runtime_allowed(&shared_candidates[0].1).await
    {
        return Ok((shared_candidates[0].1.clone(), true));
    }

    Err(DirectChannelSelectError::Unresolved(
        serde_json::json!({
            "ok": false,
            "error": format!(
                "could not resolve a unique runtime for provider {} on channel {}",
                provider_name,
                channel_id.get()
            ),
        })
        .to_string(),
    ))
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

pub(super) async fn resolve_direct_channel_shared(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<Arc<SharedData>, String> {
    let shared_candidates = collect_provider_runtimes(registry, owner_provider.as_str()).await;
    select_direct_channel_shared(&shared_candidates, channel_id, owner_provider)
        .await
        .map(|(shared, _)| shared)
        .map_err(String::from)
}

/// Fenced custody input notices only: the existing owner selection first, then on a genuine
/// miss the unique runtime whose REST input policy (thread, then parent) accepts the channel.
pub(crate) async fn custody_input_notice_shared(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Option<Arc<SharedData>> {
    let candidates = collect_provider_runtimes(registry, provider.as_str()).await;
    let owner = select_direct_channel_shared(&candidates, channel_id, provider).await;
    rest_input_policy_fallback(owner, &candidates, channel_id, provider).await
}

async fn rest_input_policy_fallback(
    owner: Result<(Arc<SharedData>, bool), DirectChannelSelectError>,
    candidates: &[(usize, Arc<SharedData>)],
    channel_id: ChannelId,
    provider: &ProviderKind,
) -> Option<Arc<SharedData>> {
    match owner {
        Ok((shared, _)) => return Some(shared),
        // Ambiguous, unregistered and vanished owners stay refused.
        Err(DirectChannelSelectError::Unresolved(_) | DirectChannelSelectError::Ambiguous(_)) => {}
        Err(_) => return None,
    }
    let mut accepted = None;
    for (_, shared) in candidates {
        let Some(http) = shared.serenity_http_or_token_fallback() else {
            continue;
        };
        let settings = shared.settings.read().await.clone();
        let allowed =
            crate::services::discord::session_runtime::validate_rest_channel_routing_with_parent(
                &http, provider, &settings, channel_id, None,
            )
            .await
            .is_ok();
        if allowed && accepted.replace(shared.clone()).is_some() {
            return None;
        }
    }
    accepted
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
    //! #3038 Phase A characterization tests — pin the runtime-candidate
    //! selection behavior of `select_direct_channel_runtime_candidate`
    //! before the health.rs directory decomposition.

    use poise::serenity_prelude::ChannelId;

    use super::{
        DirectChannelRuntimeCandidate, select_candidate_with_live_probe,
        select_direct_channel_runtime_candidate,
    };

    fn candidate(index: usize, explicit: bool, live: bool) -> DirectChannelRuntimeCandidate {
        DirectChannelRuntimeCandidate {
            index,
            explicit_channel_match: explicit,
            live_channel_match: live,
        }
    }

    #[test]
    fn no_candidates_resolves_to_none() {
        let selected = select_direct_channel_runtime_candidate("claude", ChannelId::new(42), &[]);
        assert_eq!(selected, Ok(None));
    }

    #[test]
    fn single_explicit_match_wins_over_live_matches() {
        let candidates = [candidate(0, false, true), candidate(3, true, true)];
        let selected =
            select_direct_channel_runtime_candidate("claude", ChannelId::new(42), &candidates);
        assert_eq!(selected, Ok(Some(3)));
    }

    #[test]
    fn multiple_explicit_matches_are_ambiguous() {
        let candidates = [candidate(0, true, false), candidate(1, true, false)];
        let error =
            select_direct_channel_runtime_candidate("claude", ChannelId::new(42), &candidates)
                .unwrap_err();
        let body: serde_json::Value = serde_json::from_str(&error).unwrap();
        assert_eq!(body["ok"], false);
        assert_eq!(
            body["error"],
            "multiple runtimes explicitly allow channel 42 for provider claude"
        );
    }

    #[test]
    fn single_live_match_is_selected_without_explicit_match() {
        let candidates = [candidate(0, false, false), candidate(2, false, true)];
        let selected =
            select_direct_channel_runtime_candidate("claude", ChannelId::new(42), &candidates);
        assert_eq!(selected, Ok(Some(2)));
    }

    #[test]
    fn multiple_live_matches_are_ambiguous() {
        let candidates = [candidate(0, false, true), candidate(1, false, true)];
        let error =
            select_direct_channel_runtime_candidate("claude", ChannelId::new(42), &candidates)
                .unwrap_err();
        let body: serde_json::Value = serde_json::from_str(&error).unwrap();
        assert_eq!(body["ok"], false);
        assert_eq!(
            body["error"],
            "multiple runtimes can handle channel 42 for provider claude"
        );
    }
    #[tokio::test]
    async fn explicit_owner_does_not_wait_for_unrelated_live_probes() {
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            select_candidate_with_live_probe(
                "codex",
                ChannelId::new(42),
                vec![candidate(0, false, false), candidate(3, true, false)],
                |_| std::future::pending::<bool>(),
            ),
        )
        .await
        .expect("explicit ownership must not await Discord");
        assert_eq!(result, Ok(Some(3)));
    }

    #[tokio::test]
    async fn duplicate_explicit_owners_fail_without_live_probes() {
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            select_candidate_with_live_probe(
                "codex",
                ChannelId::new(42),
                vec![candidate(0, true, false), candidate(3, true, false)],
                |_| std::future::pending::<bool>(),
            ),
        )
        .await
        .expect("ambiguous configuration must not await Discord");
        assert!(
            result
                .unwrap_err()
                .contains("multiple runtimes explicitly allow")
        );
    }

    #[tokio::test]
    async fn unconfigured_channel_still_checks_all_live_candidates() {
        let mut probed = Vec::new();
        let result = select_candidate_with_live_probe(
            "codex",
            ChannelId::new(42),
            vec![candidate(0, false, false), candidate(3, false, false)],
            |index| {
                probed.push(index);
                std::future::ready(true)
            },
        )
        .await;
        assert_eq!(probed, vec![0, 3]);
        assert!(result.unwrap_err().contains("multiple runtimes can handle"));
    }

    #[tokio::test]
    async fn worker_claimant_uses_channel_owner_credentials_without_gateway() {
        use crate::services::discord::{health::HealthRegistry, make_shared_data_for_tests};
        use std::sync::Arc;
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
        owner
            .http
            .cached_bot_token
            .set("owner-test-token".into())
            .unwrap();
        registry.register("claude".into(), claimant.clone()).await;
        registry.register("claude".into(), owner.clone()).await;
        let runtime = super::resolve_intake_worker_runtime(&claimant, ChannelId::new(42))
            .await
            .unwrap();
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

    #[tokio::test]
    async fn worker_owner_without_rest_credentials_is_rejected() {
        use crate::services::discord::{health::HealthRegistry, make_shared_data_for_tests};
        use std::sync::Arc;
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
        registry.register("claude".into(), claimant.clone()).await;
        registry.register("claude".into(), owner).await;
        assert!(
            super::resolve_intake_worker_runtime(&claimant, ChannelId::new(42))
                .await
                .is_err()
        );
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

/// Fenced custody input notices keep every owner verdict and use the REST input policy on a miss.
#[cfg(all(test, unix))]
mod custody_input_notice_selection_tests {
    use super::{
        DirectChannelRuntimeCandidate, DirectChannelSelectError, collect_provider_runtimes,
        custody_input_notice_shared, owner_candidate, rest_input_policy_fallback,
        select_direct_channel_shared,
    };
    use crate::services::discord::custody_owner_test_support::{
        OwnerRoot, ThreadDiscord, install_standby_runtime,
    };
    use crate::services::discord::{SharedData, health::HealthRegistry};
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude::ChannelId;
    use std::sync::Arc;

    const T: u64 = 72_281_010;
    const P: u64 = 72_281_011;
    const Q: u64 = 72_281_012;

    type Runtimes = Vec<(Vec<u64>, Option<&'static str>)>;

    /// The runtime each selector picks among standby `runtimes`, and the GETs the custody one sent.
    async fn select(
        discord: &ThreadDiscord,
        runtimes: Runtimes,
    ) -> (Option<usize>, Option<usize>, usize) {
        let registry = HealthRegistry::new();
        let mut shared = Vec::new();
        for (allowed, agent) in runtimes {
            shared.push(install_standby_runtime(&registry, "claude", allowed, agent, None).await);
        }
        let index = |picked: Option<Arc<SharedData>>| {
            picked.and_then(|picked| shared.iter().position(|one| Arc::ptr_eq(one, &picked)))
        };
        let (channel, before) = (ChannelId::new(T), discord.gets());
        let custody = custody_input_notice_shared(&registry, &ProviderKind::Claude, channel).await;
        let gets = discord.gets() - before;
        let owner = registry
            .shared_for_provider_on_channel(&ProviderKind::Claude, channel)
            .await;
        (index(custody), index(owner), gets)
    }

    #[tokio::test]
    async fn custody_input_notice_selection_cases() {
        let _env = OwnerRoot::new();
        let token_only = crate::services::discord::make_shared_data_for_tests();
        token_only
            .http
            .cached_bot_token
            .set("token-only".into())
            .unwrap();
        assert!(token_only.serenity_http_or_token_fallback().is_some());

        let discord = ThreadDiscord::new(&[T], P, "p-fixture-cc").await;
        let cases = [
            ("4'-1 none registered", vec![], (None, None, 0)),
            (
                "4'-2 parent allowlist",
                vec![(vec![P], None)],
                (Some(0), None, 2),
            ),
            (
                "4'-3 REST ambiguous",
                vec![(vec![P], None), (vec![P], None)],
                (None, None, 4),
            ),
            (
                "4'-4 explicit ambiguous",
                vec![(vec![T, P], None), (vec![T], None)],
                (None, None, 0),
            ),
            (
                "4'-6 channel not allowed",
                vec![(vec![Q], None)],
                (None, None, 2),
            ),
            (
                "4'-7 agent mismatch",
                vec![(vec![P], Some("fixture-agent"))],
                (None, None, 2),
            ),
            (
                "4'-9 explicit owner",
                vec![(vec![T], None)],
                (Some(0), Some(0), 0),
            ),
            (
                "4'-10 lone unrestricted",
                vec![(vec![], None)],
                (Some(0), Some(0), 0),
            ),
        ];
        for (case, runtimes, expected) in cases {
            assert_eq!(select(&discord, runtimes).await, expected, "{case}");
        }
        drop(discord);
        let codex_parent = ThreadDiscord::new(&[T], P, "p-fixture-cdx").await;
        let picked = select(&codex_parent, vec![(vec![P], None)]).await;
        assert_eq!(picked, (None, None, 2), "4'-8 provider mismatch");
    }

    /// Two live owners stay refused; only an unresolved owner reaches the REST input policy.
    #[tokio::test]
    async fn rest_fallback_follows_only_an_unresolved_owner() {
        let _env = OwnerRoot::new();
        let discord = ThreadDiscord::new(&[T], P, "p-fixture-cc").await;
        let registry = HealthRegistry::new();
        let standby = install_standby_runtime(&registry, "claude", vec![P], None, None).await;
        let (candidates, channel) = (
            collect_provider_runtimes(&registry, "claude").await,
            ChannelId::new(T),
        );
        let live = |index| DirectChannelRuntimeCandidate {
            index,
            explicit_channel_match: false,
            live_channel_match: true,
        };
        let ambiguous = owner_candidate("claude", channel, &[live(0), live(1)]).unwrap_err();
        assert!(
            matches!(ambiguous, DirectChannelSelectError::Ambiguous(_)),
            "{ambiguous:?}"
        );
        let refused =
            rest_input_policy_fallback(Err(ambiguous), &candidates, channel, &ProviderKind::Claude);
        assert!(refused.await.is_none(), "4'-5 live ambiguity stays refused");
        assert_eq!(discord.gets(), 0);

        let unresolved =
            select_direct_channel_shared(&candidates, channel, &ProviderKind::Claude).await;
        assert!(
            matches!(unresolved, Err(DirectChannelSelectError::Unresolved(_))),
            "{:?}",
            unresolved.as_ref().err()
        );
        let picked =
            rest_input_policy_fallback(unresolved, &candidates, channel, &ProviderKind::Claude)
                .await;
        assert!(picked.is_some_and(|picked| Arc::ptr_eq(&picked, &standby)));
        assert_eq!(discord.gets(), 2);
    }
}
