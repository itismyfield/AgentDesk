use super::*;
use crate::services::discord::shared_state::gateway_lease_diagnostics::{
    Diagnostics, LeaseResult, read_holder,
};

const DISCORD_GATEWAY_LEASE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
pub(super) use crate::services::discord::gateway_holder::discord_gateway_lock_id;
const GATEWAY_PREFERENCE_POLL_INTERVAL: Duration = Duration::from_secs(5);
use super::gateway_lease_recovery::{
    gateway_lease_application_name, preferred_gateway_holds_lease, restart_file_nonce,
};
use crate::services::discord::catch_up::tenure_gate;
use crate::services::tui_o::ownership::{GatewayTransition, GatewayTransitionError, OwnershipGate};
use expiry::{PreferredWaitWarning, gateway_lease_idle_expiry};

mod admission;
mod self_fence_marker;
pub(super) use admission::try_acquire_standby_gateway;
use admission::{
    gateway_execution_available, refresh_gateway_waiter, resolve_self_instance_id_for_preference,
};
pub(super) use self_fence_marker::{SelfFenceReason, create_gateway_self_fence_restart_request};

#[path = "gateway_lease_expiry.rs"]
mod expiry;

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
    if !config.cluster.enabled || config.cluster.gateway_preferred_instance_id.is_none() {
        return None;
    }
    let self_instance_id = resolve_self_instance_id_for_preference(&config.cluster).await;
    resolve_gateway_preference(&config.cluster, self_instance_id)
}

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

#[derive(Debug, PartialEq, Eq)]
enum YieldEnd {
    Acquire,
    RestartPending,
}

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

pub(super) async fn acquire_as_preferred_gateway(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
    handback_breaker: &mut GatewayHandbackBreaker,
) -> Result<GatewayLeaseAttempt, String> {
    acquire_as_preferred_gateway_with(
        pool,
        token_hash,
        provider,
        shared,
        handback_breaker,
        try_acquire_observing_handback,
    )
    .await
}

async fn acquire_as_preferred_gateway_with(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
    handback_breaker: &mut GatewayHandbackBreaker,
    mut acquire: impl AsyncFnMut(
        &sqlx::PgPool,
        &str,
        &ProviderKind,
        &mut GatewayHandbackBreaker,
        &Diagnostics,
    ) -> Result<Option<crate::db::postgres::AdvisoryLockLease>, String>,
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
        let acquired = acquire(pool, token_hash, provider, handback_breaker, diagnostics).await;
        #[cfg(unix)]
        if *sigterm.borrow() {
            return Ok(GatewayLeaseAttempt::Stopped);
        }
        match acquired {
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
                if restart_request_is_pending() {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::info!(
                        "  [{ts}] ⏭ GATEWAY-LEASE: {} stops waiting for the held lease — a restart request is pending; standing by so its marker poller can drain",
                        provider.display_name()
                    );
                    return Ok(GatewayLeaseAttempt::Held);
                }
            }
            Err(error) => {
                if attempts == 0
                    || shared.restart.shutting_down.load(Ordering::SeqCst)
                    || restart_request_is_pending()
                {
                    return Err(error);
                }
                tracing::warn!(%error, provider = provider.as_str(), "GATEWAY-LEASE: preferred wait acquisition failed; retrying");
            }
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
}

fn restart_request_is_pending() -> bool {
    crate::config::runtime_root()
        .is_some_and(|root| restart_file_nonce(&root, "restart_pending").is_some())
}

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

pub(super) struct GatewayLeaseAcquisition {
    pub(super) lease: crate::db::postgres::AdvisoryLockLease,
    pub(super) waiter: Option<GatewayWaiterGuard>,
}

pub(super) enum GatewayLeaseOutcome {
    Proceed(Option<GatewayLeaseAcquisition>),
    Standby,
    Failed,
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

pub(super) async fn run_bot_acquire_gateway_lease(
    shared: &Arc<SharedData>,
    token_hash: &str,
    provider: &ProviderKind,
    reconcile: &ReconcileBarrier,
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
                            try_acquire_observing_handback(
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
                (true, None) => try_acquire_observing_handback(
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
                    reconcile.arrive(None).await;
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
                    reconcile.arrive(None).await;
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

pub(super) async fn self_fence_gateway(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    shard_manager: &Arc<serenity::gateway::ShardManager>,
    reason: SelfFenceReason,
) {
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

    super::shutdown::drain_and_save(shared, provider, "gateway lease self-fence").await;

    shard_manager.shutdown_all().await;

    if restart_request_error.is_some() {
        std::process::exit(1);
    }
}

#[derive(Debug)]
pub(crate) enum GatewayReleaseError {
    Refused(String),
    UnlockFailed(String),
}

type ReleaseReply = tokio::sync::oneshot::Sender<Result<(), GatewayReleaseError>>;

static RELEASE_REQUESTS: std::sync::LazyLock<
    std::sync::Mutex<
        std::collections::HashMap<String, tokio::sync::mpsc::UnboundedSender<ReleaseReply>>,
    >,
> = std::sync::LazyLock::new(Default::default);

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

struct GatewayLeaseEnd {
    gate: Arc<OwnershipGate>,
    run: u64,
    shared: Arc<SharedData>,
}

impl Drop for GatewayLeaseEnd {
    fn drop(&mut self) {
        self.gate.finish_gateway(self.run, || {
            self.shared.restart.gateway_lease_diagnostics.lease_lost();
        });
    }
}

pub(super) fn run_bot_spawn_gateway_lease_keepalive(
    lease: crate::db::postgres::AdvisoryLockLease,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    token_hash: String,
    shard_manager: Arc<serenity::gateway::ShardManager>,
    mut handback_breaker: GatewayHandbackBreaker,
) -> Option<GatewayLeaseTask> {
    let shared_for_lease = shared.clone();
    let provider_for_lease = provider.clone();
    let (mut epoch, lease_deadline, _) = lease.fence();
    let run = epoch;
    let mut previous_session = lease.session().clone();
    let mut current_lease = Some(lease);
    let lock_id = discord_gateway_lock_id(&token_hash);
    let gate = crate::services::tui_o::ownership::gate(provider.as_str());
    if gate
        .apply_gateway(GatewayTransition::Grant(None, epoch, lease_deadline))
        .is_err()
    {
        return None;
    }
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
    let end = GatewayLeaseEnd {
        gate: gate.clone(),
        run,
        shared: shared_for_lease.clone(),
    };
    let owned_gate = gate.clone();
    let join = tokio::spawn(async move {
        let _end = end;
        let gate = owned_gate;
        let preference = gateway_preference().await;
        let mut interval = tokio::time::interval(DISCORD_GATEWAY_LEASE_KEEPALIVE_INTERVAL);
        interval.tick().await;
        let (shared, provider) = (&shared_for_lease, &provider_for_lease);
        let diagnostics = &shared.restart.gateway_lease_diagnostics;
        let fence = |reason| self_fence_gateway(shared, provider, &shard_manager, reason);
        let mut recovery_window: Option<expiry::ReacquireWindow> = None;
        let reason = loop {
            let mut operator_release = tokio::select! {
                _ = interval.tick() => None,
                _ = expiry::ReacquireWindow::expired(recovery_window) => None,
                Some(reply) = release_requests.recv() => Some(reply),
            };

            let handback_suppressed = handback_breaker.suppressed();

            if let Some(pref) = preference.as_ref().filter(|p| !p.self_is_preferred()) {
                let operator = operator_release.is_some();
                if current_lease.is_some() && (operator || !handback_suppressed) {
                    if let Some(pool) = shared.pg_pool.as_ref() {
                        let waiting = tokio::time::timeout(
                            DISCORD_GATEWAY_LEASE_KEEPALIVE_INTERVAL,
                            preferred_gateway_is_waiting(
                                pool,
                                &pref.preferred_instance_id,
                                provider,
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
                                provider.display_name(),
                                pref.preferred_instance_id
                            );
                            if gate.apply_gateway(GatewayTransition::Close(run)).is_err() {
                                return;
                            }
                            let unlocked = match current_lease.take() {
                                Some(lease) => lease.unlock().await,
                                None => Ok(()),
                            };
                            if let Some(reply) = operator_release.take() {
                                let _ =
                                    reply.send(unlocked.map_err(GatewayReleaseError::UnlockFailed));
                            }
                            return fence(SelfFenceReason::PreferredYield).await;
                        }
                    }
                }
            }
            if let Some(reply) = operator_release {
                let _ = reply.send(Err(GatewayReleaseError::Refused(
                    "release refused: this node is not a non-preferred holder, or the preferred node is not waiting".into(),
                )));
            }

            if let Some(lease) = current_lease.as_mut() {
                let age = lease.fence().2.elapsed();
                match tokio::time::timeout(DISCORD_GATEWAY_LEASE_KEEPALIVE_INTERVAL, lease.ping())
                    .await
                {
                    Ok(Ok(()))
                        if gate
                            .apply_gateway(GatewayTransition::Refresh(epoch, lease.fence().1))
                            .is_ok() =>
                    {
                        continue;
                    }
                    Ok(Ok(())) => {}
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
                            since_last_contact_ms = age.as_millis() as u64,
                            ?sqlstate,
                            "  [{ts}] ⚠ GATEWAY-LEASE: {} keepalive failed: {} — re-acquiring (gateway stays up)",
                            provider.display_name(),
                            detail
                        );
                    }
                }
                if gate
                    .apply_gateway(GatewayTransition::Suspend(epoch))
                    .is_err()
                {
                    return;
                }
                diagnostics.lease_lost();
                current_lease = None;
            }

            let Some(pool) = shared.pg_pool.as_ref() else {
                self_fence_marker::missing_pool(provider);
                break SelfFenceReason::LeaseUnverified;
            };
            diagnostics.context(pool, "reacquire", provider.as_str(), lock_id);
            let window = *recovery_window.get_or_insert_with(expiry::ReacquireWindow::begin);
            let proof = window
                .proof(async {
                    let lease = try_acquire_observing_handback(
                        pool,
                        &token_hash,
                        provider,
                        &mut handback_breaker,
                        diagnostics,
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
                window.alarm(provider.as_str(), lock_id);
                break SelfFenceReason::LeaseUnverified;
            };
            match lease {
                Ok(Some(new_lease)) => {
                    let (successor, deadline, _) = new_lease.fence();
                    match tenure_gate::restart(shared, || {
                        gate.apply_gateway(GatewayTransition::Grant(
                            Some(epoch),
                            successor,
                            deadline,
                        ))
                    }) {
                        Ok(()) => {}
                        Err(GatewayTransitionError::Expired) => {
                            previous_session = new_lease.session().clone();
                            continue;
                        }
                        Err(GatewayTransitionError::Retired) => return,
                    }
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::info!(
                        "  [{ts}] 🔐 GATEWAY-LEASE: {} re-acquired singleton lease after transient loss",
                        provider.display_name()
                    );
                    epoch = successor;
                    recovery_window = None;
                    diagnostics.adopted(Some(new_lease.session()));
                    previous_session = new_lease.session().clone();
                    current_lease = Some(new_lease);
                }
                Err(error) => {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        "  [{ts}] ⚠ GATEWAY-LEASE: {} re-acquire deferred: {} — retrying next tick",
                        provider.display_name(),
                        error
                    );
                }
                Ok(None) => {
                    match holder.expect("conflicting lease needs a holder read") {
                        Ok(Some(holder))
                            if holder.pid == Some(previous_session.pid)
                                && holder.backend_start.is_some()
                                && holder.backend_start == previous_session.backend_start =>
                        {
                            tracing::info!(
                                provider = provider.as_str(),
                                backend_pid = previous_session.pid,
                                "GATEWAY-LEASE: previous local session still holds the lease; retrying"
                            );
                            continue;
                        }
                        Ok(None) => continue,
                        Err(error) => {
                            tracing::warn!(provider = provider.as_str(), %error,
                                "GATEWAY-LEASE: reacquire holder unverified; admission remains paused");
                            continue;
                        }
                        Ok(Some(_)) => {}
                    }
                    break SelfFenceReason::LeaseHeld;
                }
            }
        };
        if gate.apply_gateway(GatewayTransition::Close(run)).is_err() {
            return;
        }
        if matches!(reason, SelfFenceReason::LeaseHeld) {
            self_fence_marker::held_by_peer(provider);
            crate::services::observability::record_cluster_event(
                "self_fence",
                "gateway_lease",
                Some("lease_held_by_peer"),
                serde_json::json!({"provider": provider.as_str()}),
            );
        }
        fence(reason).await;
    });
    Some(GatewayLeaseTask { join, gate, run })
}

#[cfg(test)]
#[path = "gateway_lease_tests.rs"]
mod tests;
