use super::*;
use crate::services::discord::shared_state::gateway_lease_diagnostics::{
    Diagnostics, LeaseResult, read_holder,
};

const DISCORD_GATEWAY_LEASE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const DISCORD_GATEWAY_LOCK_PREFIX: u64 = 0x0443_0000_0000_0000;
/// How often a yielding node re-checks whether the preferred gateway node has
/// taken the lease, and how often the preferred node retries acquiring it.
const GATEWAY_PREFERENCE_POLL_INTERVAL: Duration = Duration::from_secs(5);
use super::gateway_lease_recovery::{
    gateway_lease_application_name, preferred_gateway_holds_lease,
    reap_orphaned_gateway_lease_once, restart_file_nonce,
};
use crate::services::discord::catch_up::tenure_gate;
use crate::services::tui_o::ownership::release_gateway;
use expiry::{PreferredWaitWarning, gateway_lease_idle_expiry};

mod admission;
mod reacquire;
mod self_fence_marker;
pub(super) use admission::try_acquire_standby_gateway;
use admission::{
    gateway_execution_available, refresh_gateway_waiter, resolve_self_instance_id_for_preference,
};
pub(super) use self_fence_marker::{SelfFenceReason, create_gateway_self_fence_restart_request};

#[path = "gateway_lease_expiry.rs"]
mod expiry;

/// #4351: resolved view of `cluster.gateway_preferred_instance_id` for this node.
struct GatewayPreference {
    preferred_instance_id: String,
    self_instance_id: String,
    yield_grace: Duration,
}

impl GatewayPreference {
    fn self_is_preferred(&self) -> bool {
        self.preferred_instance_id == self.self_instance_id
    }
}

/// `None` when clustering is off or no preference is configured — in that case
/// the lease stays pure first-come, exactly as before #4351.
fn resolve_gateway_preference(
    cluster: &crate::config::ClusterConfig,
    self_instance_id: String,
) -> Option<GatewayPreference> {
    if !cluster.enabled {
        return None;
    }
    let preferred_instance_id = cluster
        .gateway_preferred_instance_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?
        .to_string();
    Some(GatewayPreference {
        preferred_instance_id,
        self_instance_id,
        yield_grace: Duration::from_secs(cluster.gateway_yield_grace_secs),
    })
}

async fn gateway_preference() -> Option<GatewayPreference> {
    let config = crate::config::snapshot().unwrap_or_default();
    // Cheap exits first: no clustering, or no preference configured. Neither needs
    // a self-id, and the `auto`-id path would otherwise block on bootstrap for
    // every node that never opted into a preference.
    if !config.cluster.enabled || config.cluster.gateway_preferred_instance_id.is_none() {
        return None;
    }
    let self_instance_id = resolve_self_instance_id_for_preference(&config.cluster).await;
    resolve_gateway_preference(&config.cluster, self_instance_id)
}

/// Only yield to an online node advertising a live gateway waiter; a heartbeat
/// alone does not mean the node can take over the gateway.
fn should_yield_to_preferred(
    nodes: &[serde_json::Value],
    preferred_instance_id: &str,
    provider: &str,
) -> bool {
    nodes.iter().any(|node| {
        node.get("instance_id").and_then(|v| v.as_str()) == Some(preferred_instance_id)
            && node
                .get("status")
                .and_then(|v| v.as_str())
                .is_some_and(|status| status.eq_ignore_ascii_case("online"))
            && crate::services::cluster::node_registry::node_awaits_gateway(node, provider)
    })
}

/// Does the online preferred node advertise intent to run this gateway? Its guard spans
/// both acquisition and service, so startup also checks which process holds the lock.
///
/// A DB error answers `false`. That is deliberate: this gates *yielding*, and
/// yielding on a DB blip would take a healthy gateway down for a node we cannot
/// actually see. The same reasoning as the keepalive's `Err` arm.
async fn preferred_gateway_is_waiting(
    pool: &sqlx::PgPool,
    preferred_instance_id: &str,
    provider: &ProviderKind,
) -> bool {
    let lease_ttl_secs = crate::config::snapshot()
        .unwrap_or_default()
        .cluster
        .lease_ttl_secs
        .max(1);
    match crate::services::cluster::node_registry::list_worker_nodes(pool, lease_ttl_secs).await {
        Ok(nodes) => should_yield_to_preferred(&nodes, preferred_instance_id, provider.as_str()),
        Err(error) => {
            tracing::warn!(
                "GATEWAY-LEASE: could not read worker_nodes to check preferred gateway: {error}"
            );
            false
        }
    }
}

/// How the non-preferred yield wait ended.
#[derive(Debug, PartialEq, Eq)]
enum YieldEnd {
    /// Race for the lease now.
    Acquire,
    /// A restart request is pending: stand by without the lease so the marker
    /// poller, spawned only after the lease outcome, can persist it in time.
    RestartPending,
}

/// Give a contending preferred process its grace. Once it holds this gateway the normal
/// acquisition path can confirm standby immediately, including a grant during the wait.
async fn yield_to_preferred_gateway(
    pool: &sqlx::PgPool,
    token_hash: &str,
    preference: &GatewayPreference,
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
) -> YieldEnd {
    if !preferred_gateway_is_waiting(pool, &preference.preferred_instance_id, provider).await {
        return YieldEnd::Acquire;
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] ⏸ GATEWAY-LEASE: preferred node {} advertises gateway intent — checking its lease (grace {}s)",
        preference.preferred_instance_id,
        preference.yield_grace.as_secs()
    );

    let diagnostics = &shared.restart.gateway_lease_diagnostics;
    let key = discord_gateway_lock_id(token_hash);
    diagnostics.context(pool, "yield-wait", provider.as_str(), key);
    let deadline = tokio::time::Instant::now() + preference.yield_grace;
    loop {
        if shared
            .restart
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return YieldEnd::Acquire;
        }
        let holder =
            preferred_gateway_holds_lease(pool, key, &preference.preferred_instance_id, provider)
                .await;
        if matches!(holder, Ok(true)) {
            tracing::info!(
                preferred = %preference.preferred_instance_id, provider = provider.as_str(),
                "GATEWAY-LEASE: preferred node holds this gateway"
            );
            return YieldEnd::Acquire;
        }
        if tokio::time::Instant::now() >= deadline {
            match holder {
                Ok(_) => tracing::warn!(
                    "  [{}] ▶ GATEWAY-LEASE: preferred node {} still waiting after {}s — acquiring anyway",
                    chrono::Local::now().format("%H:%M:%S"),
                    preference.preferred_instance_id,
                    preference.yield_grace.as_secs()
                ),
                Err(error) => tracing::warn!(
                    %error, preferred = %preference.preferred_instance_id,
                    "GATEWAY-LEASE: grace expired with unknown holder — attempting acquisition"
                ),
            }
            return YieldEnd::Acquire;
        }
        diagnostics.record(LeaseResult::Waiting);
        diagnostics
            .failure(pool, key, LeaseResult::Waiting, true)
            .await;
        // The deploy clears an unacknowledged request after 20s; this wait lasts 90s.
        if restart_requested_within(GATEWAY_PREFERENCE_POLL_INTERVAL).await {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ⏭ GATEWAY-LEASE: {} stops yielding to preferred node {} — a restart request is pending; standing by so its marker poller can drain",
                provider.display_name(),
                preference.preferred_instance_id
            );
            return YieldEnd::RestartPending;
        }
        if !preferred_gateway_is_waiting(pool, &preference.preferred_instance_id, provider).await {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ▶ GATEWAY-LEASE: preferred node {} is no longer waiting for this gateway — acquiring",
                preference.preferred_instance_id
            );
            return YieldEnd::Acquire;
        }
    }
}

pub(super) enum GatewayLeaseAttempt {
    Acquired(GatewayLeaseAcquisition),
    Held,
    #[cfg(unix)]
    Stopped,
}

impl GatewayLeaseAttempt {
    fn from_lease(lease: Option<crate::db::postgres::AdvisoryLockLease>) -> Self {
        match lease {
            Some(lease) => Self::Acquired(GatewayLeaseAcquisition {
                lease,
                waiter: None,
            }),
            None => Self::Held,
        }
    }
}

/// Wait while advertising intent, then pass the guard to the backend on acquisition.
/// Cancellation, acquisition failure, and backend exit all clear the same intent.
pub(super) async fn acquire_as_preferred_gateway(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
    handback_breaker: &mut GatewayHandbackBreaker,
) -> Result<GatewayLeaseAttempt, String> {
    #[cfg(unix)]
    let mut sigterm = boot_sigterm::watch();
    #[cfg(unix)]
    if *sigterm.borrow() {
        return Ok(GatewayLeaseAttempt::Stopped);
    }
    let diagnostics = &shared.restart.gateway_lease_diagnostics;
    diagnostics.context(
        pool,
        "preferred-poll",
        provider.as_str(),
        discord_gateway_lock_id(token_hash),
    );
    let waiter = GatewayWaiterGuard::new(provider.as_str());
    *shared
        .restart
        .gateway_waiter_cancellation
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(waiter.cancellation());
    // Publish the intent immediately rather than waiting for the next heartbeat,
    // so a peer holding the lease can start yielding right away.
    if let Err(error) = refresh_gateway_waiter(pool).await {
        tracing::warn!("GATEWAY-LEASE: could not publish gateway waiter capability: {error}");
    } else {
        diagnostics.waiter_refreshed();
    }

    let mut long_wait = PreferredWaitWarning::start();
    let mut attempts: u64 = 0;
    loop {
        #[cfg(unix)]
        if *sigterm.borrow() {
            return Ok(GatewayLeaseAttempt::Stopped);
        }
        if attempts != 0 {
            let available = gateway_execution_available(pool, token_hash, provider).await;
            #[cfg(unix)]
            if *sigterm.borrow() {
                return Ok(GatewayLeaseAttempt::Stopped);
            }
            if !available {
                drop(waiter);
                let _ = shared
                    .restart
                    .gateway_waiter_cancellation
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                if let Err(error) = refresh_gateway_waiter(pool).await {
                    tracing::warn!(%error, "GATEWAY-LEASE: could not withdraw gateway waiter");
                }
                return Ok(GatewayLeaseAttempt::Held);
            }
        }
        let acquired = if attempts == 0 {
            try_acquire_with_startup_orphan_reap(
                pool,
                token_hash,
                provider,
                handback_breaker,
                diagnostics,
            )
            .await
        } else {
            try_acquire_observing_handback(
                pool,
                token_hash,
                provider,
                handback_breaker,
                diagnostics,
            )
            .await
        };
        // Let the PG attempt finish. If shutdown arrived during it, drop any grant
        // and the waiter before run_bot gives up this provider's slot.
        #[cfg(unix)]
        if *sigterm.borrow() {
            return Ok(GatewayLeaseAttempt::Stopped);
        }
        match acquired {
            // The backend retains this intent for its lifetime. A starting peer checks
            // the granted lock to distinguish this holder from a waiter.
            Ok(Some(lease)) => {
                return Ok(GatewayLeaseAttempt::Acquired(GatewayLeaseAcquisition {
                    lease,
                    waiter: Some(waiter),
                }));
            }
            Ok(None) => {
                if shared
                    .restart
                    .shutting_down
                    .load(std::sync::atomic::Ordering::SeqCst)
                {
                    return Ok(GatewayLeaseAttempt::Held);
                }
                // This wait holds the provider's shutdown-barrier slot, and only the
                // standby path spawns the marker poller that can consume it.
                if restart_request_is_pending() {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::info!(
                        "  [{ts}] ⏭ GATEWAY-LEASE: {} stops waiting for the held lease — a restart request is pending; standing by so its marker poller can drain",
                        provider.display_name()
                    );
                    return Ok(GatewayLeaseAttempt::Held);
                }
                long_wait.observe(diagnostics, provider);
                attempts += 1;
                #[cfg(unix)]
                tokio::select! {
                    () = boot_sigterm::signalled(&mut sigterm) => {
                        return Ok(GatewayLeaseAttempt::Stopped);
                    }
                    () = tokio::time::sleep(GATEWAY_PREFERENCE_POLL_INTERVAL) => {}
                }
                #[cfg(not(unix))]
                tokio::time::sleep(GATEWAY_PREFERENCE_POLL_INTERVAL).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// A restart request with a nonce is what the deferred-restart poller consumes;
/// run_bot spawns that poller only after the lease outcome is settled.
fn restart_request_is_pending() -> bool {
    crate::config::runtime_root()
        .is_some_and(|root| restart_file_nonce(&root, "restart_pending").is_some())
}

/// Sleeps `period`, returning `true` as soon as a restart request is pending.
async fn restart_requested_within(period: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + period;
    loop {
        if restart_request_is_pending() {
            return true;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return false;
        }
        tokio::time::sleep((deadline - now).min(Duration::from_secs(1))).await;
    }
}

pub(super) fn discord_gateway_lock_id(token_hash: &str) -> i64 {
    // `discord_token_hash()` returns "discord_<16hex>". Strip the literal prefix
    // so the first 16 chars we sample are actual hex; otherwise the `is_ascii_hexdigit`
    // check fails on non-hex letters in the prefix and every bot collapses onto the
    // same fallback lock id, causing only one bot to acquire the singleton lease.
    let raw = token_hash.strip_prefix("discord_").unwrap_or(token_hash);
    let hex = raw
        .get(..16)
        .filter(|prefix| prefix.chars().all(|ch| ch.is_ascii_hexdigit()))
        .unwrap_or("0");
    let parsed = u64::from_str_radix(hex, 16).unwrap_or(0);
    let suffix = parsed & 0x0000_FFFF_FFFF_FFFF;
    (DISCORD_GATEWAY_LOCK_PREFIX | suffix) as i64
}

#[cfg(test)]
pub(super) async fn try_acquire_discord_gateway_lease(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
) -> Result<Option<crate::db::postgres::AdvisoryLockLease>, String> {
    crate::db::postgres::AdvisoryLockLease::try_acquire_named_expiring(
        pool,
        discord_gateway_lock_id(token_hash),
        format!("discord gateway {}", provider.as_str()),
        gateway_lease_application_name(provider),
        gateway_lease_idle_expiry(&crate::config::snapshot().unwrap_or_default().cluster),
    )
    .await
}

pub(super) async fn try_acquire_observing_handback(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    handback_breaker: &mut GatewayHandbackBreaker,
    diagnostics: &Diagnostics,
) -> Result<Option<crate::db::postgres::AdvisoryLockLease>, String> {
    let mut tried = false;
    let acquired = crate::db::postgres::AdvisoryLockLease::try_acquire_named_expiring_observed(
        pool,
        discord_gateway_lock_id(token_hash),
        format!("discord gateway {}", provider.as_str()),
        gateway_lease_application_name(provider),
        gateway_lease_idle_expiry(&crate::config::snapshot().unwrap_or_default().cluster),
        |event| {
            tried = true;
            diagnostics.attempt(event);
        },
    )
    .await;
    if acquired.is_err() && !tried {
        diagnostics.record(LeaseResult::Err);
    }
    handback_breaker.observe(acquired.as_ref().map(Option::is_some).map_err(|_| ()));
    let failure = match &acquired {
        Ok(Some(_)) => None,
        Ok(None) => Some(LeaseResult::Held),
        Err(_) => Some(LeaseResult::Err),
    };
    if let Some(result) = failure {
        diagnostics
            .failure(pool, discord_gateway_lock_id(token_hash), result, false)
            .await;
    }
    acquired
}

async fn try_acquire_with_startup_orphan_reap(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    handback_breaker: &mut GatewayHandbackBreaker,
    diagnostics: &Diagnostics,
) -> Result<Option<crate::db::postgres::AdvisoryLockLease>, String> {
    let first =
        try_acquire_observing_handback(pool, token_hash, provider, handback_breaker, diagnostics)
            .await?;
    if first.is_some() {
        return Ok(first);
    }
    if reap_orphaned_gateway_lease_once(pool, discord_gateway_lock_id(token_hash), provider).await?
    {
        try_acquire_observing_handback(pool, token_hash, provider, handback_breaker, diagnostics)
            .await
    } else {
        Ok(None)
    }
}

pub(super) struct GatewayLeaseAcquisition {
    pub(super) lease: crate::db::postgres::AdvisoryLockLease,
    pub(super) waiter: Option<GatewayWaiterGuard>,
}

/// Outcome of the gateway singleton-lease acquisition phase.
pub(super) enum GatewayLeaseOutcome {
    /// Either the lease was acquired (`Some`) or there is no PG pool (`None`,
    /// the standalone/no-DB path). Either way, startup proceeds.
    Proceed(Option<GatewayLeaseAcquisition>),
    /// The lease is currently unavailable to this provider, so it runs in standby.
    /// The startup diagnostic has already run; run_bot must expose the standby
    /// runtime and leave its shutdown-barrier slot for the marker poller.
    Standby,
    /// Lease ownership is unknown because acquisition failed. The startup
    /// diagnostic has already run; run_bot must fail closed and return without
    /// classifying this provider as standby.
    Failed,
    /// The preferred wait saw a peer handler's SIGTERM mark before startup.
    #[cfg(unix)]
    Stopped,
}

impl GatewayLeaseOutcome {
    pub(super) fn starts_provider_runtime(&self) -> bool {
        matches!(self, Self::Proceed(_) | Self::Standby)
    }

    pub(super) fn release_boot_slot(&self, shared: &SharedData) {
        match self {
            #[cfg(unix)]
            Self::Stopped => boot_sigterm::stop_before_start(shared, true),
            Self::Failed => boot_sigterm::release_failed_lease_slot(shared),
            _ => unreachable!("a starting provider keeps its shutdown slot"),
        }
    }
}

/// Resolve the gateway role and run the startup diagnostic on standby or failure.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_bot_acquire_gateway_lease(
    shared: &Arc<SharedData>,
    token_hash: &str,
    provider: &ProviderKind,
    startup_reconcile_remaining: &Arc<std::sync::atomic::AtomicUsize>,
    startup_doctor_started: &Arc<std::sync::atomic::AtomicBool>,
    health_registry: &Arc<health::HealthRegistry>,
    api_port: u16,
    handback_breaker: &mut GatewayHandbackBreaker,
) -> GatewayLeaseOutcome {
    handback_breaker.health = Some(shared.restart.gateway_handback_health.clone());
    handback_breaker.suppressed();
    match shared.pg_pool.as_ref() {
        Some(pool) => {
            let diagnostics = &shared.restart.gateway_lease_diagnostics;
            diagnostics.context(
                pool,
                "startup",
                provider.as_str(),
                discord_gateway_lock_id(token_hash),
            );
            // #4351: honor the configured gateway owner before racing for the lock.
            let available = gateway_execution_available(pool, token_hash, provider).await;
            let preference = if available {
                gateway_preference().await
            } else {
                None
            };
            let acquired = match (available, preference.as_ref()) {
                (false, _) => Ok(GatewayLeaseAttempt::Held),
                (true, Some(pref)) if pref.self_is_preferred() => {
                    acquire_as_preferred_gateway(
                        pool,
                        token_hash,
                        provider,
                        shared,
                        handback_breaker,
                    )
                    .await
                }
                (true, Some(pref)) => {
                    // Suppression only stops a serving holder from yielding; a restart has
                    // already freed the lock, so a waiting preferred node still gets the grace.
                    match yield_to_preferred_gateway(pool, token_hash, pref, provider, shared).await
                    {
                        YieldEnd::RestartPending => Ok(GatewayLeaseAttempt::Held),
                        YieldEnd::Acquire
                            if gateway_execution_available(pool, token_hash, provider).await =>
                        {
                            diagnostics.context(
                                pool,
                                "startup",
                                provider.as_str(),
                                discord_gateway_lock_id(token_hash),
                            );
                            try_acquire_with_startup_orphan_reap(
                                pool,
                                token_hash,
                                provider,
                                handback_breaker,
                                diagnostics,
                            )
                            .await
                            .map(GatewayLeaseAttempt::from_lease)
                        }
                        YieldEnd::Acquire => Ok(GatewayLeaseAttempt::Held),
                    }
                }
                (true, None) => try_acquire_with_startup_orphan_reap(
                    pool,
                    token_hash,
                    provider,
                    handback_breaker,
                    diagnostics,
                )
                .await
                .map(GatewayLeaseAttempt::from_lease),
            };
            match acquired {
                Ok(GatewayLeaseAttempt::Acquired(lease)) => {
                    diagnostics.adopted(Some(lease.lease.session()));
                    tenure_gate::begin(
                        shared,
                        preference
                            .as_ref()
                            .filter(|pref| !pref.self_is_preferred())
                            .map(|pref| pref.preferred_instance_id.as_str()),
                    );
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::info!(
                        provider = provider.as_str(),
                        stage = "lease_acquired",
                        "  [{ts}] 🔐 GATEWAY-LEASE: {} acquired singleton lease",
                        provider.display_name()
                    );
                    GatewayLeaseOutcome::Proceed(Some(lease))
                }
                Ok(GatewayLeaseAttempt::Held) => {
                    diagnostics.context(
                        pool,
                        "standby",
                        provider.as_str(),
                        discord_gateway_lock_id(token_hash),
                    );
                    run_startup_diagnostic_after_reconcile_barrier(
                        startup_reconcile_remaining.clone(),
                        startup_doctor_started.clone(),
                        health_registry.clone(),
                        api_port,
                    )
                    .await;
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::info!(
                        "  [{ts}] ⏭ GATEWAY-LEASE: {} standing by without a singleton lease",
                        provider.display_name()
                    );
                    GatewayLeaseOutcome::Standby
                }
                #[cfg(unix)]
                Ok(GatewayLeaseAttempt::Stopped) => {
                    tracing::info!(
                        provider = provider.as_str(),
                        "GATEWAY-LEASE: preferred wait stopped after SIGTERM"
                    );
                    GatewayLeaseOutcome::Stopped
                }
                Err(error) => {
                    run_startup_diagnostic_after_reconcile_barrier(
                        startup_reconcile_remaining.clone(),
                        startup_doctor_started.clone(),
                        health_registry.clone(),
                        api_port,
                    )
                    .await;
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        "  [{ts}] ⏭ GATEWAY-LEASE: {} launch skipped — failed to acquire singleton lease: {}",
                        provider.display_name(),
                        error
                    );
                    GatewayLeaseOutcome::Failed
                }
            }
        }
        None => GatewayLeaseOutcome::Proceed(None),
    }
}

/// Stand the gateway down: stop serving Discord, cancel tmux watchers, persist
/// the pending queues and last-message checkpoints, then shut every shard.
///
/// Two callers: the split-brain guard (another instance took the lock out from
/// under us) and the #4351 yield (the preferred gateway node came online and we
/// are handing it back). `restart_pending` is set so launchd brings the process
/// back — it re-enters `run_bot`, finds the lease held, and settles into standby.
///
/// Does NOT release the advisory lock — the split-brain caller no longer holds
/// one, and the yield caller unlocks first so the preferred node can take it.
pub(super) async fn self_fence_gateway(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    shard_manager: &Arc<serenity::gateway::ShardManager>,
    reason: SelfFenceReason,
) {
    // A memory-only restart flag is insufficient in cluster mode: after the
    // gateway task returns, dcserver intentionally remains alive as a standby,
    // so launchd never gets an exit to restart. Publish the same durable marker
    // used by deploy/standby promotion so every provider poller drains its slot
    // and the final one exits the process.
    let restart_request_error = match crate::config::runtime_root() {
        Some(root) => {
            let nonce = uuid::Uuid::new_v4().to_string();
            create_gateway_self_fence_restart_request(&root, provider, &nonce, reason).err()
        }
        None => Some("AgentDesk runtime root is unavailable".to_string()),
    };
    if let Some(error) = restart_request_error.as_deref() {
        tracing::error!(
            provider = provider.as_str(),
            %error,
            "GATEWAY-LEASE: failed to publish self-fence restart request"
        );
    }

    shared
        .bot_connected
        .store(false, std::sync::atomic::Ordering::SeqCst);
    super::owner_execution::gateway_transport_lost(shared);

    for entry in shared.tmux_watchers.iter() {
        entry
            .value()
            .cancel
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    let drain = mailbox_restart_drain_all(shared, provider).await;
    let queue_count = drain.queued_count;
    if !drain.persistence_errors.is_empty() {
        tracing::error!(
            failures = drain.persistence_errors.len(),
            "gateway lease self-fence observed pending-queue persistence failure(s)"
        );
    }
    if queue_count > 0 {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 📋 GATEWAY-LEASE: persisted {queue_count} pending queue item(s) before self-fence"
        );
    }

    let ids: std::collections::HashMap<u64, u64> = shared
        .last_message_ids
        .iter()
        .map(|entry| (entry.key().get(), *entry.value()))
        .collect();
    if !ids.is_empty() {
        runtime_store::save_all_last_message_ids(provider.as_str(), &ids);
    }

    shard_manager.shutdown_all().await;

    // Without a durable marker the cluster-standby tail would reproduce the
    // dead-but-healthy zombie. State has already been drained above; fail out
    // so the service manager can restore a complete runtime.
    if restart_request_error.is_some() {
        std::process::exit(1);
    }
}

/// Why an operator gateway release did not end in a clean handback.
#[derive(Debug)]
pub(crate) enum GatewayReleaseError {
    /// Nothing was released; this node keeps serving or never served.
    Refused(String),
    /// The node fenced itself, but the advisory unlock reported an error.
    UnlockFailed(String),
}

type ReleaseReply = tokio::sync::oneshot::Sender<Result<(), GatewayReleaseError>>;

/// Operator release channels of the keepalives serving on this node, by provider.
static RELEASE_REQUESTS: std::sync::LazyLock<
    std::sync::Mutex<
        std::collections::HashMap<String, tokio::sync::mpsc::UnboundedSender<ReleaseReply>>,
    >,
> = std::sync::LazyLock::new(Default::default);

/// Hand this node's gateway for `provider` to the waiting preferred node once, even while
/// handbacks are suppressed; the breaker state is left untouched.
pub(crate) async fn request_gateway_release(
    provider: &ProviderKind,
) -> Result<(), GatewayReleaseError> {
    let not_serving = || {
        GatewayReleaseError::Refused(format!(
            "this node does not serve the {} gateway",
            provider.as_str()
        ))
    };
    let sender = RELEASE_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(provider.as_str())
        .cloned()
        .ok_or_else(not_serving)?;
    let (reply, answer) = tokio::sync::oneshot::channel();
    sender.send(reply).map_err(|_| not_serving())?;
    answer.await.map_err(|_| not_serving())?
}

struct ClearHolderOnEnd(Arc<SharedData>);

impl Drop for ClearHolderOnEnd {
    fn drop(&mut self) {
        self.0.restart.gateway_lease_diagnostics.lease_lost();
    }
}

/// Keep the lease alive while serving, and self-fence when another node holds it.
/// Voluntary handback suppression never bypasses lease recovery or fencing.
pub(super) fn run_bot_spawn_gateway_lease_keepalive(
    lease: crate::db::postgres::AdvisoryLockLease,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    token_hash: String,
    shard_manager: Arc<serenity::gateway::ShardManager>,
    mut handback_breaker: GatewayHandbackBreaker,
) -> tokio::task::JoinHandle<()> {
    let shared_for_lease = shared.clone();
    let provider_for_lease = provider.clone();
    let mut last_contact = tokio::time::Instant::now();
    let mut previous_session = lease.session().clone();
    let mut current_lease = Some(lease);
    let lock_id = discord_gateway_lock_id(&token_hash);
    // O admission follows this gate; each transition below lands before its lease effect.
    let gate = crate::services::tui_o::ownership::gate(provider.as_str());
    let epoch = gate.acquired();
    tenure_gate::armed(shared);
    tracing::info!(
        provider = provider.as_str(),
        epoch,
        stage = "gate_owned",
        "[tui_o] gateway admission owned"
    );
    let (release_sender, mut release_requests) = tokio::sync::mpsc::unbounded_channel();
    RELEASE_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(provider.as_str().to_owned(), release_sender);
    tokio::spawn(async move {
        // Every end of this task — yield, self-fence, or abort on backend exit — drops the lease.
        let _holder = ClearHolderOnEnd(shared_for_lease.clone());
        // Resolved once, inside the task because it may await bootstrap (#4356):
        // the self-id is stable for the life of the process, and a hot config
        // reload that changed the preferred node mid-flight would race the yield
        // against the acquire.
        let preference = gateway_preference().await;
        let mut interval = tokio::time::interval(DISCORD_GATEWAY_LEASE_KEEPALIVE_INTERVAL);
        interval.tick().await;
        let mut recovery_window: Option<reacquire::Window> = None;
        loop {
            let mut operator_release = tokio::select! {
                _ = interval.tick() => None,
                _ = reacquire::Window::expired(recovery_window) => None,
                Some(reply) = release_requests.recv() => Some(reply),
            };

            // A cancellable drain still serves Discord; backend cleanup owns lease release.
            let handback_suppressed = handback_breaker.suppressed();

            // #4351: we are holding the gateway but we are not the node that is
            // supposed to. Hand it back as soon as the preferred node is up.
            // This is what makes the preference survive deploy/boot ordering:
            // `deploy-release.sh` restarts the local node first, so a
            // non-preferred node routinely wins the initial race.
            if let Some(pref) = preference.as_ref().filter(|p| !p.self_is_preferred()) {
                let operator = operator_release.is_some();
                if current_lease.is_some() && (operator || !handback_suppressed) {
                    if let Some(pool) = shared_for_lease.pg_pool.as_ref() {
                        let waiting = tokio::time::timeout(
                            DISCORD_GATEWAY_LEASE_KEEPALIVE_INTERVAL,
                            preferred_gateway_is_waiting(
                                pool,
                                &pref.preferred_instance_id,
                                &provider_for_lease,
                            ),
                        )
                        .await;
                        if matches!(waiting, Ok(true))
                            && (operator || handback_breaker.record_yield())
                        {
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::info!(
                                operator,
                                "  [{ts}] 🤝 GATEWAY-LEASE: {} yielding gateway to preferred node {} — self-fencing",
                                provider_for_lease.display_name(),
                                pref.preferred_instance_id
                            );
                            // Release first: the preferred node is an unbounded
                            // waiter and can only win once the lock is free.
                            let unlocked = match current_lease.take() {
                                Some(lease) => release_gateway(&gate, lease.unlock()).await,
                                None => Ok(()),
                            };
                            if let Some(reply) = operator_release.take() {
                                let _ =
                                    reply.send(unlocked.map_err(GatewayReleaseError::UnlockFailed));
                            }
                            let (shared, provider) = (&shared_for_lease, &provider_for_lease);
                            self_fence_gateway(
                                shared,
                                provider,
                                &shard_manager,
                                SelfFenceReason::PreferredYield,
                            )
                            .await;
                            return;
                        }
                    }
                }
            }
            if let Some(reply) = operator_release {
                let _ = reply.send(Err(GatewayReleaseError::Refused(
                    "release refused: this node is not a non-preferred holder, or the preferred node is not waiting".into(),
                )));
            }

            // Losing the socket does not prove that PostgreSQL saw the disconnect.
            if let Some(lease) = current_lease.as_mut() {
                match tokio::time::timeout(DISCORD_GATEWAY_LEASE_KEEPALIVE_INTERVAL, lease.ping())
                    .await
                {
                    Ok(Ok(())) => {
                        last_contact = tokio::time::Instant::now();
                        continue;
                    }
                    failure => {
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        let sqlstate = failure
                            .as_ref()
                            .ok()
                            .and_then(|result| result.as_ref().err()?.as_database_error()?.code());
                        let detail = match &failure {
                            Ok(Err(error)) => error.to_string(),
                            Err(_) => "keepalive statement timed out".into(),
                            Ok(Ok(())) => unreachable!(),
                        };
                        tracing::warn!(
                            backend_pid = previous_session.pid,
                            backend_start = ?previous_session.backend_start,
                            since_last_contact_ms = last_contact.elapsed().as_millis() as u64,
                            ?sqlstate,
                            "  [{ts}] ⚠ GATEWAY-LEASE: {} keepalive failed: {} — re-acquiring (gateway stays up)",
                            provider_for_lease.display_name(),
                            detail
                        );
                        gate.uncertain();
                        shared_for_lease
                            .restart
                            .gateway_lease_diagnostics
                            .lease_lost();
                        current_lease = None;
                        recovery_window = Some(reacquire::Window::begin());
                    }
                }
            }

            // We hold no lease — try to re-acquire on a fresh connection.
            let Some(pool) = shared_for_lease.pg_pool.as_ref() else {
                use adk_base::domain::failure_policy::{Failure, resolve};
                resolve(Failure::IntegrityUnproved, |alarm| {
                    tracing::error!(
                        provider = provider_for_lease.as_str(),
                        ?alarm,
                        "gateway lease recovery has no PG pool; fencing unproved transport"
                    )
                });
                gate.lost();
                self_fence_gateway(
                    &shared_for_lease,
                    &provider_for_lease,
                    &shard_manager,
                    SelfFenceReason::LeaseUnverified,
                )
                .await;
                return;
            };
            shared_for_lease.restart.gateway_lease_diagnostics.context(
                pool,
                "reacquire",
                provider_for_lease.as_str(),
                lock_id,
            );
            let window = *recovery_window.get_or_insert_with(reacquire::Window::begin);
            let proof = window
                .proof(async {
                    let lease = try_acquire_observing_handback(
                        pool,
                        &token_hash,
                        &provider_for_lease,
                        &mut handback_breaker,
                        &shared_for_lease.restart.gateway_lease_diagnostics,
                    )
                    .await;
                    let holder = if matches!(&lease, Ok(None)) {
                        Some(read_holder(pool, lock_id).await)
                    } else {
                        None
                    };
                    (lease, holder)
                })
                .await;
            let Some((lease, holder)) = proof else {
                use adk_base::domain::failure_policy::Disposition;
                let decision = window.alarm(provider_for_lease.as_str(), lock_id);
                debug_assert_eq!(decision, Disposition::Halt);
                gate.lost();
                self_fence_gateway(
                    &shared_for_lease,
                    &provider_for_lease,
                    &shard_manager,
                    SelfFenceReason::LeaseUnverified,
                )
                .await;
                return;
            };
            match lease {
                Ok(Some(new_lease)) => {
                    recovery_window = None;
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::info!(
                        "  [{ts}] 🔐 GATEWAY-LEASE: {} re-acquired singleton lease after transient loss",
                        provider_for_lease.display_name()
                    );
                    tenure_gate::restart(&shared_for_lease);
                    gate.reacquired();
                    shared_for_lease
                        .restart
                        .gateway_lease_diagnostics
                        .adopted(Some(new_lease.session()));
                    last_contact = tokio::time::Instant::now();
                    previous_session = new_lease.session().clone();
                    current_lease = Some(new_lease);
                }
                Err(error) => {
                    // DB unreachable from here: keep the gateway up and retry. A peer
                    // may already hold the lock; the next Ok(None) retry self-fences.
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        "  [{ts}] ⚠ GATEWAY-LEASE: {} re-acquire deferred (db unavailable): {} — retrying next tick",
                        provider_for_lease.display_name(),
                        error
                    );
                }
                Ok(None) => {
                    // A failed try can see our previous session before the upstream closes it.
                    // Check live PG evidence; the rate-limited diagnostic snapshot can be stale.
                    match holder.expect("conflicting lease needs a holder read") {
                        Ok(Some(holder))
                            if holder.pid == Some(previous_session.pid)
                                && holder.backend_start.is_some()
                                && holder.backend_start == previous_session.backend_start =>
                        {
                            tracing::info!(
                                provider = provider_for_lease.as_str(),
                                backend_pid = previous_session.pid,
                                "GATEWAY-LEASE: previous local session still holds the lease; retrying"
                            );
                            continue;
                        }
                        Ok(None) => continue, // The conflicting holder has already released.
                        Err(error) => {
                            tracing::warn!(provider = provider_for_lease.as_str(), %error,
                                "GATEWAY-LEASE: reacquire holder unverified; admission remains paused");
                            continue;
                        }
                        Ok(Some(_)) => {}
                    }
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    use adk_base::domain::failure_policy::{Failure, resolve};
                    resolve(Failure::IntegrityUnproved, |alarm| {
                        tracing::error!(
                            ?alarm,
                            "  [{ts}] ⛔ GATEWAY-LEASE: {} singleton lease taken by another instance — self-fencing",
                            provider_for_lease.display_name()
                        )
                    });
                    crate::services::observability::record_cluster_event(
                        "self_fence",
                        "gateway_lease",
                        Some("lease_held_by_peer"),
                        serde_json::json!({"provider": provider_for_lease.as_str()}),
                    );
                    let (shared, provider) = (&shared_for_lease, &provider_for_lease);
                    gate.lost();
                    self_fence_gateway(
                        shared,
                        provider,
                        &shard_manager,
                        SelfFenceReason::LeaseHeld,
                    )
                    .await;
                    return;
                }
            }
        }
    })
}

#[cfg(test)]
#[path = "gateway_lease_tests.rs"]
mod tests;
