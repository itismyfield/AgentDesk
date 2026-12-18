//! Retires only a proved-ended recorded execution; never writes or closes a pane.
pub(in crate::services::discord) mod missing_marker {
    //! An exact marker-loss refusal is a candidate, never proof that its provider ended.
    use super::*;
    use adk_runtime::services::session_host::HerdrUnknown;

    pub(in crate::services::discord) struct MissingMarkerCandidate(HostedObservation);
    impl MissingMarkerCandidate {
        pub(in crate::services::discord) fn from_refusal(
            row: &HostedObservation,
            attach: &HerdrSourceAttach,
        ) -> Option<Self> {
            matches!((&row.record, attach),
                (HostedRecord::Known(record), HerdrSourceAttach::Refused(HostReconcile::Herdr(
                    HerdrExecutionMatch::Unknown(HerdrUnknown::MarkerLost))))
                    if record.state == HostedState::Bound
            )
            .then(|| Self(row.clone()))
        }
    }

    pub(in crate::services::discord) async fn recover(
        shared: &Arc<SharedData>,
        pool: &PgPool,
        candidate: &MissingMarkerCandidate,
        transition: &ChannelTransition<'_>,
    ) -> Recovery {
        recover_report(shared, pool, &candidate.0, Some(transition), true).await
    }
}
#[cfg(unix)]
pub mod preclaim;

use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::services::discord::recovery_engine::herdr_attach::HerdrSourceAttach;
use crate::services::discord::recovery_engine::host_reconcile::HostReconcile;
use crate::services::discord::session_transition::SessionTransitionLease;
pub(in crate::services::discord) type ChannelTransition<'a> =
    SessionTransitionLease<'a, SharedData>;
use crate::services::herdr_launch::retired_hold::{self, RetiredHoldOutcome};
use crate::services::tui_prompt_dedupe as dedupe;
use adk_runtime::services::session_host::{HerdrExecutionMatch, HerdrMismatch};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    Held(String),
    RetiredCleanupPending(String),
    Retired,
}
/// An exact Bound observation eligible for a replaced-root proof, never an end authority.
#[derive(Clone, Debug)]
pub struct RootReplacedCandidate(HostedObservation);
impl RootReplacedCandidate {
    pub(in crate::services::discord) fn from_refusal(
        row: &HostedObservation,
        attach: &HerdrSourceAttach,
    ) -> Option<Self> {
        matches!((&row.record, attach),
            (HostedRecord::Known(record), HerdrSourceAttach::Refused(HostReconcile::Herdr(
                HerdrExecutionMatch::Mismatch(HerdrMismatch::RootReplaced)))) if record.state == HostedState::Bound
        ).then(|| Self(row.clone()))
    }
    /// A Bound row on a server that replaced the one its grant admitted and has startup proof;
    /// the strict proof still requires its pane gone or left to a lone shell.
    pub(in crate::services::discord) fn from_replaced_server(
        row: &HostedObservation,
        server: &adk_runtime::services::session_host::ReplacedServer,
    ) -> Option<Self> {
        matches!(&row.record, HostedRecord::Known(record)
            if record.state == HostedState::Bound && server.startup)
        .then(|| Self(row.clone()))
    }
    pub(crate) fn matches(&self, row: &HostedObservation) -> bool {
        self.0 == *row
    }
}
#[derive(Clone)]
struct Cached {
    row: HostedObservation,
    result: Recovery,
    candidates: Vec<RootReplacedCandidate>,
    // Preserve the existing root-replaced queue wake without granting one to marker loss.
    wake_queue: bool,
}
type Cache = std::sync::Mutex<BTreeMap<i64, Cached>>;

#[cfg(not(any(test, feature = "test-support")))]
fn cache_store() -> &'static Cache {
    static CACHE: Cache = std::sync::Mutex::new(BTreeMap::new());
    &CACHE
}
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static BEFORE_CAS: terminate_hook_tests::ProbeSlot = const { std::cell::RefCell::new(None) };
    pub static CURRENT_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static TRANSITIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static AFTER_CAS: terminate_hook_tests::ProbeSlot = const { std::cell::RefCell::new(None) };
    pub static CLEANUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(any(test, feature = "test-support"))]
#[path = "root_replaced_hook_test_support.rs"]
mod root_replaced_hook_tests;
#[cfg(any(test, feature = "test-support"))]
use root_replaced_hook_tests::cache_store;
#[cfg(any(test, feature = "test-support"))]
pub use root_replaced_hook_tests::{AFTER_FINAL_PROOF, CAS_ATTEMPTS, fixture_cache};

fn cache<R>(use_it: impl FnOnce(&mut BTreeMap<i64, Cached>) -> R) -> R {
    use_it(
        &mut cache_store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}
pub fn prune(rows: &[HostedObservation]) {
    cache(|entries| {
        entries.retain(|_, entry| {
            entry
                .candidates
                .retain(|candidate| rows.iter().any(|row| candidate.matches(row)));
            rows.contains(&entry.row)
                || rows.iter().any(|row| unfinished(entry, row))
                || !entry.candidates.is_empty()
        })
    });
}
pub fn remember_candidate(candidate: &RootReplacedCandidate) {
    cache(|entries| {
        let row = &candidate.0;
        let entry = entries.entry(row.session_id()).or_insert_with(|| Cached {
            row: row.clone(),
            result: Recovery::Held("candidate observed".into()),
            candidates: Vec::new(),
            wake_queue: true,
        });
        entry.wake_queue = true;
        if !entry.candidates.iter().any(|known| known.matches(row)) {
            entry.candidates.push(candidate.clone());
        }
    });
}
pub(in crate::services::discord) fn candidate_for(
    row: &HostedObservation,
) -> Option<RootReplacedCandidate> {
    cache(|entries| {
        entries
            .get(&row.session_id())
            .and_then(|entry| {
                entry
                    .candidates
                    .iter()
                    .find(|candidate| candidate.matches(row))
            })
            .cloned()
    })
}
/// Whether this process saw unfinished recovery for this same, now retired execution.
#[cfg(unix)]
pub(in crate::services::discord) fn incomplete_for(row: &HostedObservation) -> bool {
    cache(|entries| {
        entries
            .get(&row.session_id())
            .is_some_and(|entry| entry.wake_queue && unfinished(entry, row))
    })
}
fn unfinished(entry: &Cached, row: &HostedObservation) -> bool {
    if entry.row.session_id() != row.session_id()
        || !matches!(
            entry.result,
            Recovery::Held(_) | Recovery::RetiredCleanupPending(_)
        )
    {
        return false;
    }
    let (HostedRecord::Known(previous), HostedRecord::Known(current)) =
        (&entry.row.record, &row.record)
    else {
        return false;
    };
    if current.state != HostedState::Retired
        || !matches!(previous.state, HostedState::Bound | HostedState::Retired)
    {
        return false;
    }
    let mut previous = previous.clone();
    previous.state = HostedState::Retired;
    previous == *current
}
fn report(row: &HostedObservation, result: Recovery) -> Recovery {
    cache(|entries| {
        if !entries
            .get(&row.session_id())
            .is_some_and(|old| old.row == *row && old.result == result)
        {
            tracing::info!(
                row_id = row.session_id(),
                ?result,
                "herdr_root_replaced_recovery"
            );
        }
        let wake_queue = entries
            .get(&row.session_id())
            .is_some_and(|entry| entry.wake_queue);
        let candidates = entries
            .get(&row.session_id())
            .map(|old| old.candidates.clone())
            .unwrap_or_default();
        entries.insert(
            row.session_id(),
            Cached {
                row: row.clone(),
                result: result.clone(),
                candidates,
                wake_queue,
            },
        );
    });
    result
}
#[cfg(any(test, feature = "test-support"))]
pub fn result_for_test(row: &HostedObservation) -> Option<Recovery> {
    cache(|entries| {
        entries
            .get(&row.session_id())
            .filter(|entry| entry.row == *row)
            .map(|entry| entry.result.clone())
    })
}
pub fn local(
    shared: &SharedData,
    record: &HostedExecution,
) -> Result<(ProviderKind, ChannelId), String> {
    let owner = &record.owner;
    let provider = ProviderKind::from_str(&owner.provider).ok_or("provider unavailable")?;
    if provider != ProviderKind::Claude && provider != ProviderKind::Codex {
        return Err("provider has no supported Herdr recovery".into());
    }
    let channel = owner
        .channel_id
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .ok_or("channel unavailable")?;
    let node = crate::config::session_hosts::local_node().ok_or("local node unavailable")?;
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    // A thread's execution is compared with its parent's endpoint, where it runs.
    use adk_runtime::services::session_host::thread_host::{PolicyHost, parent_policy};
    let PolicyHost::Herdr { endpoint, .. } = parent_policy(channel) else {
        return Err("endpoint unavailable".into());
    };
    if owner.discord_token_hash != shared.token_hash
        || owner.owner_node != node
        || owner.runtime_root != root.display().to_string()
        || record.location.as_ref().is_none_or(|at| {
            at.host != "herdr"
                || at.execution_node != node
                || endpoint.execution_node != node
                || at.endpoint_config_key != endpoint.key
                || std::path::Path::new(&at.socket_addr) != endpoint.socket_path
                || at.named_session != endpoint.herdr_session
                || at.pane_id.is_empty()
        })
    {
        return Err("local owner or endpoint differs".into());
    }
    Ok((provider, ChannelId::new(channel)))
}
pub async fn check_child_clear(
    shared: &SharedData,
    pool: &PgPool,
    row: &HostedObservation,
    parent: u64,
) -> Result<(), String> {
    use crate::services::herdr_launch::{HerdrLaunchEndpoint, parent_execution};
    let HostedRecord::Known(record) = &row.record else {
        return Err("child execution unknown".into());
    };
    local(shared, record)?;
    let identity = row
        .session_key()
        .and_then(crate::domain::session_identity::SessionIdentity::parse)
        .ok_or("missing child key")?;
    if record.expected.is_none()
        || record.state == HostedState::Pending
        || identity.token_hash.as_ref() != Some(&record.owner.discord_token_hash)
        || identity.provider_from_key.as_ref() != Some(&record.owner.provider)
        || identity.tmux_name != record.owner.logical_key
    {
        return Err("child execution lacks exact bound evidence".into());
    }
    current(pool, row).await?;
    if record.state == HostedState::Retired {
        return Ok(());
    }
    let at = record.location.as_ref().ok_or("missing child pane")?;
    let endpoint = HerdrLaunchEndpoint {
        execution_node: at.execution_node.clone(),
        config_key: at.endpoint_config_key.clone(),
        socket_addr: at.socket_addr.clone(),
        herdr_session: at.named_session.clone(),
    };
    let owner = parent_execution(pool, &record.owner, &endpoint, parent).await?;
    if owner.execution_nonce == record.execution_nonce
        || owner.owner.logical_key == record.owner.logical_key
    {
        return Err("child execution aliases parent".into());
    }
    let pane = owner.location.ok_or("missing parent pane")?.pane_id;
    let target = herdr_endpoints()
        .target(record)
        .ok_or("missing child target")?;
    tokio::task::spawn_blocking(move || target.check_child_close(&pane))
        .await
        .map_err(|error| error.to_string())??;
    current(pool, row).await
}

pub async fn current(pool: &PgPool, row: &HostedObservation) -> Result<(), String> {
    #[cfg(any(test, feature = "test-support"))]
    CURRENT_READS.with(|count| count.set(count.get() + 1));
    let HostedRecord::Known(record) = &row.record else {
        return Err("unknown record".into());
    };
    let owner = &record.owner;
    let canonical = HostedLookupKey::Canonical {
        provider: &owner.provider,
        identity: CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &owner.discord_token_hash,
            channel_id: &owner.channel_id,
        },
    };
    if hosted_execution::load_hosted_execution_pg(pool, canonical).await
        != HostedLookup::Found(row.clone())
    {
        return Err("canonical execution changed or unreadable".into());
    }
    let (id, key) = crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
        pool,
        None,
        Some(&owner.provider),
        Some(CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &owner.discord_token_hash,
            channel_id: &owner.channel_id,
        }),
    )
    .await
    .map_err(|e| format!("exact session key: {e:?}"))?
    .ok_or("exact session key unavailable")?;
    if id != row.session_id() {
        return Err("exact session id differs".into());
    }
    if hosted_execution::load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key)).await
        != HostedLookup::Found(row.clone())
    {
        return Err("exact execution changed or unreadable".into());
    }
    Ok(())
}
async fn quiet(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    logical: &str,
) -> Result<(), String> {
    if let Some(mailbox) = shared.mailbox_peek(channel) {
        let state = mailbox
            .try_snapshot()
            .await
            .map_err(|_| "mailbox unreadable")?;
        if state.cancel_token.is_some()
            || state.active_user_message_id.is_some()
            || state.active_turn_nonce.is_some()
            || state.active_request_owner.is_some()
            || !state.active_absorbed_source_ids.is_empty()
            || state.pending_user_dispatch.is_some()
            || !state.pending_user_dispatch_source_ids.is_empty()
        {
            return Err("actor or dispatch is active".into());
        }
    }
    if super::super::inflight::load_inflight_state_read_only_result(provider, channel.get())?
        .is_some()
    {
        return Err("inflight execution exists".into());
    }
    if dedupe::herdr_claim_admission(logical, true).is_ok() {
        return Err("Herdr execution is admitted".into());
    }
    Ok(())
}
pub async fn recover(
    shared: &Arc<SharedData>,
    pool: &PgPool,
    candidate: &RootReplacedCandidate,
    transition: Option<&ChannelTransition<'_>>,
) -> Recovery {
    remember_candidate(candidate);
    recover_report(shared, pool, &candidate.0, transition, false).await
}
pub async fn recover_retired(
    shared: &Arc<SharedData>,
    pool: &PgPool,
    row: &HostedObservation,
    transition: Option<&ChannelTransition<'_>>,
) -> Recovery {
    let HostedRecord::Known(record) = &row.record else {
        return Recovery::Held("unknown retired execution".into());
    };
    if record.state != HostedState::Retired {
        return Recovery::Held("execution is not Retired".into());
    }
    // A completed exact row with no hold has no remaining mutation to authorize.
    if transition.is_none()
        && cache(|entries| {
            entries
                .get(&row.session_id())
                .is_some_and(|old| old.row == *row && old.result == Recovery::Retired)
        })
        && matches!(
            crate::services::claude::herdr_turn::input_held(&record.execution_nonce),
            Ok(false)
        )
    {
        return Recovery::Retired;
    }
    recover_report(shared, pool, row, transition, false).await
}
fn transition<'a>(
    shared: &'a SharedData,
    channel: ChannelId,
    borrowed: Option<&ChannelTransition<'_>>,
) -> Result<Option<ChannelTransition<'a>>, String> {
    #[cfg(any(test, feature = "test-support"))]
    TRANSITIONS.with(|count| count.set(count.get() + 1));
    if let Some(lease) = borrowed {
        return lease
            .matches(shared, channel)
            .then_some(None)
            .ok_or("borrowed transition differs".into());
    }
    ChannelTransition::try_acquire(shared, channel)
        .map(Some)
        .map_err(|_| "transition busy".into())
}
async fn recover_report(
    shared: &Arc<SharedData>,
    pool: &PgPool,
    row: &HostedObservation,
    transition: Option<&ChannelTransition<'_>>,
    marker_missing: bool,
) -> Recovery {
    let result = recover_inner(shared, pool, row, transition, marker_missing).await;
    let reported_retired = cache(|entries| {
        entries
            .get(&row.session_id())
            .is_some_and(|entry| match (&row.record, &entry.row.record) {
                (HostedRecord::Known(before), HostedRecord::Known(after)) => {
                    let mut retired = before.clone();
                    retired.state = HostedState::Retired;
                    before.state == HostedState::Bound && *after == retired
                }
                _ => false,
            })
    });
    if reported_retired || result == Recovery::Retired {
        result
    } else {
        report(row, result)
    }
}
async fn recover_inner(
    shared: &Arc<SharedData>,
    pool: &PgPool,
    row: &HostedObservation,
    borrowed: Option<&ChannelTransition<'_>>,
    marker_missing: bool,
) -> Recovery {
    let held = Recovery::Held;
    if !shared
        .restart
        .reconcile_done
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return held("restart reconciliation incomplete".into());
    }
    let HostedRecord::Known(record) = &row.record else {
        return held("unknown execution".into());
    };
    let (provider, channel) = match local(shared, record) {
        Ok(v) => v,
        Err(e) => return held(e),
    };
    if let Err(e) = current(pool, row).await {
        return held(e);
    }
    if record.state == HostedState::Retired {
        let _transition = match transition(shared, channel, borrowed) {
            Ok(lease) => lease,
            Err(why) => return held(why),
        };
        use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
        if matches!(
            parent_policy(channel.get()),
            PolicyHost::Herdr {
                via_parent: Some(_),
                ..
            }
        ) {
            let Some(probe) = herdr_endpoints().retired_probe(record) else {
                return held("missing retired child endpoint".into());
            };
            let proof = tokio::task::spawn_blocking(move || probe.observe()).await;
            if !matches!(proof, Ok(Ok(proof)) if proof.matches(record)) {
                return held("retired child end unconfirmed".into());
            }
        }
        if let Err(e) = current(pool, row).await {
            return held(e);
        }
        if let Err(e) = quiet(shared, &provider, channel, &record.owner.logical_key).await {
            return held(e);
        }
        return cleanup(shared, &provider, row, record).await;
    }
    if record.state != HostedState::Bound {
        return held("execution is not Bound".into());
    }
    #[cfg(unix)]
    if let Some(host) = herdr_endpoints().launch_host() {
        let Some(at) = record.location.as_ref() else {
            return held("local Bound location unavailable".into());
        };
        let launch = crate::services::herdr_launch::HerdrLaunchEndpoint {
            execution_node: at.execution_node.clone(),
            config_key: at.endpoint_config_key.clone(),
            socket_addr: at.socket_addr.clone(),
            herdr_session: at.named_session.clone(),
        };
        if let Err(why) = host
            .prepare_existing_policy(&launch, &record.execution_nonce)
            .await
        {
            return held(format!("policy preparation: {why:?}"));
        }
    }
    let Some(target) = herdr_endpoints().target(record) else {
        return held("registered target unavailable".into());
    };
    let proof_target = target.clone();
    let proof_record = record.clone();
    let first = match tokio::task::spawn_blocking(move || {
        if marker_missing {
            proof_target.recovery_end(&proof_record, None, true)
        } else {
            proof_target.replaced_root_end(&proof_record, None)
        }
    })
    .await
    {
        Ok(Ok(proof)) => proof,
        other => return held(format!("initial strict proof: {other:?}")),
    };
    let _transition = match transition(shared, channel, borrowed) {
        Ok(lease) => lease,
        Err(why) => return held(why),
    };
    let fence = match target.termination_fence() {
        Ok(fence) => fence,
        Err(e) => return held(format!("fence: {e:?}")),
    };
    #[cfg(any(test, feature = "test-support"))]
    run_probe(&BEFORE_CAS).await;
    let checks = async {
        local(shared, record)?;
        current(pool, row).await?;
        quiet(shared, &provider, channel, &record.owner.logical_key).await?;
        let proof_target = target.clone();
        let proof_record = record.clone();
        tokio::task::spawn_blocking(move || {
            if marker_missing {
                proof_target.recovery_end(&proof_record, Some(&first), true)
            } else {
                proof_target.replaced_root_end(&proof_record, Some(&first))
            }
        })
        .await
        .map_err(|e| e.to_string())??;
        #[cfg(any(test, feature = "test-support"))]
        run_probe(&AFTER_FINAL_PROOF).await;
        current(pool, row).await?;
        quiet(shared, &provider, channel, &record.owner.logical_key).await
    }
    .await;
    if let Err(e) = checks {
        fence.reopen();
        return held(e);
    }
    // Once CAS is attempted, its result may be uncertain: the nonce never reopens.
    #[cfg(any(test, feature = "test-support"))]
    CAS_ATTEMPTS.with(|count| count.set(count.get() + 1));
    if let Err(e) = retire_confirmed(pool, row, record).await {
        return held(format!("{e:?}"));
    }
    #[cfg(any(test, feature = "test-support"))]
    run_probe(&AFTER_CAS).await;
    let identity = HostedLookupKey::Canonical {
        provider: &record.owner.provider,
        identity: CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &record.owner.discord_token_hash,
            channel_id: &record.owner.channel_id,
        },
    };
    let retired = match hosted_execution::load_hosted_execution_pg(pool, identity).await {
        HostedLookup::Found(retired) => retired,
        other => return Recovery::RetiredCleanupPending(format!("retired read: {other:?}")),
    };
    let mut expected = record.clone();
    expected.state = HostedState::Retired;
    if retired.session_id() != row.session_id()
        || retired.record != HostedRecord::Known(expected.clone())
    {
        return Recovery::RetiredCleanupPending("retired identity differs".into());
    }
    if let Err(e) = current(pool, &retired).await {
        return Recovery::RetiredCleanupPending(e);
    }
    if let Err(e) = quiet(shared, &provider, channel, &record.owner.logical_key).await {
        return Recovery::RetiredCleanupPending(e);
    }
    cleanup(shared, &provider, &retired, &expected).await
}
async fn cleanup(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    row: &HostedObservation,
    record: &HostedExecution,
) -> Recovery {
    #[cfg(any(test, feature = "test-support"))]
    CLEANUPS.with(|n| n.set(n.get() + 1));
    if let Err(error) = crate::services::herdr_launch::runtime_marker::clear_retired(record).await {
        return report(row, Recovery::RetiredCleanupPending(error));
    }
    let nonce = record.execution_nonce.clone();
    let outcome = tokio::task::spawn_blocking(move || retired_hold::release(&nonce)).await;
    let result = match outcome {
        Ok(RetiredHoldOutcome::Durable) => match settle_captured(shared, provider, None).await {
            TerminationResult::Retired => Recovery::Retired,
            other => Recovery::RetiredCleanupPending(format!("empty turn settlement: {other:?}")),
        },
        other => Recovery::RetiredCleanupPending(format!("hold release: {other:?}")),
    };
    report(row, result)
}

pub async fn close_expired_bound(
    shared: &SharedData,
    channel: ChannelId,
    row: &HostedObservation,
    transition: &tokio::sync::OwnedMutexGuard<()>,
    holds: impl std::future::Future<Output = bool>,
) -> Result<(), &'static str> {
    let not_closed = "expired_herdr_not_closed";
    let HostedRecord::Known(record) = &row.record else {
        return Err(not_closed);
    };
    if record.state != HostedState::Bound
        || record.owner.discord_token_hash != shared.token_hash
        || record.owner.channel_id != channel.get().to_string()
        || SessionTransitionLease::borrow(shared, channel, transition).is_err()
    {
        return Err(not_closed);
    }
    let pool = shared.pg_pool.as_ref().ok_or(not_closed)?;
    let (authority, target) = CloseAuthority::for_expired_bound(record).ok_or(not_closed)?;
    if !authority.enabled() {
        return Err("expired_herdr_termination_disabled");
    }
    let row_held = async { current(pool, row).await.is_ok() && holds.await };
    let fence = close_target_execution(record, target, row_held, authority)
        .await
        .map_err(|_| not_closed)?;
    let retirement = retire_confirmed(pool, row, record).await;
    drop(fence);
    retirement.map_err(|_| "expired_herdr_retirement_changed")
}
