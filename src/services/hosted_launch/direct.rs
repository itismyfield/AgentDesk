use std::sync::Arc;

use sqlx::PgPool;
use tokio::runtime::Handle;

use super::{
    CHANNEL_OWNER, HostedLaunchCommand, HostedLaunchError, HostedLaunchRequest, load_row,
    relay_inactive, relay_spec, reserve_alone, retire::Scope, retire_own_pending, retire_unsent,
};
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedCasOutcome, HostedExecution, HostedOwner, HostedState, ProcessStamp,
    record_launch_evidence_pg,
};
use crate::services::agy_acp::relay::launch::RelayLaunch;
use crate::services::session_host::{HostLiveness, registry};
use crate::services::tui_o::ownership::OwnershipGate;

pub(crate) fn launch(
    pool: &PgPool,
    relay: Arc<RelayLaunch>,
    (gate, epoch): (&OwnershipGate, u64),
) -> Result<(), String> {
    let runtime = Handle::current();
    let owner = &relay.plan().owner;
    let request = HostedLaunchRequest::recorded(owner, None);
    let command = HostedLaunchCommand::relay(&relay);
    let prepare = Box::new(|_: &_, _: &_| Ok(command));
    let planned = Some(relay.clone());
    let reserved = reserve_alone(pool, request, prepare, None, None, &planned);
    let reserved = runtime
        .block_on(reserved)
        .map_err(|error| format!("{error:?}"))?;
    let start = || {
        gate.admit(|now| (now == epoch).then(|| relay.start_direct()))
            .flatten()
            .ok_or("agy gateway changed")?
            .map_err(|error| error.to_string())
    };
    let started = match reserved.checked.begin_effect() {
        Ok(_permit) => start(),
        Err(why) => Err(why),
    };
    let nonce = reserved.in_flight.nonce();
    match started {
        Ok(process) => runtime.block_on(record_process(pool, owner, nonce, process)),
        Err(why) => {
            let error = HostedLaunchError::NotSent(why);
            let retired = retire_unsent(pool, (owner, CHANNEL_OWNER), nonce, error);
            Err(format!("{:?}", runtime.block_on(retired)))
        }
    }
}

async fn record_process(
    pool: &PgPool,
    owner: &HostedOwner,
    nonce: &str,
    process: ProcessStamp,
) -> Result<(), String> {
    let row = load_row(pool, owner, CHANNEL_OWNER)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let expected = ExpectedExecution::created(owner, nonce, process);
    match record_launch_evidence_pg(pool, &row, owner, nonce, None, expected).await {
        Ok(HostedCasOutcome::Written) => Ok(()),
        other => Err(format!("relay {nonce} not recorded: {other:?}")),
    }
}

pub(crate) async fn settle(
    pool: &PgPool,
    record: &HostedExecution,
    quiet: Result<(), String>,
) -> Result<HostedState, String> {
    let nonce = &record.execution_nonce;
    let observed = record.clone();
    let (inactive, process, live) = tokio::task::spawn_blocking(move || {
        let process = match &observed.expected {
            Some(expected) => Some(expected.root.clone()),
            None => relay_spec(&observed).and_then(|spec| spec.process()),
        };
        let live = process.as_ref().map(registry::process_liveness);
        relay_inactive(&observed).map(|inactive| (inactive, process, live))
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    match (process, live) {
        (Some(process), Some(HostLiveness::Live)) if !inactive => {
            if record.expected.is_none() {
                record_process(pool, &record.owner, nonce, process).await?;
            }
            return Ok(HostedState::Pending);
        }
        (_, Some(HostLiveness::DeadOrAbsent)) => {}
        (None, _) if inactive => quiet?,
        _ => return Err(format!("recorded launch {nonce} still holds its channel")),
    }
    if record.expected.is_some() {
        let row = load_row(pool, &record.owner, CHANNEL_OWNER)
            .await
            .map_err(|error| format!("{error:?}"))?;
        let retired = registry::retire(pool, &row, Scope::Ended).await;
        retired.map_err(|error| format!("{error:?}"))?;
        return Ok(HostedState::Retired);
    }
    match retire_own_pending(pool, &record.owner, nonce, None).await? {
        HostedCasOutcome::Written => Ok(HostedState::Retired),
        HostedCasOutcome::Stale => Err(format!("launch {nonce} changed as it was retired")),
    }
}
