use sqlx::PgPool;
use std::time::Instant;

use super::{SharedData, adk_session, session_identity::SessionIdentity};
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, resolve_session_row_pg,
};
use crate::services::provider::ProviderKind;

fn identity<'a>(hash: &'a str, channel: &'a str) -> CanonicalSessionIdentity<'a> {
    CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: hash,
        channel_id: channel,
    }
}

pub async fn current_row(
    pool: &PgPool,
    hash: &str,
    provider: &ProviderKind,
    channel: u64,
) -> Result<Option<(i64, String)>, String> {
    current_row_typed(pool, hash, provider, channel)
        .await
        .map_err(|error| format!("session locator: {error:?}"))
}

pub(super) async fn current_row_typed(
    pool: &PgPool,
    hash: &str,
    provider: &ProviderKind,
    channel: u64,
) -> Result<
    Option<(i64, String)>,
    crate::db::dispatched_session_canonical_identity::HookSessionUpsertError,
> {
    resolve_session_row_pg(
        pool,
        None,
        Some(provider.as_str()),
        Some(identity(hash, &channel.to_string())),
    )
    .await
}

/// A durable ordinary identity can vouch for its current key and its own promoted aliases.
#[cfg(unix)]
pub(super) async fn owns_completion_key(
    pool: &PgPool,
    hash: &str,
    provider: &ProviderKind,
    channel: u64,
    key: &str,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT session_key = $4 OR EXISTS (
             SELECT 1 FROM session_key_aliases
             WHERE session_id = sessions.id AND session_key = $4
         )
         FROM sessions WHERE identity_kind = 'discord_channel'
             AND provider = $1 AND discord_token_hash = $2 AND channel_id = $3",
    )
    .bind(provider.as_str())
    .bind(hash)
    .bind(channel.to_string())
    .bind(key)
    .fetch_optional(pool)
    .await
}

/// Both wire formats refer to the one stored actual name; all read evidence must converge.
pub async fn candidates(
    pool: Option<&PgPool>,
    hash: &str,
    provider: &ProviderKind,
    name: &str,
    channel: Option<u64>,
) -> Result<[String; 2], String> {
    let raw = adk_session::build_session_key_candidates(hash, provider, name);
    let channel = channel
        .or_else(|| crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(name));
    let Some(pool) = pool else {
        return Ok(raw);
    };
    candidates_pg(pool, hash, provider, raw, channel).await
}

pub(super) fn matches_namespace(
    owner: &SessionIdentity,
    hash: &str,
    provider: &ProviderKind,
) -> bool {
    !owner.namespaced
        || (owner.provider_from_key.as_deref() == Some(provider.as_str())
            && owner.token_hash.as_deref() == Some(hash))
}

pub async fn can_restore(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    key: &str,
) -> bool {
    let hash = shared.token_hash.as_str();
    let owned = |key: &str| {
        SessionIdentity::parse(key).is_some_and(|id| matches_namespace(&id, hash, provider))
    };
    if !owned(key) {
        return false;
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        return true;
    };
    let alternate = adk_session::legacy_session_key_from_namespaced(key)
        .unwrap_or_else(|| format!("{}/{hash}/{key}", provider.as_str()));
    let raw = [key.to_owned(), alternate];
    candidates_pg(pool, hash, provider, raw, Some(channel))
        .await
        .is_ok_and(|[primary, _]| owned(&primary))
}

pub(super) async fn before_deadline<T>(
    deadline: Option<Instant>,
    operation: impl Future<Output = T>,
) -> Option<T> {
    let Some(limit) = deadline else {
        return Some(operation.await);
    };
    if Instant::now() >= limit {
        return None;
    }
    let result = tokio::time::timeout_at(limit.into(), operation)
        .await
        .ok()?;
    (Instant::now() < limit).then_some(result)
}

pub(super) async fn candidates_pg(
    pool: &PgPool,
    hash: &str,
    provider: &ProviderKind,
    raw: [String; 2],
    channel: Option<u64>,
) -> Result<[String; 2], String> {
    let channel = channel.map(|id| id.to_string());
    let canonical = channel.as_deref().map(|channel| identity(hash, channel));
    let mut found = None;
    for key in &raw {
        if let Some(row) =
            resolve_session_row_pg(pool, Some(key), Some(provider.as_str()), canonical)
                .await
                .map_err(|error| format!("session locator: {error:?}"))?
        {
            if found
                .as_ref()
                .is_some_and(|existing: &(i64, String)| existing != &row)
            {
                return Err("session locator evidence diverged".into());
            }
            found = Some(row);
        }
    }
    let Some((id, primary)) = found else {
        return Ok(raw);
    };
    let owner: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT provider, discord_token_hash, channel_id FROM sessions WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())?;
    if owner
        .0
        .as_deref()
        .is_some_and(|value| value != provider.as_str())
        || owner.1.as_deref().is_some_and(|value| value != hash)
        || channel
            .as_deref()
            .zip(owner.2.as_deref())
            .is_some_and(|(expected, actual)| expected != actual)
    {
        return Err("session locator ownership does not match".into());
    }
    let parsed = SessionIdentity::parse(&primary).ok_or("invalid primary locator")?;
    let legacy = format!("{}:{}", parsed.host, parsed.tmux_name);
    let alternate = if parsed.namespaced {
        legacy
    } else {
        format!("{}/{hash}/{legacy}", provider.as_str())
    };
    if resolve_session_row_pg(pool, Some(&alternate), Some(provider.as_str()), canonical)
        .await
        .map_err(|error| format!("session locator: {error:?}"))?
        .is_some_and(|row| row.0 != id)
    {
        return Err("alternate actual locator belongs to another row".into());
    }
    Ok([primary, alternate])
}

/// Only an unlabelled physical tmux start follows the canonical row's actual name.
pub fn headless_registration(
    tmux_name: &mut Option<String>,
    session_key: Option<&str>,
    canonical: bool,
) -> bool {
    if !canonical || tmux_name.is_none() {
        return false;
    }
    *tmux_name = session_key.and_then(super::session_identity::tmux_name_from_session_key);
    true
}

pub async fn channel_key(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    preferred: String,
) -> Option<String> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Some(preferred);
    };
    let row = current_row(pool, &shared.token_hash, provider, channel)
        .await
        .ok()?;
    Some(prefer_current(shared, provider, channel, row.as_ref(), preferred).await)
}

/// A verified thread may propose a name without a registered channel binding. Its selected
/// locator must still be free or resolve to the current row for this exact channel identity.
pub async fn verified_thread_key(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    preferred: String,
) -> Option<String> {
    let pool = shared.pg_pool.as_ref()?;
    let row = current_row(pool, &shared.token_hash, provider, channel)
        .await
        .ok()?;
    let key = prefer_current(shared, provider, channel, row.as_ref(), preferred).await;
    let parsed = SessionIdentity::parse(&key)?;
    if !matches_namespace(&parsed, &shared.token_hash, provider) {
        return None;
    }
    let expected = row.filter(|(_, primary)| primary == &key);
    let located = resolve_session_row_pg(pool, Some(&key), None, None)
        .await
        .ok()?;
    (located == expected).then_some(key)
}

async fn prefer_current(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    row: Option<&(i64, String)>,
    preferred: String,
) -> String {
    let Some((id, primary)) = row else {
        return preferred;
    };
    #[cfg(unix)]
    if matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
        && super::host_defer_gate::configured_refusal(shared, provider, channel)
            .await
            .is_none()
        && unix::observe_old(*id, primary, channel)
    {
        return preferred;
    }
    #[cfg(not(unix))]
    let _ = (shared, provider, channel, id);
    primary.clone()
}

pub(super) async fn origin_deferred(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    requested: &str,
) -> bool {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return false;
    };
    match current_row(pool, &shared.token_hash, provider, channel).await {
        Ok(Some((_, primary))) => primary != requested,
        Ok(None) => false,
        Err(_) => true,
    }
}

#[cfg(unix)]
pub use unix::RegistrationScope;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn observe_old_for_tests(id: i64, key: &str, channel: u64) -> bool {
    unix::observe_old(id, key, channel)
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub use unix::{PreparedRegistration, created};

#[cfg(unix)]
mod unix {
    use super::*;
    use crate::db::dispatched_session_canonical_identity::key_promotion::{
        RegistrationSnapshot, RegistrationWitness, discover_registration_pg,
        register_hook_session_pg,
    };
    use crate::services::platform::tmux::session_inventory::{self, Inventory, Observation};
    use crate::services::tui_prompt_dedupe::binding_context::BindingContext;
    use std::{
        cell::RefCell,
        collections::HashMap,
        sync::{LazyLock, Mutex},
    };
    use tracing::Instrument;

    static OLD_HOSTS: LazyLock<Mutex<HashMap<(i64, String), Observation>>> =
        LazyLock::new(Default::default);
    thread_local! { static REGISTRATION: RefCell<Vec<Option<Pending>>> = const { RefCell::new(Vec::new()) }; }
    #[derive(Clone)]
    struct Pending {
        pool: PgPool,
        snapshot: RegistrationSnapshot,
        hash: String,
        provider: String,
        channel: u64,
        key: String,
        nonce: String,
        dispatched_origin: bool,
        expected: Observation,
    }
    fn missing(observed: &Observation, name: &str) -> bool {
        observed.current()
            && match &observed.inventory {
                Inventory::Empty(_) => true,
                Inventory::Sessions(names) => !names.iter().any(|entry| entry == name),
                Inventory::ProbeFailed(_) => false,
            }
    }
    fn local_name(key: &str) -> Option<String> {
        let parsed = super::super::session_identity::SessionIdentity::parse(key)?;
        (parsed.host == crate::services::platform::session_host_label()).then_some(parsed.tmux_name)
    }
    pub(super) fn observe_old(id: i64, key: &str, channel: u64) -> bool {
        let Some(name) = local_name(key) else {
            return false;
        };
        let observed = session_inventory::observe_inventory(channel);
        let mut old = OLD_HOSTS.lock().unwrap_or_else(|error| error.into_inner());
        if observed.current()
            && matches!(&observed.inventory, Inventory::Sessions(names) if names.contains(&name))
        {
            old.insert((id, key.to_owned()), observed);
            return false;
        }
        old.get(&(id, key.to_owned())).is_some_and(|expected| {
            expected.current() && expected.same_namespace(&observed) && missing(&observed, &name)
        })
    }

    pub struct RegistrationScope {
        _completion: crate::services::tui_prompt_dedupe::binding_context::registration::Scope,
    }

    pub struct PreparedRegistration(Option<Pending>);

    impl PreparedRegistration {
        pub async fn discover(
            pool: Option<&PgPool>,
            hash: &str,
            provider: &ProviderKind,
            channel: u64,
            name: Option<&str>,
            nonce: Option<&str>,
            origin: Option<bool>,
        ) -> Result<Self, String> {
            let (Some(pool), Some(name), Some(dispatched_origin)) = (pool, name, origin) else {
                return Ok(Self(None));
            };
            let nonce = nonce.unwrap_or_default();
            let key = adk_session::build_namespaced_session_key(hash, provider, name);
            let provider = provider.as_str();
            let snapshot =
                discover_registration_pg(pool, provider, identity(hash, &channel.to_string()))
                    .await
                    .map_err(|error| format!("registration discovery: {error:?}"))?;
            let Some(snapshot) = snapshot.filter(|row| !crate::db::dispatched_session_canonical_identity::key_promotion::same_physical_locator(&row.primary, &key)) else {
                return Ok(Self(None));
            };
            let expected = OLD_HOSTS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&(snapshot.id, snapshot.primary.clone()))
                .cloned()
                .ok_or("old host namespace is unknown")?;
            if snapshot.hosted.is_some() || nonce.trim().is_empty() {
                return Err("registration is not a fresh local tmux execution".into());
            }
            let pin =
                crate::db::dispatched_session_canonical_identity::HookSessionActorPin::Existing {
                    id: snapshot.id,
                    active_turn_nonce: snapshot.nonce.clone(),
                    status: snapshot.status.clone(),
                };
            if pin.active_for_other_actor(Some(nonce)) {
                return Err("old actor still owns the registration".into());
            }
            let old_name = local_name(&snapshot.primary).ok_or("old host is not local")?;
            let observed = session_inventory::observe_inventory(channel);
            if !expected.current()
                || !expected.same_namespace(&observed)
                || !missing(&observed, &old_name)
            {
                return Err("old execution is live or its namespace is unknown".into());
            }
            if let Some(state) = super::super::inflight::load_inflight_state_read_only_result(
                provider_kind(provider)?,
                channel,
            )
            .map_err(|error| format!("inflight witness: {error}"))?
                && state.turn_nonce.as_deref() != Some(nonce)
            {
                return Err("old inflight actor still owns the channel".into());
            }
            Ok(Self(Some(Pending {
                pool: pool.clone(),
                snapshot,
                hash: hash.to_owned(),
                provider: provider.to_owned(),
                channel,
                key,
                nonce: nonce.to_owned(),
                dispatched_origin,
                expected,
            })))
        }

        pub fn enter(self) -> RegistrationScope {
            REGISTRATION.with(|slot| slot.borrow_mut().push(self.0));
            RegistrationScope {
                _completion:
                    crate::services::tui_prompt_dedupe::binding_context::registration::enter(
                        created,
                    ),
            }
        }
    }

    impl RegistrationScope {
        pub fn enter_for_legacy_launch(
            pool: Option<&PgPool>,
            hash: &str,
            provider: &ProviderKind,
            channel: u64,
            name: Option<&str>,
            nonce: Option<&str>,
            origin: Option<bool>,
        ) -> Result<Self, String> {
            let (Some(pool), Some(name), Some(origin)) = (pool, name, origin) else {
                return Ok(PreparedRegistration(None).enter());
            };
            let pool = pool.clone();
            let (hash, provider, name, nonce) = (
                hash.to_owned(),
                provider.clone(),
                name.to_owned(),
                nonce.map(str::to_owned),
            );
            let runtime = tokio::runtime::Handle::try_current().map_err(|error| {
                format!("registration discovery has no owning runtime: {error}")
            })?;
            let deadline = crate::utils::bridge_deadline::current();
            let (send, reply) = std::sync::mpsc::sync_channel(1);
            runtime.spawn(
                async move {
                    let discovery = PreparedRegistration::discover(
                        Some(&pool),
                        &hash,
                        &provider,
                        channel,
                        Some(&name),
                        nonce.as_deref(),
                        Some(origin),
                    );
                    let result = before_deadline(deadline, discovery)
                        .await
                        .ok_or_else(|| "registration discovery deadline exceeded".to_owned())
                        .and_then(std::convert::identity);
                    let _ = send.send(result);
                }
                .instrument(crate::logging::intake_timing::carry()),
            );
            Ok(reply
                .recv()
                .map_err(|_| "registration discovery stopped")??
                .enter())
        }
    }

    impl Drop for RegistrationScope {
        fn drop(&mut self) {
            REGISTRATION.with(|slot| {
                slot.borrow_mut().pop();
            });
        }
    }

    fn provider_kind(provider: &str) -> Result<&'static ProviderKind, String> {
        static CLAUDE: ProviderKind = ProviderKind::Claude;
        static CODEX: ProviderKind = ProviderKind::Codex;
        match provider {
            "claude" => Ok(&CLAUDE),
            "codex" => Ok(&CODEX),
            _ => Err("registration provider unsupported".into()),
        }
    }

    /// The creator calls this only after publishing this incarnation's spawn marker.
    pub fn created(context: &BindingContext) -> Result<(), String> {
        let Some(pending) = REGISTRATION.with(|slot| slot.borrow().last().cloned().flatten())
        else {
            return Ok(());
        };
        let name = super::super::session_identity::tmux_name_from_session_key(&pending.key)
            .ok_or("new key has no actual name")?;
        if context.tmux_session != name {
            return Ok(());
        }
        if context.provider != pending.provider
            || context.channel_id != Some(pending.channel)
            || context.execution_nonce.is_empty()
            || !matches!(context.launch_mode.as_str(), "fresh" | "resume")
        {
            return Err("created incarnation does not match canonical registration".into());
        }
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|error| format!("registration publication has no owning runtime: {error}"))?;
        let deadline = crate::utils::bridge_deadline::current();
        let (send, reply) = std::sync::mpsc::sync_channel(1);
        runtime.spawn(
            async move {
                let result = before_deadline(deadline, publish(pending))
                    .await
                    .ok_or_else(|| "registration publication deadline exceeded".to_owned())
                    .and_then(std::convert::identity);
                let _ = send.send(result);
            }
            .instrument(crate::logging::intake_timing::carry()),
        );
        reply
            .recv()
            .map_err(|_| "registration publication stopped")?
    }

    async fn publish(pending: Pending) -> Result<(), String> {
        let old_name = local_name(&pending.snapshot.primary).ok_or("old host is not local")?;
        let cache_key = (pending.snapshot.id, pending.snapshot.primary.clone());
        let absent = || {
            let observed = session_inventory::observe_inventory(pending.channel);
            pending.expected.current()
                && pending.expected.same_namespace(&observed)
                && missing(&observed, &old_name)
        };
        let channel = pending.channel.to_string();
        let mut snapshot = pending.snapshot.clone();
        for attempt in 0..2 {
            let witness = RegistrationWitness {
                snapshot: &snapshot,
                new_key: &pending.key,
                new_nonce: &pending.nonce,
                old_host_absent: &absent,
            };
            let params = crate::db::dispatched_sessions::HookSessionUpsert {
                session_key: &pending.key,
                instance_id: None,
                agent_id: None,
                provider: &pending.provider,
                status: "turn_active",
                session_info: None,
                model: None,
                tokens: None,
                cwd: None,
                active_dispatch_id: None,
                thread_channel_id: None,
                channel_id: Some(&channel),
                claude_session_id: None,
                raw_provider_session_id: None,
                turn_start_nonce: Some(&pending.nonce),
                dispatched_origin: pending.dispatched_origin,
            };
            let result = register_hook_session_pg(
                &pending.pool,
                params,
                identity(&pending.hash, &channel),
                &witness,
            )
            .await;
            match result {
                Ok(_) => {
                    OLD_HOSTS
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .remove(&cache_key);
                    return Ok(());
                }
                Err(error) if attempt == 0 && crate::db::dispatched_session_canonical_identity::key_promotion::snapshot_changed(&error) => {
                    let next = discover_registration_pg(&pending.pool, &pending.provider, identity(&pending.hash, &channel)).await
                        .map_err(|error| format!("registration rediscovery: {error:?}"))?.ok_or("registration row disappeared")?;
                    if next.id != snapshot.id || next.primary != snapshot.primary { return Err("registration ownership changed".into()); }
                    snapshot = next;
                }
                Err(error) => return Err(format!("register created session: {error:?}")),
            }
        }
        Err("registration did not settle".into())
    }
}
