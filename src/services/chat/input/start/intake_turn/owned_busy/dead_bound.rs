use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState,
};
use crate::services::chat::session_transition::SessionTransitionLease as Lease;
use crate::services::claude::hosted_turn::HoldRelease;
use crate::services::hosted_launch::retire::{self, RetireRefusal};
use crate::services::session_host::{PaneReading, registry};
use crate::services::tui_prompt_dedupe::withhold_hosted_execution;

pub fn record(host: &TurnHost) -> Option<&HostedExecution> {
    let TurnHost::Hosted(plan) = host else {
        return None;
    };
    match &plan.row.as_ref()?.record {
        HostedRecord::Known(record) => Some(record),
        _ => None,
    }
}

pub fn execution_alive(host: &TurnHost) -> Option<impl Fn() -> bool + Send + use<>> {
    crate::services::chat::input::start::live_tui_binding::bound_execution_probe(record(host)?)
}

pub enum DeadBound {
    Reobserve(String),
    Retry(String),
    Refused(String),
}

pub enum LeaseRef<'a> {
    Acquire,
    Borrow(&'a tokio::sync::OwnedMutexGuard<()>),
}

pub async fn recover(
    shared: &Shared,
    (provider, channel, logical): (&ProviderKind, ChannelId, &str),
    host: &TurnHost,
    mailbox: &ChannelMailboxHandle,
    lease: LeaseRef<'_>,
    on_missing: impl FnOnce(),
) -> DeadBound {
    use crate::config::{runtime_root, session_hosts::local_node};
    use DeadBound::{Refused, Reobserve, Retry};
    let retry = |reason: &str| Retry(reason.into());
    let retired = async {
        let refused = |reason: &str| Refused(reason.into());
        let TurnHost::Hosted(plan) = host else {
            return Err(refused("host is not a local Hosted execution"));
        };
        let Some(row) = &plan.row else {
            return Err(refused("hosted row unavailable"));
        };
        let HostedRecord::Known(record) = &row.record else {
            return Err(refused("hosted record unreadable"));
        };
        let root = runtime_root().ok_or_else(|| retry("runtime root unavailable"))?;
        let node = local_node().ok_or_else(|| retry("local node unavailable"))?;
        if record.location.is_none() {
            return Err(refused("recorded pane unavailable"));
        }
        let ids = (provider, shared.token_hash.as_str(), channel, logical);
        if owner_differs(record, plan, ids, (root.as_path(), node.as_str())) {
            return Err(refused("local execution owner or endpoint differs"));
        }
        let transition = match lease {
            LeaseRef::Acquire => Lease::try_acquire(shared.as_ref(), channel),
            LeaseRef::Borrow(guard) => Lease::borrow(shared.as_ref(), channel, guard),
        }
        .map_err(|_| Reobserve("session transition busy".into()))?;
        let Some(pool) = &shared.pg_pool else {
            return Err(retry("database unavailable"));
        };
        crate::services::chat::session_termination::retired_recovery::current(pool, row)
            .await
            .map_err(Retry)?;
        let proof = registry::prove(row).await.map_err(classify)?;
        match mailbox.has_active_turn().await {
            Ok(false) => {}
            Ok(true) => return Err(Reobserve("a turn holds the channel".into())),
            Err(error) => return Err(Reobserve(format!("mailbox unread: {error:?}"))),
        }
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
        withhold_hosted_execution(logical, Some(&record.execution_nonce));
        if missing {
            on_missing();
        }
        Ok(())
    };
    match retired.await {
        Ok(()) => retry("hosted execution retired"),
        Err(why) => why,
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
