use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState,
};
use crate::services::claude::hosted_turn::HoldRelease;
use crate::services::discord::session_transition::SessionTransitionLease;
use crate::services::hosted_launch::retire::{self, RetireRefusal};
use crate::services::session_host::{PaneReading, registry};
use crate::services::turn_host::HostedRefusal;

pub(in crate::services::discord) fn record(host: &TurnHost) -> Option<&HostedExecution> {
    let TurnHost::Hosted(plan) = host else {
        return None;
    };
    match &plan.row.as_ref()?.record {
        HostedRecord::Known(record) => Some(record),
        _ => None,
    }
}

pub(in crate::services::discord) fn execution_alive(
    host: &TurnHost,
) -> Option<impl Fn() -> bool + Send + use<>> {
    crate::services::discord::router::message_handler::live_tui_binding::bound_execution_probe(
        record(host)?,
    )
}

pub(in crate::services::discord) enum DeadBound {
    Reobserve(String),
    Retry(String),
    Refused(String),
}

pub(in crate::services::discord) enum LeaseRef<'a> {
    Acquire,
    Borrow(&'a tokio::sync::OwnedMutexGuard<()>),
}

pub(in crate::services::discord) async fn recover(
    shared: &Shared,
    (provider, channel, key, logical): (&ProviderKind, ChannelId, Option<&str>, &str),
    host: &TurnHost,
    mailbox: &ChannelMailboxHandle,
    lease: LeaseRef<'_>,
    on_missing: impl FnOnce(),
) -> Result<(), DeadBound> {
    use DeadBound::{Refused, Retry};
    let refused = |reason: &str| Refused(reason.into());
    let TurnHost::Hosted(plan) = host else {
        return Err(refused("host is not a local Hosted execution"));
    };
    let row = plan
        .row
        .as_ref()
        .ok_or_else(|| refused("hosted row unavailable"))?;
    let HostedRecord::Known(record) = &row.record else {
        return Err(refused("hosted record unreadable"));
    };
    let root =
        crate::config::runtime_root().ok_or_else(|| Retry("runtime root unavailable".into()))?;
    let node = crate::config::session_hosts::local_node()
        .ok_or_else(|| Retry("local node unavailable".into()))?;
    if record.location.is_none() {
        return Err(refused("recorded pane unavailable"));
    }
    let ids = (provider, shared.token_hash.as_str(), channel, logical);
    if owner_differs(record, plan, ids, (root.as_path(), node.as_str())) {
        return Err(refused("local execution owner or endpoint differs"));
    }
    let transition = exclusion(shared, channel, lease)?;
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or_else(|| Retry("database unavailable".into()))?;
    crate::services::discord::session_termination::retired_recovery::current(pool, row)
        .await
        .map_err(Retry)?;
    let proof = registry::prove(row).await.map_err(classify)?;
    no_turn(mailbox).await?;
    let done = registry::retire_proven(pool, row, record, &proof)
        .await
        .map_err(classify)?;
    let missing = matches!(proof.reading, PaneReading::Missing);
    if missing {
        retire::note_missing(record);
    }
    drop(transition);
    if missing && done.hold != HoldRelease::Released {
        return Err(refused(
            "retired execution input hold could not be released",
        ));
    }
    crate::services::tui_prompt_dedupe::withhold_hosted_execution(
        logical,
        Some(&record.execution_nonce),
    );
    if missing {
        on_missing();
    }
    let mut expected = record.clone();
    expected.state = HostedState::Retired;
    match crate::services::turn_host::for_turn(Some(pool), provider, channel.get(), key).await {
        TurnHost::Hosted(next)
            if next
                .row
                .as_ref()
                .is_some_and(|row| row.record == HostedRecord::Known(expected.clone())) =>
        {
            Ok(())
        }
        TurnHost::Hosted(_) if !missing => Err(DeadBound::Reobserve(
            "hosted execution changed after retirement".into(),
        )),
        TurnHost::Refused(
            reason @ (HostedRefusal::HostedRowUnreadable { .. }
            | HostedRefusal::AdmissionStopped { .. }
            | HostedRefusal::OWriterNotReady),
        ) if !missing => Err(Retry(reason.to_string())),
        _ => Err(refused(
            "fresh Hosted execution is not admissible after retirement",
        )),
    }
}

fn owner_differs(
    record: &HostedExecution,
    plan: &crate::services::turn_host::HostedTurnPlan,
    (provider, token_hash, channel, logical): (&ProviderKind, &str, ChannelId, &str),
    (root, node): (&std::path::Path, &str),
) -> bool {
    record.state != HostedState::Bound
        || record.owner.provider != provider.as_str()
        || record.owner.discord_token_hash != token_hash
        || record.owner.channel_id != channel.get().to_string()
        || record.owner.logical_key != logical
        || root != std::path::Path::new(&record.owner.runtime_root)
        || node != record.owner.owner_node
        || record.owner.owner_node != plan.endpoint.execution_node
        || !plan.places(record)
}

fn exclusion<'a>(
    shared: &'a Shared,
    channel: ChannelId,
    lease: LeaseRef<'a>,
) -> Result<SessionTransitionLease<'a, crate::services::discord::SharedData>, DeadBound> {
    match lease {
        LeaseRef::Acquire => SessionTransitionLease::try_acquire(shared.as_ref(), channel),
        LeaseRef::Borrow(guard) => SessionTransitionLease::borrow(shared.as_ref(), channel, guard),
    }
    .map_err(|_| DeadBound::Reobserve("session transition busy".into()))
}

async fn no_turn(mailbox: &ChannelMailboxHandle) -> Result<(), DeadBound> {
    match mailbox.has_active_turn().await {
        Ok(false) => {}
        Ok(true) => return Err(DeadBound::Reobserve("a turn holds the channel".into())),
        Err(error) => return Err(DeadBound::Reobserve(format!("mailbox unread: {error:?}"))),
    }
    Ok(())
}

fn classify(error: RetireRefusal) -> DeadBound {
    let reason = format!("retire: {error:?}");
    match error {
        RetireRefusal::Unproven(_) | RetireRefusal::ProviderRunning => DeadBound::Reobserve(reason),
        RetireRefusal::Changed(_) | RetireRefusal::NoLocalEndpoint => DeadBound::Retry(reason),
        RetireRefusal::NoRow(_) => DeadBound::Refused(reason),
    }
}

#[cfg(test)]
#[path = "dead_bound_tests.rs"]
mod tests;
