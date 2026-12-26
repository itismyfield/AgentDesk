use super::*;
use crate::logging::pg_census;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::{cutover, ownership::execution};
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

pub(in crate::services::discord) async fn prepare(
    provider: &ProviderKind,
    pool: Option<&sqlx::PgPool>,
) {
    let Some(snapshot) = cutover::boot_snapshot() else {
        return;
    };
    let Some(kind) = tui_kind(provider) else {
        return;
    };
    seed_external(&snapshot, provider, kind, pool).await;
    let channels: Vec<_> = snapshot
        .proactive_channels()
        .into_iter()
        .filter(|ch| snapshot.kind(*ch) == Some(kind))
        .collect();
    if channels.is_empty() {
        return;
    }
    let local =
        super::o_writer_host::local_id(snapshot.configured_id(), Duration::from_secs(10)).await;
    let local = &local;
    let limit = pool.map_or(1, |pool| pool.options().get_max_connections() / 2);
    let read = |channel| async move {
        let result = match (pool, local) {
            (Some(pool), Ok(local)) => {
                let read = execution::read_observation(pool, provider.as_str(), channel, local);
                read_with_deadline("owner_execution.prepare", read)
                    .await
                    .map_err(|_| {
                        execution::ReadError::temporary("execution owner PG read timed out")
                    })
                    .and_then(|r| r)
            }
            (None, _) => Err(execution::ReadError::temporary(
                "execution owner PG pool unavailable",
            )),
            (_, Err(reason)) => Err(execution::ReadError::temporary(reason)),
        };
        (channel, result)
    };
    let mut reads = futures::stream::iter(channels)
        .map(read)
        .buffer_unordered(limit.clamp(1, 8) as usize);
    while let Some((channel, result)) = reads.next().await {
        if let Err(error) = &result {
            record_hold(provider.as_str(), channel);
            tracing::warn!(provider=provider.as_str(),channel_id=channel,reason=%error.reason,"execution restore held");
        }
        snapshot.install_execution_observation(channel, result);
    }
}

fn tui_kind(provider: &ProviderKind) -> Option<RuntimeHandoffKind> {
    match provider {
        ProviderKind::Claude => Some(RuntimeHandoffKind::ClaudeTui),
        ProviderKind::Codex => Some(RuntimeHandoffKind::CodexTui),
        _ => None,
    }
}

async fn seed_external(
    snapshot: &crate::services::tui_o::channel_policy::BootChannels,
    provider: &ProviderKind,
    kind: RuntimeHandoffKind,
    pool: Option<&sqlx::PgPool>,
) {
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, external};
    use crate::services::session_host::{adopted, registry};
    let (Some(pool), Some(local)) = (pool, snapshot.configured_id()) else {
        return;
    };
    let read_pool = snapshot.execution_read_pool(pool);
    let read_at = adopted::revision();
    let read = external::list_external_pg(&read_pool, &["bound"]);
    let Ok(Ok(rows)) = read_with_deadline("owner_execution.external", read).await else {
        return;
    };
    let bound: Vec<_> = rows
        .into_iter()
        .filter_map(|row| match row.record {
            HostedRecord::Known(record) => Some(*record),
            _ => None,
        })
        .filter(|record| {
            record.owner.provider == provider.as_str() && record.owner.owner_node == local
        })
        .collect();
    adopted::retain_bound(provider.as_str(), read_at, &bound);
    for record in bound {
        snapshot.adopt_external_thread(&record, kind);
        if adopted::by_nonce(provider.as_str(), &record.execution_nonce).is_none() {
            adopted::register(record, registry::adopted_pane, pool);
        }
    }
}

#[cfg(all(test, unix))]
mod child_view_tests;
#[cfg(test)]
mod tests;

pub(super) fn gateway_transport_lost(shared: &SharedData) {
    shared.restart.legacy_lease_lost();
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
        "WITH managed AS MATERIALIZED (
             SELECT DISTINCT channel_id FROM intake_outbox
             WHERE provider = $1 AND channel_id = ANY($2::TEXT[])
               AND routing_receipt_id IS NOT NULL
         ), active_owners AS MATERIALIZED (
             SELECT raw_channel_id, owner_instance_id, generation FROM intake_session_owners
             WHERE provider = $1 AND status = 'active' AND raw_channel_id = ANY($2::TEXT[])
         )
         SELECT c.ch, m.channel_id IS NOT NULL OR (h.home_instance_id IS NOT NULL AND o.generation IS NOT NULL)
                  OR x.record -> 'ownership' IS NOT NULL, x.record -> 'ownership' IS NOT NULL,
                o.owner_instance_id, o.generation, x.record
         FROM UNNEST($2::TEXT[], $3::TEXT[]) AS c(ch, policy)
         LEFT JOIN managed m ON m.channel_id = c.ch
         LEFT JOIN channel_home_preferences h ON h.provider=$1 AND h.raw_channel_id=c.policy
         LEFT JOIN LATERAL (
             SELECT hosted_execution AS record FROM sessions
             WHERE channel_id=c.ch AND hosted_execution IS NOT NULL
               AND (provider=$1 OR hosted_execution -> 'ownership' IS NOT NULL)
             ORDER BY (hosted_execution -> 'ownership' IS NOT NULL) DESC, id DESC LIMIT 1
         ) x ON TRUE
         LEFT JOIN active_owners o ON o.raw_channel_id = c.ch",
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
                Some((
                    ch.parse().ok()?,
                    Authority {
                        managed,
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
        .execution(channel)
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

async fn proven_external(channels: &[u64]) -> std::collections::HashSet<u64> {
    let mut proven = std::collections::HashSet::new();
    for &channel in channels {
        if let Some(record) = crate::services::session_host::adopted::by_channel(channel)
            && crate::services::session_host::adopted::standing(&record)
                .await
                .is_ok()
        {
            proven.insert(channel);
        }
    }
    proven
}

fn settled(
    snapshot: &crate::services::tui_o::channel_policy::BootChannels,
    provider: &ProviderKind,
    channel: u64,
    local: &str,
    authority: &Authority,
    proven: &std::collections::HashSet<u64>,
) -> bool {
    let view = snapshot.execution(channel);
    let Some((executor, generation)) = &authority.owner else {
        return match view {
            Some(view) => authority.external && view.refuses_execution(),
            None => !authority.managed,
        };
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
        && (!authority.external || proven.contains(&channel))
        && permit.executor == local
        && permit.generation == *generation
        && permit.gate().current().epoch().is_some()
}

#[derive(Default)]
pub(super) struct Settled(std::collections::HashMap<u64, Authority>);

fn local_channels(
    snapshot: &crate::services::tui_o::channel_policy::BootChannels,
    provider: &ProviderKind,
) -> Option<Vec<u64>> {
    snapshot.refresh_child_records();
    let kind = tui_kind(provider)?;
    let channels = snapshot
        .proactive_channels()
        .into_iter()
        .filter(|channel| snapshot.kind(*channel) == Some(kind))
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
        use super::o_writer_host;
        use crate::services::tui_o::writer::host;
        let Some(snapshot) = cutover::boot_snapshot() else {
            return self.0.is_empty();
        };
        let Some(channels) = local_channels(&snapshot, provider) else {
            return self.0.is_empty();
        };
        let Ok(local) = o_writer_host::local_id(snapshot.configured_id(), Duration::ZERO).await
        else {
            return false;
        };
        let proven = proven_external(&channels).await;
        if channels.len() != self.0.len()
            || !channels.iter().all(|&channel| {
                self.0.get(&channel).is_some_and(|authority| {
                    settled(&snapshot, provider, channel, &local, authority, &proven)
                })
            })
        {
            return false;
        }
        let ready = host::process_readiness();
        if channels.iter().all(|&channel| {
            ready.is_hosted(channel)
                || snapshot
                    .execution(channel)
                    .is_some_and(|view| view.permit.is_err())
        }) {
            return true;
        }
        let missing = |owned: host::OwnedChannels| {
            owned.into_iter().any(|(channel, _, candidate)| {
                candidate.is_some() && self.0.contains_key(&channel) && !ready.is_hosted(channel)
            })
        };
        !(writers && missing(o_writer_host::execution_candidates())
            || o_writer_host::gateway_candidates(shared, provider)
                .await
                .is_some_and(missing))
    }
}

pub(super) async fn refresh(
    provider: &ProviderKind,
    pool: Option<&sqlx::PgPool>,
) -> Option<Settled> {
    let Some(snapshot) = cutover::boot_snapshot() else {
        return Some(Settled::default());
    };
    if let Some(kind) = tui_kind(provider) {
        seed_external(&snapshot, provider, kind, pool).await;
    }
    let Some(channels) = local_channels(&snapshot, provider) else {
        return Some(Settled::default());
    };
    if channels.is_empty() {
        return Some(Settled::default());
    }
    let local =
        super::o_writer_host::local_id(snapshot.configured_id(), Duration::from_secs(10)).await;
    let authority = match (pool, &local) {
        (Some(pool), Ok(_)) => {
            let read_pool = snapshot.execution_read_pool(pool);
            read_authority(&read_pool, provider.as_str(), &channels).await
        }
        _ => None,
    };
    let proven = proven_external(&channels).await;
    let stable = |channel| {
        authority
            .as_ref()
            .and_then(|all| all.get(&channel))
            .zip(local.as_ref().ok())
            .is_some_and(|(row, local)| settled(&snapshot, provider, channel, local, row, &proven))
    };
    let mut changed = Vec::new();
    for channel in channels {
        if stable(channel) {
            match snapshot.execution(channel) {
                Some(view) if view.permit.is_err() => record_hold(provider.as_str(), channel),
                _ => record_readmission(provider.as_str(), channel),
            }
            continue;
        }
        changed.push(channel);
        let (result, pool_wait_us, execution_us) = match (pool, &local) {
            (Some(pool), Ok(local)) => {
                let read_pool = snapshot.execution_read_pool(pool);
                let (result, pool_wait_us, execution_us) =
                    execution::read_refresh(pool, &read_pool, provider.as_str(), channel, local)
                        .await;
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
                    .execution(channel)
                    .and_then(|view| view.permit.err());
                if held.as_deref() != Some(error.reason.as_str()) {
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
                snapshot.suspend_execution_observation(channel, error);
                continue;
            }
            Ok(permit) => permit,
        };
        if snapshot.resume_execution(channel, permit.as_ref()) {
            remember_installed(&snapshot, provider, channel);
            record_readmission(provider.as_str(), channel);
            continue;
        }
        if let Some(view) = snapshot.execution(channel) {
            record_hold(provider.as_str(), channel);
            const CHANGED: &str = "execution identity changed";
            if view.permit.as_ref().err().map(String::as_str) != Some(CHANGED) {
                tracing::warn!(
                    provider = provider.as_str(),
                    channel_id = channel,
                    prior_permit = view.verified().is_some(),
                    next_permit = permit.is_some(),
                    "execution identity changed; admission suspended"
                );
            }
            snapshot.suspend_execution(channel, CHANGED.into(), false);
            let readiness = crate::services::tui_o::writer::host::process_readiness();
            let lease = crate::services::tui_o::ownership::gate(provider.as_str());
            if readiness.hosted_under(channel, &lease) {
                record_retirement(provider.as_str(), channel, "lease_host_install");
            } else if tokio::time::timeout(Duration::from_secs(3), async {
                while readiness.is_hosted(channel) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .is_err()
            {
                record_retirement(provider.as_str(), channel, "wait_timeout_continue");
                continue;
            } else {
                record_retirement(provider.as_str(), channel, "retired_host_install");
            }
        }
        snapshot.install_execution(channel, permit.map(Ok));
        remember_installed(&snapshot, provider, channel);
        record_readmission(provider.as_str(), channel);
    }
    let all_settled = changed.into_iter().all(stable);
    authority.filter(|_| all_settled).map(Settled)
}
