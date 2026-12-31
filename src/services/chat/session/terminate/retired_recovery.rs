use super::*;
use crate::services::chat::session_transition::SessionTransitionLease;
pub(in crate::services::chat) type ChannelTransition<'a> = SessionTransitionLease<'a, SharedData>;
use crate::services::hosted_launch::retired_hold::{self, RetiredHoldOutcome};
use crate::services::tui_prompt_dedupe as dedupe;
use adk_runtime::services::session_host::registry;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    Held(String),
    RetiredCleanupPending(String),
    Retired,
}
#[derive(Clone)]
struct Cached {
    row: HostedObservation,
    result: Recovery,
}
type Cache = std::sync::Mutex<BTreeMap<i64, Cached>>;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static TRANSITIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static CLEANUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
fn cache<R>(use_it: impl FnOnce(&mut BTreeMap<i64, Cached>) -> R) -> R {
    static CACHE: Cache = std::sync::Mutex::new(BTreeMap::new());
    use_it(
        &mut CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}
pub fn prune(rows: &[HostedObservation]) {
    cache(|entries| entries.retain(|_, entry| rows.contains(&entry.row)));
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
                "hosted_root_replaced_recovery"
            );
        }
        entries.insert(
            row.session_id(),
            Cached {
                row: row.clone(),
                result: result.clone(),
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
#[cfg(any(test, feature = "test-support"))]
pub use super::authority::CURRENT_READS;
pub use super::authority::{check_child_clear, current, supports_recovery};
pub fn local(
    shared: &SharedData,
    record: &HostedExecution,
) -> Result<(ProviderKind, ChannelId), String> {
    super::authority::local(&shared.token_hash, record)
}

async fn quiet(shared: &SharedData, channel: ChannelId, logical: &str) -> Result<(), String> {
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
        {
            return Err("actor or dispatch is active".into());
        }
    }
    if dedupe::hosted_claim_admission(logical, true).is_ok() {
        return Err("session execution is admitted".into());
    }
    Ok(())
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
    if transition.is_none()
        && cache(|entries| {
            entries
                .get(&row.session_id())
                .is_some_and(|old| old.row == *row && old.result == Recovery::Retired)
        })
        && matches!(
            crate::services::claude::hosted_turn::input_held(&record.execution_nonce),
            Ok(false)
        )
    {
        return Recovery::Retired;
    }
    recover_report(shared, pool, row, transition).await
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
) -> Recovery {
    if !shared
        .restart
        .reconcile_done
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Recovery::Held("restart reconciliation incomplete".into());
    }
    let result = recover_inner(shared, pool, row, transition).await;
    if result == Recovery::Retired {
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
) -> Recovery {
    let held = Recovery::Held;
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
    let _transition = match transition(shared, channel, borrowed) {
        Ok(lease) => lease,
        Err(why) => return held(why),
    };
    use crate::services::session_host::thread_host::{PolicyHost, parent_policy_for};
    if record.direct
        || matches!(
            parent_policy_for(channel.get(), provider.as_str()),
            PolicyHost::Hosted {
                via_parent: Some(_),
                ..
            }
        )
    {
        if !matches!(registry::execution_ended(record).await, Ok(Some(true))) {
            return held("retired child end unconfirmed".into());
        }
    }
    if let Err(e) = current(pool, row).await {
        return held(e);
    }
    if let Err(e) = quiet(shared, channel, &record.owner.logical_key).await {
        return held(e);
    }
    cleanup(shared, &provider, row, record).await
}

async fn cleanup(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    row: &HostedObservation,
    record: &HostedExecution,
) -> Recovery {
    #[cfg(any(test, feature = "test-support"))]
    CLEANUPS.with(|n| n.set(n.get() + 1));
    if let Err(error) = crate::services::hosted_launch::runtime_marker::clear_retired(record).await
    {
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
    let not_closed = "expired_hosted_not_closed";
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
    let row_held = async { current(pool, row).await.is_ok() && holds.await };
    let (authority, target) = CloseAuthority::for_expired_bound(record).ok_or(not_closed)?;
    if !authority.enabled() {
        return Err("expired_hosted_termination_disabled");
    }
    guard_child_close(pool, row).await.map_err(|_| not_closed)?;
    let fence = close_target_execution((record, Some(target)), row_held)
        .await
        .map_err(|_| not_closed)?;
    let retirement = retire_confirmed(pool, row, record).await;
    drop(fence);
    retirement.map_err(|_| "expired_hosted_retirement_changed")
}
