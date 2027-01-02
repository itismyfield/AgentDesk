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
        let shared = resolve_existing_channel_shared(self, channel, provider)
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
            let shared = resolve_existing_channel_shared(self, channel, &provider)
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

type Found = (Arc<SharedData>, bool);

pub(super) struct ChannelBots {
    pub(super) new_input: Option<Found>,
    existing: Option<Found>,
    missing: String,
}

impl ChannelBots {
    fn for_new_input(self) -> Result<Found, String> {
        self.new_input.ok_or(self.missing)
    }

    pub(super) fn for_existing(self) -> Result<Found, String> {
        self.existing.ok_or(self.missing)
    }
}

pub(super) async fn find_channel_bots(
    shared_candidates: &[Arc<SharedData>],
    channel_id: ChannelId,
    parent: Option<ChannelId>,
    owner_provider: &ProviderKind,
) -> Result<ChannelBots, String> {
    use crate::services::chat::{
        DiscordBotSettings, provider_handles_channel, settings as routing,
    };
    use crate::services::{
        chat::session_runtime::known_thread_parent, tui_o::cutover::writer_policy_channel,
    };
    let provider_name = owner_provider.as_str();
    let asked = parent.unwrap_or(channel_id);
    let mut bots = Vec::new();
    for shared in shared_candidates {
        bots.push((shared, shared.settings.read().await.clone()));
    }
    let listing = [channel_id.get(), asked.get()]
        .into_iter()
        .find(|id| bots.iter().any(|(_, s)| s.allowed_channel_ids.contains(id)));
    let lists =
        |s: &DiscordBotSettings| listing.is_some_and(|id| s.allowed_channel_ids.contains(&id));
    bots.sort_by_key(|(_, s)| !lists(s));
    let listed = bots.iter().filter(|(_, s)| lists(s)).count();
    let sole_listed = (listed == 1).then(|| (bots[0].0.clone(), false));
    let known = (parent.map(ChannelId::get))
        .or_else(|| known_thread_parent(channel_id))
        .unwrap_or_else(|| writer_policy_channel(channel_id.get()));
    let pool = shared_candidates.iter().find_map(|s| s.pg_pool.as_ref());
    let ai = crate::db::agents::shared_channel_providers(pool, channel_id.get(), known)
        .await
        .map_err(|error| runtime_error(format!("read channel {channel_id} AI: {error}")));
    let ai = match ai {
        Err(missing) if listed == 1 => {
            return Ok(ChannelBots {
                new_input: None,
                existing: sole_listed,
                missing,
            });
        }
        ai => ai?,
    };
    let current = ai.chosen.contains(owner_provider);
    let chosen = shared_candidates.len() == 1 && current;
    let parent = ChannelId::new(ai.parent);
    let name = crate::services::channel_roles::config_projection::channel_name(parent.get());
    let bound = routing::direct_role_binding(parent, name.as_deref()).is_some();
    let decided = bound || ai.bound.is_some() || !ai.chosen.is_empty();
    let mut matches = Vec::new();
    for (position, (shared, s)) in bots.iter().enumerate() {
        let explicit = position < listed;
        if position == listed && !matches.is_empty() {
            break;
        }
        let allowed = explicit || chosen;
        let mut outside = false;
        let admitted = if allowed || bound || s.allowed_channel_ids.contains(&parent.get()) {
            outside = !explicit && !routing::bot_settings_allow_channel(s, parent);
            match routing::validate_shared_channel_routing(s, owner_provider, &ai, allowed) {
                Err(routing::BotChannelRoutingGuardFailure::ProviderMismatch) => {
                    explicit && !decided
                }
                checked => checked.is_ok(),
            }
        } else if let Some(ctx) = shared.gateway_io(asked) {
            provider_handles_channel(&ctx, owner_provider, s, asked).await
        } else {
            false
        };
        if admitted {
            matches.push(((*shared).clone(), outside));
        }
    }
    if matches.len() != 1 && listed != 1 && matches.len() + listed > 1 {
        return Err(runtime_error(format!(
            "multiple runtimes can handle channel {channel_id} for provider {provider_name}"
        )));
    }
    let owner = matches.pop().filter(|_| matches.is_empty());
    let existing = match (owner.clone().or(sole_listed), shared_candidates) {
        (None, [only]) if unbound_single_runtime_allowed(only, asked).await => {
            Some((only.clone(), true))
        }
        (found, _) => found,
    };
    Ok(ChannelBots {
        new_input: if decided || listed > 0 {
            owner
        } else {
            existing.clone()
        },
        existing,
        missing: runtime_error(if shared_candidates.is_empty() {
            format!("provider runtime not registered: {provider_name}")
        } else {
            format!(
                "could not resolve a unique runtime for provider {provider_name} on channel {channel_id}"
            )
        }),
    })
}

fn runtime_error(error: String) -> String {
    serde_json::json!({"ok": false,"error": error}).to_string()
}

pub(super) async fn resolve_existing_channel_runtime(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<(TurnIo, Arc<SharedData>), String> {
    let provider_name = owner_provider.as_str();
    let shared_candidates = registry.all_shared_for_provider(owner_provider).await;
    let (shared, unbound_fallback) =
        find_channel_bots(&shared_candidates, channel_id, None, owner_provider)
            .await?
            .for_existing()?;
    let io = match shared.turn_io(channel_id) {
        Some(io) => io,
        None if unbound_fallback => {
            ((registry.bots.messenger)(channel_id).channel)(registry, provider_name).await?
        }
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
    let known = crate::services::chat::session_runtime::known_thread_parent(channel_id)
        .unwrap_or_else(|| {
            crate::services::tui_o::cutover::writer_policy_channel(channel_id.get())
        });
    let ai = crate::db::agents::shared_channel_providers(
        claimant.pg_pool.as_ref(),
        channel_id.get(),
        known,
    )
    .await
    .map_err(|error| runtime_error(format!("read channel {channel_id} AI: {error}")))?;
    let provider = if ai.chosen.contains(&claimant.provider) {
        &claimant.provider
    } else {
        ai.chosen.first().unwrap_or(&claimant.provider)
    };
    let shared = resolve_direct_channel_shared(&registry, channel_id, provider).await?;
    let token = shared
        .http
        .cached_bot_token
        .get()
        .cloned()
        .ok_or_else(|| "channel owner Discord REST credentials unavailable".to_string())?;
    Ok(IntakeWorkerRuntime { shared, token })
}

pub(super) async fn find_waiting_channel_shared(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    provider: &ProviderKind,
) -> Result<Option<Arc<SharedData>>, String> {
    let candidates = registry.all_shared_for_provider(provider).await;
    let bots = find_channel_bots(&candidates, channel_id, None, provider).await?;
    Ok(bots.existing.map(|(shared, _)| shared))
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
    let bots = find_channel_bots(&candidates, channel, None, provider).await;
    match bots.and_then(ChannelBots::for_new_input) {
        Ok((shared, false)) if Arc::ptr_eq(gateway, &shared) => Some(shared),
        _ => None,
    }
}

pub(super) async fn resolve_direct_channel_shared(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<Arc<SharedData>, String> {
    let shared_candidates = registry.all_shared_for_provider(owner_provider).await;
    let bots = find_channel_bots(&shared_candidates, channel_id, None, owner_provider).await?;
    bots.for_new_input().map(|(shared, _)| shared)
}

pub(super) async fn resolve_existing_channel_shared(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    owner_provider: &ProviderKind,
) -> Result<Arc<SharedData>, String> {
    let shared_candidates = registry.all_shared_for_provider(owner_provider).await;
    let bots = find_channel_bots(&shared_candidates, channel_id, None, owner_provider).await?;
    bots.for_existing().map(|(shared, _)| shared)
}

async fn unbound_single_runtime_allowed(shared: &SharedData, channel_id: ChannelId) -> bool {
    shared.gateway_io(channel_id).is_some()
        || shared.settings.read().await.allowed_channel_ids.is_empty()
}

#[cfg(test)]
mod direct_channel_candidate_tests {
    use crate::domain::ids::ChannelId;

    #[tokio::test]
    async fn delegation_parent_requires_one_active_bound_turn() {
        use crate::domain::ids::{MessageId, UserId};
        use crate::services::chat::discord_fixture::make_shared_data_for_tests;
        use crate::services::chat::mailbox_try_start_turn;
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
        use crate::services::chat::discord_fixture::make_shared_data_for_tests;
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
    async fn worker_answers_with_the_shared_ai_when_its_own_config_lists_the_old_one_pg() {
        use crate::domain::provider::ProviderKind::{Claude, Codex};
        use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
        use std::sync::Arc;
        const PARENT: u64 = 11_360_001;
        const THREAD: u64 = 11_360_002;
        let config = |provider: &str| {
            let mut config = crate::config::Config::default();
            config.agents = serde_yaml::from_str(&format!(
                "- {{id: moved, name: Moved, provider: {provider}, channels: {{{provider}: {{id: '{PARENT}'}}}}}}"
            ))
            .unwrap();
            config
        };
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _live = crate::config_live_reload::test_live_guard(lock);
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        crate::services::settings::startup::sync_agents_from_config_pg(
            &pool,
            &config("codex").agents,
        )
        .await
        .unwrap();
        crate::db::agents::resolve_channel_ai(&pool, THREAD, PARENT, &Codex, None, Some(7))
            .await
            .unwrap();
        crate::config_live_reload::install(config("claude"));

        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let mut resolved = Vec::new();
        for provider in [Claude, Codex] {
            let mut worker = make_shared_data_for_tests_with_storage(Some(pool.clone()));
            let data = Arc::get_mut(&mut worker).unwrap();
            data.provider = provider.clone();
            data.health_registry = Arc::downgrade(&registry);
            worker.settings.write().await.allowed_channel_ids = vec![PARENT];
            worker
                .http
                .cached_bot_token
                .set("worker-test-token".into())
                .unwrap();
            registry
                .register(provider.as_str().into(), worker.clone())
                .await;
            let runtime =
                super::resolve_intake_worker_runtime(&worker, ChannelId::new(THREAD)).await;
            resolved.push(runtime.is_ok_and(|runtime| Arc::ptr_eq(&runtime.shared, &worker)));
        }
        pool.close().await;
        db.drop().await;
        assert_eq!(resolved, [false, true], "claude refused, codex accepted");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn every_receiving_side_gives_one_answer_for_a_parent_and_ai_pg() {
        use crate::db::agents::{channel_ai, finish_switch};
        use crate::domain::provider::ProviderKind::{self, Antigravity, Claude, Codex};
        use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
        use crate::services::chat::outbound::{bot_http, registry::new_registry};
        use crate::services::chat::session_runtime::remember_thread_parent_for_tests;
        use crate::services::chat::settings::channel_runtime_for_binding;
        use crate::services::chat::status::ThreadTurnRuntime;
        use crate::services::chat::terminal::relay_e2e::discord_mock;
        use crate::services::chat::test_fixtures::serenity_context;
        use std::sync::Arc;
        const ON_CLAUDE: u64 = 11_360_100;
        const ON_CODEX: u64 = 11_360_200;
        const ON_AGY: u64 = 11_360_300;
        const LEAVING_CLAUDE: u64 = 11_360_400;
        const NEVER_CHOSEN: u64 = 11_360_500;
        const ELSEWHERE: u64 = 11_360_900;
        let mut config = crate::config::Config::default();
        for parent in [ON_CLAUDE, ON_CODEX, ON_AGY, LEAVING_CLAUDE, NEVER_CHOSEN] {
            let agent = format!(
                "{{id: a{parent}, name: Moved, provider: claude, channels: {{claude: {{id: '{parent}'}}}}}}"
            );
            config.agents.push(serde_yaml::from_str(&agent).unwrap());
            config.discord.channel_ai_switch.push(format!("a{parent}"));
        }
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _live = crate::config_live_reload::test_live_guard(lock);
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        crate::config_live_reload::install(config.clone());
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        crate::services::settings::startup::sync_agents_from_config_pg(&pool, &config.agents)
            .await
            .unwrap();
        let mock = discord_mock::DiscordMockState::new();
        for parent in [ON_CLAUDE, ON_CODEX, ON_AGY, LEAVING_CLAUDE, NEVER_CHOSEN] {
            mock.allow_guild_channel(parent, "parent");
            mock.add_thread(parent + 1, parent);
            mock.add_thread(parent + 2, parent);
        }
        let (proxy, gateway, server) = discord_mock::start(mock).await;
        let select = async |channel: u64, from: &ProviderKind, to: &ProviderKind| {
            channel_ai(&pool, channel, channel, from, Some(to))
                .await
                .unwrap();
        };
        for (parent, steps) in [
            (ON_CLAUDE, &[][..]),
            (ON_CODEX, &[Codex][..]),
            (ON_AGY, &[Codex, Antigravity][..]),
        ] {
            let mut before = Claude;
            channel_ai(&pool, parent, parent, &Claude, None)
                .await
                .unwrap();
            for ai in steps {
                select(parent, &before, ai).await;
                finish_switch(&pool, parent, &before, ai).await.unwrap();
                before = ai.clone();
            }
            let saved = channel_ai(&pool, parent + 1, parent, &Claude, None).await;
            assert_eq!(saved.unwrap(), before);
        }
        select(LEAVING_CLAUDE, &Claude, &Antigravity).await;
        for (parent, thread) in [
            (ON_CLAUDE, ON_CLAUDE + 1),
            (ON_CODEX, ON_CODEX + 1),
            (ON_AGY, ON_AGY + 1),
            (ON_AGY, ON_AGY + 2),
            (NEVER_CHOSEN, NEVER_CHOSEN + 2),
        ] {
            remember_thread_parent_for_tests(ChannelId::new(thread), ChannelId::new(parent));
        }

        let answers = async |provider: &ProviderKind,
                             (parent, channel): (u64, u64),
                             online: bool,
                             workers: &[(u64, Option<&str>)]| {
            let registry = Arc::new(new_registry());
            let mut built = Vec::new();
            for (allowed, agent) in workers {
                let mut worker = make_shared_data_for_tests_with_storage(Some(pool.clone()));
                let data = Arc::get_mut(&mut worker).unwrap();
                data.provider = provider.clone();
                data.health_registry = Arc::downgrade(&registry);
                {
                    let mut settings = worker.settings.write().await;
                    settings.allowed_channel_ids = vec![*allowed];
                    settings.agent = agent.map(String::from);
                }
                let token = "worker-test-token".to_string();
                worker.http.cached_bot_token.set(token).unwrap();
                if online {
                    let ctx = serenity_context(proxy.clone(), gateway.clone()).await;
                    assert!(worker.http.gateway.set(bot_http::connection(ctx)).is_ok());
                }
                registry
                    .register(provider.as_str().into(), worker.clone())
                    .await;
                built.push(worker);
            }
            let channel = ChannelId::new(channel);
            let taken = super::resolve_intake_worker_runtime(&built[0], channel).await;
            if let Err(reason) = &taken {
                let provider = provider.as_str();
                assert!(
                    reason.contains(&format!("for provider {provider} on channel {channel}"))
                        || reason.contains("multiple runtimes")
                        || reason.contains("provider runtime not registered:"),
                    "{reason}"
                );
            }
            let direct = super::resolve_direct_channel_shared(&registry, channel, provider).await;
            if online {
                let stoppable = registry.shared_for_provider_on_channel(provider, channel);
                assert!(stoppable.await.is_some(), "a running turn can be stopped");
            }
            let passed = built[0].channel_runtime(channel, provider).await;
            let parent = ChannelId::new(parent);
            let mut started = direct.clone();
            if online && channel != parent {
                let read = ThreadTurnRuntime::read(&registry, parent, provider, channel).await;
                let (observed, thread) = read.unwrap();
                assert_eq!(observed, Some(parent.get()));
                started = thread.input_runtime();
            }
            let bound =
                channel_runtime_for_binding(&registry, parent, None, false, Some(provider)).await;
            [
                direct.ok(),
                taken.ok().map(|found| found.shared),
                passed.ok().map(|found| found.shared),
                started.ok(),
                bound.ok().map(|found| found.shared),
            ]
            .map(|found| {
                let found = found?;
                built.iter().position(|worker| Arc::ptr_eq(worker, &found))
            })
        };
        let outside: &[(u64, Option<&str>)] = &[(ELSEWHERE, None)];
        let mut wrong = Vec::new();
        let mut check = |case: String, found: [Option<usize>; 5], expected: [Option<usize>; 5]| {
            if found != expected {
                wrong.push((case, found, expected));
            }
        };
        for provider in [Claude, Codex, Antigravity] {
            for (place, chosen) in [
                ((ON_CLAUDE, ON_CLAUDE + 1), &[Claude][..]),
                ((ON_CODEX, ON_CODEX + 1), &[Codex][..]),
                ((ON_AGY, ON_AGY + 1), &[Antigravity][..]),
                ((ON_AGY, ON_AGY + 2), &[Antigravity][..]),
                ((LEAVING_CLAUDE, LEAVING_CLAUDE), &[Antigravity, Claude][..]),
            ] {
                let owner = chosen.contains(&provider).then_some(0);
                let (parent, channel) = place;
                let listed = |position: usize| {
                    let any = Some(position);
                    [any, owner.and(any), any, any, any]
                };
                for online in [false, true] {
                    let case = format!("{provider:?} {channel} online={online}");
                    let found = answers(&provider, place, online, outside).await;
                    check(format!("{case} outside"), found, [owner; 5]);
                    let other = [(ELSEWHERE, Some("other"))];
                    let found = answers(&provider, place, online, &other).await;
                    check(format!("{case} other agent"), found, [None; 5]);
                }
                let case = format!("{provider:?} {channel}");
                let found = answers(&provider, place, false, &[(parent, None)]).await;
                check(format!("{case} listed"), found, listed(0));
                let two = [(ELSEWHERE, None), (parent, None)];
                let found = answers(&provider, place, false, &two).await;
                check(format!("{case} one of two listed"), found, listed(1));
                let two = [(ELSEWHERE, None), (ELSEWHERE, None)];
                let found = answers(&provider, place, false, &two).await;
                check(format!("{case} two outside"), found, [None; 5]);
                let two = [(parent, None), (parent, None)];
                let found = answers(&provider, place, false, &two).await;
                check(format!("{case} two listed"), found, [None; 5]);
                let other = [(parent, Some("other"))];
                let found = answers(&provider, place, false, &other).await;
                check(format!("{case} listed by another agent"), found, [None; 5]);
                let two = [(parent, Some("other")), (parent, None)];
                let found = answers(&provider, place, false, &two).await;
                check(format!("{case} listed by two agents"), found, listed(1));
            }
            for (place, online) in [
                ((NEVER_CHOSEN, NEVER_CHOSEN), false),
                ((NEVER_CHOSEN, NEVER_CHOSEN), true),
                ((NEVER_CHOSEN, NEVER_CHOSEN + 2), false),
                ((NEVER_CHOSEN, NEVER_CHOSEN + 2), true),
                ((ELSEWHERE + 1, ELSEWHERE + 1), false),
            ] {
                let found = answers(&provider, place, online, outside).await;
                let case = format!("{provider:?} {} online={online} unchosen", place.1);
                check(case, found, [None; 5]);
            }
        }
        let bots = [(ON_AGY, Some("other")), (ON_AGY, None)];
        for (provider, worker) in [(Codex, None), (Antigravity, Some(1))] {
            let found = answers(&provider, (ON_AGY, ON_AGY), false, &bots).await;
            let case = format!("{provider:?} parent after its switch finished");
            check(case, found, [Some(1), worker, Some(1), Some(1), Some(1)]);
        }
        select(ON_AGY, &Antigravity, &Codex).await;
        finish_switch(&pool, ON_AGY, &Antigravity, &Codex)
            .await
            .unwrap();
        for (provider, expected) in [
            (Antigravity, [Some(0), Some(0), Some(0), Some(0), None]),
            (Codex, [None, None, None, None, Some(0)]),
        ] {
            let found = answers(&provider, (ON_AGY, ON_AGY + 1), true, outside).await;
            if found != expected {
                let case = format!("{provider:?} after only the parent moved");
                wrong.push((case, found, expected));
            }
        }
        pool.close().await;
        db.drop().await;
        server.abort();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[tokio::test]
    async fn restricted_worker_cannot_take_an_unbound_channel_during_startup() {
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        assert!(super::unbound_single_runtime_allowed(&shared, ChannelId::new(42)).await);
        shared.settings.write().await.allowed_channel_ids = vec![41];
        assert!(!super::unbound_single_runtime_allowed(&shared, ChannelId::new(42)).await);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod owner_runtime_for_tests {
    use super::super::HealthRegistry;
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::SharedData;
    use crate::services::chat::discord_fixture::make_shared_data_for_tests;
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
