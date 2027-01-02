use crate::logging::pg_census;
use crate::services::chat::*;
use crate::services::routines::discord_port::RoutineInputClaim;
use crate::services::tui_o::channel_policy::BootChannels;
use crate::services::tui_o::{
    cutover::{self, intake_route::site_executor},
    ownership::execution,
    writer::host,
};
use futures::StreamExt as _;
use std::future::Future;
use std::time::Instant;
use tracing::Instrument as _;

use execution::OWNER_READ_TIMEOUT;

struct RefreshDiagnostic {
    held_since: Instant,
    retirement: Option<&'static str>,
}

static REFRESH_DIAGNOSTICS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::BTreeMap<(String, u64), RefreshDiagnostic>>,
> = std::sync::LazyLock::new(Default::default);

fn record_hold(provider: &str, channel: u64) {
    REFRESH_DIAGNOSTICS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry((provider.into(), channel))
        .or_insert_with(|| RefreshDiagnostic {
            held_since: Instant::now(),
            retirement: None,
        });
}

fn record_retirement(provider: &str, channel: u64, outcome: &'static str) {
    let changed = {
        let mut diagnostics = REFRESH_DIAGNOSTICS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(prior) = diagnostics.get_mut(&(provider.into(), channel)) else {
            return;
        };
        prior.retirement.replace(outcome) != Some(outcome)
    };
    if changed {
        tracing::info!(
            provider,
            channel_id = channel,
            outcome,
            "execution owner refresh retirement outcome"
        );
    }
}

fn record_readmission(provider: &str, channel: u64) {
    if cutover::intake_route::route(provider, channel)
        != cutover::intake_route::IntakeRoute::Gateway
    {
        return;
    }
    let prior = REFRESH_DIAGNOSTICS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&(provider.into(), channel));
    if let Some(prior) = prior {
        let held_ms = prior.held_since.elapsed().as_millis();
        tracing::info!(
            provider,
            channel_id = channel,
            held_ms,
            "execution owner refresh admission resumed"
        );
    }
}

async fn read_with_deadline<T, E>(
    path: &'static str,
    read: impl Future<Output = Result<T, E>>,
) -> Result<Result<T, E>, tokio::time::error::Elapsed> {
    let result = tokio::time::timeout(OWNER_READ_TIMEOUT, read).await;
    pg_census::record_outcome(
        path,
        match &result {
            Ok(Ok(_)) => "success",
            Ok(Err(_)) => "failure",
            Err(_) => "timeout",
        },
    );
    result
}

pub(crate) async fn read_mode(
    pool: &sqlx::PgPool,
    provider: &ProviderKind,
    channel: u64,
) -> Result<(), execution::ReadError> {
    if *provider == ProviderKind::Antigravity {
        return Ok(());
    }
    read_switch_mode(pool, channel).await
}

pub(crate) async fn read_switch_mode(
    pool: &sqlx::PgPool,
    channel: u64,
) -> Result<(), execution::ReadError> {
    #[cfg(windows)]
    use crate::services::chat::runtime_store::channel_prefs::restore_direct_mode as restore_mode;
    #[cfg(unix)]
    use crate::services::session_host::terminal_switch::restore_mode;
    read_with_deadline("owner_execution.mode", restore_mode(pool, channel))
        .await
        .unwrap_or_else(|_| {
            let error = Err("channel mode PG read timed out".into());
            #[cfg(windows)]
            let error = crate::services::session_host::terminal_choice::restored(error);
            error
        })
        .map_err(execution::ReadError::temporary)
}

pub(super) fn read_limit(pool: Option<&sqlx::PgPool>) -> tokio::sync::Semaphore {
    let limit = pool.map_or(1, |pool| pool.options().get_max_connections() / 2);
    tokio::sync::Semaphore::new(limit.clamp(1, 8) as usize)
}

pub async fn prepare(provider: &ProviderKind, pool: Option<&sqlx::PgPool>) {
    let Some(snapshot) = cutover::boot_snapshot() else {
        return;
    };
    let Some(channels) = local_channels(&snapshot, provider) else {
        return;
    };
    prepare_channels(snapshot, provider, pool, channels, &read_limit(pool)).await;
}

pub(super) async fn prepare_queued(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    queued: &std::collections::HashSet<ChannelId>,
    reads: &tokio::sync::Semaphore,
) {
    let Some(snapshot) = cutover::boot_snapshot() else {
        return;
    };
    let channels = queued
        .iter()
        .map(|id| id.get())
        .filter(|&id| snapshot.execution_for(id, provider.as_str()).is_none())
        .collect();
    prepare_channels(snapshot, provider, pool, channels, reads).await;
}

async fn prepare_channels(
    snapshot: BootChannels,
    provider: &ProviderKind,
    pool: Option<&sqlx::PgPool>,
    channels: Vec<u64>,
    reads: &tokio::sync::Semaphore,
) {
    if channels.is_empty() {
        return;
    }
    let local = super::instance::local_id(snapshot.configured_id(), Duration::from_secs(10)).await;
    let local = &local;
    let snapshot = &snapshot;
    let read = |channel| async move {
        let guard = snapshot.lock_execution_refresh(channel).await;
        let _read = reads.acquire().await;
        let result = match (pool, local) {
            (Some(pool), Ok(local)) => {
                let name = provider.as_str();
                let home = site_executor(name, channel);
                let read =
                    execution::read_observation_at(pool, name, channel, local, home.as_deref());
                let read = read_with_deadline("owner_execution.prepare", read)
                    .await
                    .map_err(|_| {
                        execution::ReadError::temporary("execution owner PG read timed out")
                    })
                    .and_then(|r| r);
                read_mode(pool, provider, channel).await.and(read)
            }
            (None, _) => Err(execution::ReadError::temporary(
                "execution owner PG pool unavailable",
            )),
            (_, Err(reason)) => Err(execution::ReadError::temporary(reason)),
        };
        (channel, result, guard)
    };
    let mut reading: futures::stream::FuturesUnordered<_> =
        channels.into_iter().map(read).collect();
    while let Some((channel, result, _guard)) = reading.next().await {
        if let Err(error) = &result {
            record_hold(provider.as_str(), channel);
            if error.remote_owner.is_none() {
                tracing::warn!(provider=provider.as_str(),channel_id=channel,reason=%error.reason,"execution restore held");
            }
        }
        snapshot.observe_for(provider.as_str(), channel, result);
    }
}

#[cfg(test)]
#[path = "owner_execution/tests/mod.rs"]
mod tests;

pub fn gateway_transport_lost(shared: &SharedData) {
    shared.restart.legacy_lease_lost();
}

pub(in crate::services::chat) async fn claim_routine(
    pool: &sqlx::PgPool,
    provider: &ProviderKind,
    (parent, channel): (u64, u64),
    admission: &RoutineInputClaim,
) -> Result<(), String> {
    use crate::services::cluster::intake_router_hook::owner_record::{
        AcquireOutcome, OwnerIdentity, acquire_owner_in_tx, custody, read_latest_owner_in_tx,
    };
    let denied = |error: anyhow::Error| error.to_string();
    let name = provider.as_str();
    let Some(snapshot) = cutover::boot_snapshot() else {
        return admission.check().await.map_err(denied);
    };
    let Ok(local) = super::instance::local_id(snapshot.configured_id(), Duration::ZERO).await
    else {
        return admission.check().await.map_err(denied);
    };
    if site_executor(name, parent).is_none_or(|home| home == local) {
        return admission.check().await.map_err(denied);
    }
    if !admission.is_routine() {
        admission.check().await.map_err(denied)?;
    }
    let identity = OwnerIdentity::new(name, &channel.to_string());
    let unavailable = |error: sqlx::Error| error.to_string();
    let mut tx = pool.begin().await.map_err(unavailable)?;
    custody::lock(&mut tx, &identity)
        .await
        .map_err(unavailable)?;
    let owner = read_latest_owner_in_tx(&mut tx, &identity)
        .await
        .map_err(unavailable)?
        .filter(|owner| owner.status == "active");
    if let Some(other) = owner
        .as_ref()
        .filter(|owner| owner.owner_instance_id != local)
    {
        return Err(format!(
            "channel execution owner is {}",
            other.owner_instance_id
        ));
    }
    admission.check_in_tx(&mut tx).await.map_err(denied)?;
    if owner.is_none()
        && let AcquireOutcome::Blocked { reason } = acquire_owner_in_tx(&mut tx, &identity, &local)
            .await
            .map_err(unavailable)?
    {
        return Err(reason);
    }
    tx.commit().await.map_err(unavailable)?;
    let _refresh = snapshot.lock_execution_refresh(channel).await;
    let installed = snapshot
        .execution_for(channel, name)
        .and_then(|view| view.permit.ok())
        .is_some_and(|permit| {
            permit.executor == local && permit.gate().current().epoch().is_some()
        });
    if installed {
        return Ok(());
    }
    let read = async {
        read_mode(pool, provider, channel).await?;
        let home = site_executor(name, channel);
        execution::read_observation_at(pool, name, channel, &local, home.as_deref()).await
    };
    let permit = read
        .await
        .map_err(|error| error.reason)?
        .ok_or("channel execution owner is not confirmed")?;
    snapshot.observe_for(name, channel, Ok(Some(permit)));
    remember_installed(&snapshot, provider, channel);
    Ok(())
}

#[derive(PartialEq)]
struct Authority {
    managed: bool,
    external: bool,
    owner: Option<(String, i64)>,
    binding: Option<execution::SessionRef>,
}

async fn read_authority(
    read_pool: &sqlx::PgPool,
    provider: &str,
    channels: &[u64],
) -> Option<std::collections::HashMap<u64, Authority>> {
    let ids: Vec<String> = channels.iter().map(u64::to_string).collect();
    let policies: Vec<_> = channels
        .iter()
        .map(|&id| cutover::writer_policy_channel(id).to_string())
        .collect();
    let read = sqlx::query_as::<
        _,
        (
            String,
            bool,
            bool,
            Option<String>,
            Option<i64>,
            Option<serde_json::Value>,
        ),
    >(
        sqlx::AssertSqlSafe(format!("WITH managed AS MATERIALIZED (
             SELECT DISTINCT channel_id FROM intake_outbox d
             WHERE provider = $1 AND channel_id = ANY($2::TEXT[])
               AND routing_receipt_id IS NOT NULL
               AND (routing_state='admitted' OR EXISTS(SELECT 1 FROM intake_session_owners WHERE provider=$1 AND raw_channel_id=d.channel_id))
         )
         SELECT c.ch, m.channel_id IS NOT NULL OR COALESCE(p.project_run_id,p.project_handoff_id) IS NOT NULL OR (h.home_instance_id IS NOT NULL AND o.generation IS NOT NULL),
                x.record -> 'ownership' IS NOT NULL,
                o.owner_instance_id, o.generation, x.record
         FROM UNNEST($2::TEXT[], $3::TEXT[]) AS c(ch, policy)
         LEFT JOIN managed m ON m.channel_id = c.ch
         LEFT JOIN {homes} h ON h.raw_channel_id=c.policy
         LEFT JOIN LATERAL (
             SELECT hosted_execution AS record FROM sessions
             WHERE channel_id=c.ch AND hosted_execution IS NOT NULL
               AND (provider=$1 OR hosted_execution -> 'ownership' IS NOT NULL)
             ORDER BY (hosted_execution -> 'ownership' IS NOT NULL) DESC, id DESC LIMIT 1
         ) x ON TRUE
         LEFT JOIN LATERAL adk_latest_owner($1,c.ch) o ON o.status='active'
         LEFT JOIN intake_session_owners p ON p.provider=$1 AND p.raw_channel_id=c.ch
            AND p.generation=o.generation AND COALESCE(p.project_run_id,p.project_handoff_id) IS NOT NULL AND p.routing_cleanup IS NULL", homes = crate::db::channel_home_preferences::CHANNEL_HOMES_SQL)),
    )
    .bind(provider)
    .bind(&ids)
    .bind(&policies)
    .fetch_all(read_pool)
    .instrument(pg_census::path("owner_cleanup.execution_authority"));
    let Ok(Ok(rows)) = read_with_deadline("owner_cleanup.execution_authority", read).await else {
        return None;
    };
    let rows =
        rows.into_iter()
            .filter_map(|(ch, managed, external, executor, generation, binding)| {
                let binding = executor.as_deref().and_then(|node| {
                    execution::SessionRef::from_hosted(binding.as_ref(), provider, &ch, node).ok()
                });
                let channel = ch.parse().ok()?;
                let away = executor.as_deref().is_some_and(|node| {
                    site_executor(provider, channel).is_some_and(|home| home != node)
                });
                Some((
                    channel,
                    Authority {
                        managed: managed || away,
                        external,
                        owner: executor.zip(generation),
                        binding,
                    },
                ))
            });
    Some(rows.collect())
}

type Installed = std::collections::HashMap<(String, u64), std::sync::Weak<execution::OwnerPermit>>;
static INSTALLED: std::sync::LazyLock<std::sync::Mutex<Installed>> =
    std::sync::LazyLock::new(Default::default);

fn remember_installed(
    snapshot: &crate::services::tui_o::channel_policy::BootChannels,
    provider: &ProviderKind,
    channel: u64,
) {
    let permit = snapshot
        .execution_for(channel, provider.as_str())
        .and_then(|view| view.permit.ok());
    let mut installed = INSTALLED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = (provider.as_str().to_owned(), channel);
    match permit {
        Some(permit) => {
            installed.insert(key, Arc::downgrade(&permit));
        }
        None => {
            installed.remove(&key);
        }
    }
}

fn settled(
    snapshot: &crate::services::tui_o::channel_policy::BootChannels,
    provider: &ProviderKind,
    channel: u64,
    local: &str,
    authority: &Authority,
) -> bool {
    let view = snapshot.execution_for(channel, provider.as_str());
    if authority.external {
        return view.is_some_and(|view| view.refuses_execution());
    }
    let Some((executor, generation)) = &authority.owner else {
        return view.is_none() && !authority.managed;
    };
    if !authority.managed && executor == local {
        return view.is_none();
    }
    let Some(view) = view else {
        return false;
    };
    if executor != local {
        let remote = format!("channel execution owner is {executor}");
        return !executor.trim().is_empty() && view.permit.as_ref().err() == Some(&remote);
    }
    let Ok(permit) = &view.permit else {
        return false;
    };
    INSTALLED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&(provider.as_str().into(), channel))
        .is_some_and(|held| std::sync::Weak::ptr_eq(held, &Arc::downgrade(permit)))
        && authority.binding.as_ref() == Some(&permit.session_ref)
        && permit.executor == local
        && permit.generation == *generation
        && permit.gate().current().epoch().is_some()
}

#[derive(Default)]
pub struct Settled(std::collections::HashMap<u64, Authority>);

fn local_channels(
    snapshot: &crate::services::tui_o::channel_policy::BootChannels,
    provider: &ProviderKind,
) -> Option<Vec<u64>> {
    if !provider.is_supported()
        || *provider == ProviderKind::Antigravity && !snapshot.agy_acp_enabled()
    {
        return None;
    }
    snapshot.refresh_child_records();
    let channels = snapshot
        .proactive_channels()
        .into_iter()
        .chain(snapshot.agy_destinations())
        .filter(|&channel| snapshot.receives(channel))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    Some(channels)
}

impl Settled {
    pub(super) async fn unchanged(
        &self,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        writers: bool,
    ) -> bool {
        let Some(snapshot) = cutover::boot_snapshot() else {
            return self.0.is_empty();
        };
        let Some(channels) = local_channels(&snapshot, provider) else {
            return self.0.is_empty();
        };
        let Ok(local) = super::instance::local_id(snapshot.configured_id(), Duration::ZERO).await
        else {
            return false;
        };
        if channels.len() != self.0.len()
            || !channels.iter().all(|&channel| {
                self.0.get(&channel).is_some_and(|authority| {
                    settled(&snapshot, provider, channel, &local, authority)
                })
            })
        {
            return false;
        }
        if channels.iter().all(|&channel| {
            snapshot.pane_provider(channel) != Some(provider.as_str())
                || snapshot.writer_aligned(channel)
                || snapshot
                    .execution_for(channel, provider.as_str())
                    .is_some_and(|view| view.permit.is_err())
        }) {
            return true;
        }
        let missing = |owned: host::OwnedChannels| {
            owned.into_iter().any(|(channel, _, candidate)| {
                candidate.is_some()
                    && self.0.contains_key(&channel)
                    && !snapshot.writer_aligned(channel)
            })
        };
        !(writers && missing(execution_candidates())
            || gateway_candidates(shared, provider)
                .await
                .is_some_and(missing))
    }
}

#[cfg(any(test, feature = "test-support"))]
pub async fn refresh(provider: &ProviderKind, pool: Option<&sqlx::PgPool>) -> Option<Settled> {
    refresh_on(provider, pool, |_| std::future::ready(())).await
}

pub(in crate::services::chat) async fn refresh_on<F: Future<Output = ()>>(
    provider: &ProviderKind,
    pool: Option<&sqlx::PgPool>,
    wake: impl Fn(ChannelId) -> F,
) -> Option<Settled> {
    let Some(snapshot) = cutover::boot_snapshot() else {
        return Some(Settled::default());
    };
    let Some(channels) = local_channels(&snapshot, provider) else {
        return Some(Settled::default());
    };
    if channels.is_empty() {
        return Some(Settled::default());
    }
    let local = super::instance::local_id(snapshot.configured_id(), Duration::from_secs(10)).await;
    let authority = match (pool, &local) {
        (Some(pool), Ok(_)) => {
            let read_pool = snapshot.execution_read_pool(pool);
            read_authority(&read_pool, provider.as_str(), &channels).await
        }
        _ => None,
    };
    let stable = |channel| {
        authority
            .as_ref()
            .and_then(|all| all.get(&channel))
            .zip(local.as_ref().ok())
            .is_some_and(|(row, local)| settled(&snapshot, provider, channel, local, row))
    };
    let readiness = crate::services::tui_o::writer::host::process_readiness();
    let retire_writer =
        |channel| tokio::time::timeout(Duration::from_secs(3), readiness.retire(channel));
    let owns_writer = |channel| {
        readiness.hosted_kind(channel).is_some_and(|kind| {
            Some(kind) == cutover::intake_route::provider_kind(provider.as_str())
        })
    };
    let mut changed = Vec::new();
    for channel in channels {
        if snapshot.pane_provider(channel) == Some(provider.as_str())
            && let Some(generation) = readiness.hosted_by(channel)
            && !snapshot.writer_aligned(channel)
            && matches!(host::no_debt(channel, &[]).await, Ok((_, None)))
            && readiness.hosted_by(channel) == Some(generation)
        {
            snapshot.finish_writer_recovery(channel);
            if !snapshot.writer_aligned(channel) {
                let _ = retire_writer(channel).await;
            }
        }
        if stable(channel) {
            match snapshot.execution_for(channel, provider.as_str()) {
                Some(view) if view.permit.is_err() => record_hold(provider.as_str(), channel),
                _ => record_readmission(provider.as_str(), channel),
            }
            continue;
        }
        changed.push(channel);
        let _refresh = snapshot.lock_execution_refresh(channel).await;
        let (result, pool_wait_us, execution_us) = match (pool, &local) {
            (Some(pool), Ok(local)) => {
                let read_pool = snapshot.execution_read_pool(pool);
                let (result, pool_wait_us, execution_us) = execution::read_refresh(
                    pool,
                    &read_pool,
                    provider.as_str(),
                    channel,
                    local,
                    site_executor(provider.as_str(), channel).as_deref(),
                )
                .await;
                let result = read_mode(&read_pool, provider, channel).await.and(result);
                (result, Some(pool_wait_us), execution_us)
            }
            (None, _) => (
                Err(execution::ReadError::temporary(
                    "execution owner PG pool unavailable",
                )),
                None,
                None,
            ),
            (_, Err(reason)) => (Err(execution::ReadError::temporary(reason)), None, None),
        };
        let permit = match result {
            Err(error) => {
                record_hold(provider.as_str(), channel);
                let held = snapshot
                    .execution_for(channel, provider.as_str())
                    .and_then(|view| view.permit.err());
                let changed_owner = held.as_deref() != Some(error.reason.as_str());
                if changed_owner && error.remote_owner.is_none() {
                    tracing::warn!(
                        provider = provider.as_str(),
                        channel_id = channel,
                        reason = %error.reason,
                        temporary = error.temporary,
                        ?pool_wait_us,
                        ?execution_us,
                        "execution owner refresh read failed"
                    );
                }
                let retire = !error.temporary;
                let remote = changed_owner && error.remote_owner.is_some();
                snapshot.suspend_execution_observation(provider.as_str(), channel, error);
                if remote {
                    wake(ChannelId::new(channel)).await;
                }
                if retire && owns_writer(channel) {
                    let _ = retire_writer(channel).await;
                }
                continue;
            }
            Ok(permit) => permit,
        };
        if snapshot.resume_for(provider.as_str(), channel, permit.as_ref()) {
            remember_installed(&snapshot, provider, channel);
            record_readmission(provider.as_str(), channel);
            continue;
        }
        if permit.is_some() || snapshot.execution_for(channel, provider.as_str()).is_some() {
            record_hold(provider.as_str(), channel);
            if let Some(old) = snapshot
                .execution_for(channel, provider.as_str())
                .and_then(|view| view.verified())
            {
                old.gate().close();
            }
            snapshot.suspend_execution_observation(
                provider.as_str(),
                channel,
                execution::ReadError::temporary("execution identity changed"),
            );
            if owns_writer(channel) && retire_writer(channel).await.is_err() {
                record_retirement(provider.as_str(), channel, "wait_timeout_continue");
                continue;
            }
            record_retirement(provider.as_str(), channel, "retired_host_install");
        }
        snapshot.observe_for(provider.as_str(), channel, Ok(permit));
        remember_installed(&snapshot, provider, channel);
        record_readmission(provider.as_str(), channel);
    }
    let all_settled = changed.into_iter().all(stable);
    authority.filter(|_| all_settled).map(Settled)
}

pub fn execution_candidates() -> host::OwnedChannels {
    let snapshot = crate::services::tui_o::cutover::boot_snapshot();
    crate::services::tui_o::cutover::boot_ownership()
        .into_iter()
        .filter(|(ch, _, _)| {
            snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.execution(*ch).is_some())
        })
        .collect()
}

pub async fn gateway_candidates(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) -> Option<host::OwnedChannels> {
    let serving = || {
        !shared
            .restart
            .shutting_down
            .load(std::sync::atomic::Ordering::Acquire)
            && !shared
                .restart
                .restart_pending
                .load(std::sync::atomic::Ordering::Acquire)
    };
    if &shared.provider != provider || !serving() {
        return None;
    }
    let registry = shared.health_registry()?;
    let gate = crate::services::tui_o::ownership::gate(provider.as_str());
    let observed = gate.current();
    if !matches!(
        observed,
        crate::services::tui_o::ownership::GatewayOwnership::Owned { .. }
    ) {
        return None;
    }
    let allowed = shared.settings.read().await.allowed_channel_ids.clone();
    let entries = registry.provider_entries_snapshot().await;
    let mut gateways = entries.iter().filter(|entry| {
        entry.role == status::ProviderRuntimeRole::Gateway
            && entry.name.eq_ignore_ascii_case(provider.as_str())
    });
    if !gateways
        .next()
        .is_some_and(|entry| Arc::ptr_eq(&entry.shared, shared))
        || gateways.next().is_some()
    {
        return None;
    }
    let snapshot = crate::services::tui_o::cutover::boot_snapshot()?;
    let owned = crate::services::tui_o::cutover::boot_ownership()
        .into_iter()
        .filter(|(channel, _, _)| {
            snapshot.execution(*channel).is_none()
                && (allowed.is_empty()
                    || allowed.contains(&snapshot.writer_policy_channel(*channel)))
        })
        .collect();
    if !serving() || gate.current() != observed {
        return None;
    }
    Some(owned)
}
