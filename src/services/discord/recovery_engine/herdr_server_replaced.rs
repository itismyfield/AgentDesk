//! A row whose granted herdr server is gone or replaced: start the server, observe its policy,
//! retire the old execution through the existing proofs, then wake the held queue.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    self as hosted, HostedCasOutcome, HostedExecution, HostedLocation, HostedLookup,
    HostedLookupKey, HostedObservation, HostedRecord, HostedState,
};
use crate::services::discord::herdr_terminate::root_replaced::{
    self, Recovery, RootReplacedCandidate,
};
use crate::services::discord::session_transition::SessionTransitionLease;
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::herdr_launch::unplaced::{
    Resolution, UNPLACED_QUIET, Unplaced, resolve_unplaced,
};
use crate::services::session_host::autostart::spawn::{self as autostart, Ensured};
use crate::services::session_host::{GrantedServer, PaneProvider, PaneReading, herdr_endpoints};
use adk_failure_policy::{Disposition, Failure, RetryBudget, resolve};

/// The channel's user_default endpoint, only when this node executes it.
pub(in crate::services::discord) fn local_endpoint(
    shared: &SharedData,
    channel: u64,
) -> Option<HerdrLaunchEndpoint> {
    let launch = (shared.runtime_ports.consent_endpoint)(channel)?;
    let local = crate::config::session_hosts::local_node();
    (local.as_deref() == Some(launch.execution_node.as_str())).then_some(launch)
}

/// Starts the channel's server if it is absent, without waiting.
pub fn demand(shared: &SharedData, channel: u64) {
    if let Some(launch) = local_endpoint(shared, channel) {
        autostart::demand(&launch);
    }
}

/// Starts the channel's server if it is absent and waits for the start to settle.
pub(in crate::services::discord) async fn ensure_server(shared: &SharedData, channel: u64) {
    if let Some(launch) = local_endpoint(shared, channel) {
        autostart::ensure(&launch).await;
    }
}

pub async fn canonical_row(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<HostedObservation> {
    let channel = channel.get().to_string();
    let key = HostedLookupKey::Canonical {
        provider: provider.as_str(),
        identity: CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: token_hash,
            channel_id: &channel,
        },
    };
    match hosted::load_hosted_execution_pg(pool, key).await {
        HostedLookup::Found(row) => Some(row),
        _ => None,
    }
}

/// The nonce of a Bound row on `launch`, or of a Pending row there or with no pane yet.
pub(in crate::services::discord) fn on_endpoint(
    row: &HostedObservation,
    launch: &HerdrLaunchEndpoint,
) -> Option<String> {
    let HostedRecord::Known(record) = &row.record else {
        return None;
    };
    let here = |at: &HostedLocation| {
        (
            &at.execution_node,
            &at.endpoint_config_key,
            &at.named_session,
        ) == (
            &launch.execution_node,
            &launch.config_key,
            &launch.herdr_session,
        ) && at.socket_addr == launch.socket_addr
    };
    let held = match (record.state, &record.location) {
        (HostedState::Bound, Some(at)) => here(at),
        (HostedState::Pending, None) => true,
        (HostedState::Pending, Some(at)) => here(at) && record.expected.is_none(),
        _ => false,
    };
    held.then(|| record.execution_nonce.clone())
}

pub(in crate::services::discord) async fn granted_server(
    launch: &HerdrLaunchEndpoint,
    nonce: &str,
) -> Option<GrantedServer> {
    let registry = herdr_endpoints();
    registry.launch_host()?;
    let (launch, nonce) = (launch.clone(), nonce.to_owned());
    let read = move || {
        registry
            .launch_host()
            .map(|h| h.granted_server(&launch, &nonce))
    };
    tokio::task::spawn_blocking(read).await.ok().flatten()
}

/// The endpoint's socket has no server, nothing else may start one, and this host may.
pub(in crate::services::discord) async fn absent(launch: &HerdrLaunchEndpoint) -> bool {
    use adk_runtime::services::session_host::autostart::presence::{self, Presence};
    let socket = std::path::PathBuf::from(&launch.socket_addr);
    if !autostart::supported(&socket) {
        return false;
    }
    let read = move || presence::classify(&socket, &presence::HostOs);
    let seen = tokio::task::spawn_blocking(read).await;
    matches!(seen, Ok(Presence::Absent(_)))
}

static RECOVERING: LazyLock<Mutex<HashSet<u64>>> = LazyLock::new(Default::default);

struct Claim(u64);

impl Claim {
    fn take(channel: u64) -> Option<Self> {
        let mut claimed = RECOVERING.lock().unwrap_or_else(PoisonError::into_inner);
        // Built only once inserted: a refused one would drop, and so unlock, under this guard.
        claimed.insert(channel).then(|| Self(channel))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut claimed = RECOVERING.lock().unwrap_or_else(PoisonError::into_inner);
        claimed.remove(&self.0);
    }
}

/// Consecutive failed recoveries per bot and channel, in memory only; a restart forgets them.
static FAILURES: LazyLock<Mutex<HashMap<(String, u64), RecoveryFailures>>> =
    LazyLock::new(Default::default);

#[derive(Default)]
struct RecoveryFailures {
    count: u32,
    capped: bool,
}

/// Failures in a row after which a channel stops asking until a success is observed.
const FAILURE_CAP: u32 = 5;

fn failures() -> std::sync::MutexGuard<'static, HashMap<(String, u64), RecoveryFailures>> {
    FAILURES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A recovery or the granted server answering clears the channel's failures and its cap.
pub(in crate::services::discord) fn observed_success(shared: &SharedData, channel: u64) {
    failures().remove(&(shared.token_hash.clone(), channel));
}

pub fn observe_demanded_rows(
    provider: &ProviderKind,
    rows: Vec<(Arc<SharedData>, HostedObservation)>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    for (shared, row) in rows {
        runtime.block_on(observed_demanded_row(&shared, provider, &row));
    }
}

async fn observed_demanded_row(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    row: &HostedObservation,
) {
    let HostedRecord::Known(record) = &row.record else {
        return;
    };
    let Ok(channel) = record.owner.channel_id.parse::<u64>() else {
        return;
    };
    if channel == 0 || !failures().contains_key(&(shared.token_hash.clone(), channel)) {
        return;
    }
    let Some(launch) = local_endpoint(shared, channel) else {
        return;
    };
    let Some(nonce) = on_endpoint(row, &launch) else {
        return;
    };
    match granted_server(&launch, &nonce).await {
        Some(GrantedServer::Kept) => {
            let Some(claim) = Claim::take(channel) else {
                return;
            };
            let held = failures()
                .remove(&(shared.token_hash.clone(), channel))
                .is_some();
            drop(claim);
            if held {
                super::schedule_deferred_idle_queue_kickoff_immediate(
                    shared.clone(),
                    provider.clone(),
                    ChannelId::new(channel),
                    "herdr_server_ready",
                );
            }
        }
        Some(GrantedServer::Replaced(server)) if server.startup => {
            request(shared, provider, ChannelId::new(channel));
        }
        _ => {}
    }
}

pub(in crate::services::discord) fn request(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(end) = test_support::BEFORE_CLAIM.take() {
        end();
    }
    let Some(claim) = Claim::take(channel.get()) else {
        return;
    };
    // Failures are counted under the claim, so read under it the cap no recovery can still reach.
    let key = (shared.token_hash.clone(), channel.get());
    if failures().get(&key).is_some_and(|failures| failures.capped) {
        return;
    }
    let (shared, provider) = (shared.clone(), provider.clone());
    super::task_supervisor::spawn_observed("herdr_server_replaced", async move {
        let _claim = claim;
        match recover(&shared, &provider, channel).await {
            outcome @ Ok(()) => {
                observed_success(&shared, channel.get());
                tracing::info!(
                    provider = provider.as_str(),
                    channel_id = channel.get(),
                    ?outcome,
                    "herdr_server_replaced"
                );
                super::schedule_deferred_idle_queue_kickoff_immediate(
                    shared.clone(),
                    provider.clone(),
                    channel,
                    "herdr_server_replaced",
                );
            }
            Err(error) => recovery_failed(&shared, &provider, channel, &error),
        }
    });
}

/// Warns the failure and counts it while the recovery still holds its claim.
fn recovery_failed(shared: &SharedData, provider: &ProviderKind, channel: ChannelId, error: &str) {
    tracing::warn!(
        provider = provider.as_str(),
        channel_id = channel.get(),
        %error,
        "herdr_server_replaced"
    );
    let mut failures = failures();
    let streak = failures
        .entry((shared.token_hash.clone(), channel.get()))
        .or_default();
    streak.count = streak.count.saturating_add(1);
    streak.capped = resolve(
        Failure::Transient(RetryBudget::Attempts {
            used: streak.count,
            cap: FAILURE_CAP,
        }),
        |alarm| {
            tracing::warn!(
                provider = provider.as_str(),
                channel_id = channel.get(),
                ?alarm,
                failures = FAILURE_CAP,
                "herdr_server_replaced_capped"
            )
        },
    ) == Disposition::Halt;
}

async fn prepare_server(launch: &HerdrLaunchEndpoint) -> Result<(), String> {
    if let Ensured::Refused(why) = autostart::ensure(launch).await {
        return Err(format!("server_unavailable: {why}"));
    }
    herdr_endpoints()
        .launch_host()
        .ok_or("launch host unavailable")?
        .observe_policy(launch)
        .await
        .map_err(|why| format!("policy: {why}"))?;
    Ok(())
}

pub async fn recover_expiry(
    shared: &Arc<SharedData>,
    row: &HostedObservation,
    transition: Option<&tokio::sync::OwnedMutexGuard<()>>,
    claimed: bool,
) -> Option<Result<(), &'static str>> {
    let pool = shared.pg_pool.as_ref()?;
    let (candidate, provider, channel) = expiry_candidate(shared, row).await?;
    if claimed {
        root_replaced::remember_candidate(&candidate);
        request(shared, &provider, channel);
        return Some(Err("expired_herdr_recovery_held"));
    }
    let transition = match transition
        .map(|guard| SessionTransitionLease::borrow(shared.as_ref(), channel, guard))
        .transpose()
    {
        Ok(transition) => transition,
        Err(_) => return Some(Err("expired_session_transition_changed")),
    };
    let recovery = root_replaced::recover(shared, pool, &candidate, transition.as_ref()).await;
    Some(
        (recovery == root_replaced::Recovery::Retired)
            .then_some(())
            .ok_or("expired_herdr_recovery_held"),
    )
}

async fn expiry_candidate(
    shared: &SharedData,
    row: &HostedObservation,
) -> Option<(RootReplacedCandidate, ProviderKind, ChannelId)> {
    let HostedRecord::Known(record) = &row.record else {
        return None;
    };
    let (provider, channel) = root_replaced::local(shared, record).ok()?;
    if record.state != HostedState::Bound {
        return None;
    }
    let pool = shared.pg_pool.as_ref()?;
    root_replaced::current(pool, row).await.ok()?;
    if let Some(candidate) = root_replaced::candidate_for(row) {
        return Some((candidate, provider, channel));
    }
    let launch = local_endpoint(shared, channel.get())?;
    let nonce = on_endpoint(row, &launch)?;
    prepare_server(&launch).await.ok()?;
    if canonical_row(pool, &shared.token_hash, &provider, channel)
        .await
        .as_ref()
        != Some(row)
    {
        return None;
    }
    let GrantedServer::Replaced(server) = granted_server(&launch, &nonce).await? else {
        return None;
    };
    Some((
        RootReplacedCandidate::from_replaced_server(row, &server)?,
        provider,
        channel,
    ))
}

async fn recover(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<(), String> {
    let launch = local_endpoint(shared, channel.get()).ok_or("not a local user_default channel")?;
    prepare_server(&launch).await?;
    let pool = shared.pg_pool.as_ref().ok_or("pool unavailable")?;
    let row = canonical_row(pool, &shared.token_hash, provider, channel)
        .await
        .ok_or("row unavailable")?;
    let nonce = on_endpoint(&row, &launch).ok_or("row is not held on this endpoint")?;
    let server = match granted_server(&launch, &nonce).await {
        Some(GrantedServer::Replaced(server)) if server.startup => server,
        other => return Err(format!("no replaced server with startup proof: {other:?}")),
    };
    let HostedRecord::Known(record) = &row.record else {
        return Err("unknown row".into());
    };
    match (record.state, &record.location) {
        (HostedState::Bound, _) => {
            let candidate = RootReplacedCandidate::from_replaced_server(&row, &server)
                .ok_or("not a Bound execution")?;
            match root_replaced::recover(shared, pool, &candidate, None).await {
                Recovery::Retired => Ok(()),
                other => Err(format!("{other:?}")),
            }
        }
        (_, None) => unplaced(shared, pool, record, &launch, channel).await,
        (_, Some(_)) => rebooted_pending(shared, pool, &row, record).await,
    }
}

/// The existing resolver for a Pending that never recorded a pane, under its own lease.
async fn unplaced(
    shared: &SharedData,
    pool: &sqlx::PgPool,
    record: &HostedExecution,
    launch: &HerdrLaunchEndpoint,
    channel: ChannelId,
) -> Result<(), String> {
    let lease =
        crate::services::discord::session_transition::UnplacedLease::try_acquire(shared, channel)
            .map_err(|_| "transition busy")?;
    let host = crate::services::claude::herdr_turn::boot_launch_host().ok_or("no launch host")?;
    let target = Unplaced {
        pool,
        owner: &record.owner,
        nonce: &record.execution_nonce,
        endpoint: launch,
        host,
        quiet: UNPLACED_QUIET,
        close_unrecorded: crate::services::discord::HERDR_OWNER_PORT.close_unrecorded,
    };
    match resolve_unplaced(&lease, &target).await {
        Resolution::Retired => Ok(()),
        other => Err(format!("unplaced: {other:?}")),
    }
}

/// A Pending whose pane was placed but never confirmed: it has no process to prove absent, so
/// only a reboot after its launch context was made ends it, with its pane gone or a lone shell.
async fn rebooted_pending(
    shared: &SharedData,
    pool: &sqlx::PgPool,
    row: &HostedObservation,
    record: &HostedExecution,
) -> Result<(), String> {
    use adk_runtime::services::session_host::{StartIdentity, boot_time};
    let context = crate::services::tui_prompt_dedupe::binding_context::execution_context(
        &record.owner.provider,
        &record.execution_nonce,
    )?;
    let Some(StartIdentity::Darwin { seconds, .. }) = boot_time() else {
        return Err("boot time unread".into());
    };
    let booted = UNIX_EPOCH + Duration::from_secs(seconds);
    if booted <= std::time::SystemTime::from(context.created_at) {
        return Err("pending_server_replaced_without_reboot".into());
    }
    let view = herdr_endpoints()
        .view(record)
        .ok_or("pane view unavailable")?;
    let reading = tokio::task::spawn_blocking(move || view.read_execution())
        .await
        .map_err(|e| e.to_string())?;
    let lone = |reading: &PaneReading| match reading {
        PaneReading::Missing => true,
        PaneReading::Present { provider, .. } => matches!(provider, PaneProvider::Exited),
        PaneReading::Unreadable(_) => false,
    };
    if !lone(&reading) {
        return Err(format!("placed pane still runs: {reading:?}"));
    }
    let channel = ChannelId::new(record.owner.channel_id.parse().map_err(|_| "channel")?);
    let _lease = crate::services::discord::session_transition::SessionTransitionLease::try_acquire(
        shared, channel,
    )
    .map_err(|_| "transition busy")?;
    let provider = ProviderKind::from_str(&record.owner.provider).ok_or("provider")?;
    let now = canonical_row(pool, &shared.token_hash, &provider, channel).await;
    if now.as_ref() != Some(row) {
        return Err("row changed".into());
    }
    let (owner, nonce) = (&record.owner, &record.execution_nonce);
    let placed = record.location.as_ref();
    match crate::services::herdr_launch::retire_own_pending(pool, owner, nonce, placed).await {
        Ok(HostedCasOutcome::Written) => Ok(()),
        other => Err(format!("retire: {other:?}")),
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "herdr_server_replaced/test_support.rs"]
pub mod test_support;

#[cfg(test)]
#[path = "herdr_server_replaced_tests.rs"]
pub(in crate::services::discord) mod tests;

pub async fn holds_input(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<()> {
    if !matches!(provider, ProviderKind::Claude)
        && !(matches!(provider, ProviderKind::Codex)
            && crate::services::turn_host::herdr_turn_switched_on_for(provider))
    {
        return None;
    }
    let launch = local_endpoint(shared, channel.get())?;
    let pool = shared.pg_pool.as_ref()?;
    let row = canonical_row(pool, &shared.token_hash, provider, channel).await?;
    let nonce = on_endpoint(&row, &launch)?;
    let held = match granted_server(&launch, &nonce).await? {
        GrantedServer::Kept => {
            observed_success(shared, channel.get());
            false
        }
        GrantedServer::Replaced(_) => true,
        GrantedServer::Unanswered if absent(&launch).await => {
            demand(shared, channel.get());
            true
        }
        GrantedServer::Unanswered => false,
    };
    held.then_some(())
}
