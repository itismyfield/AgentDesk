//! The Discord runtime's side of a Herdr launch and of an unplaced Pending's resolution.

use futures::future::BoxFuture;

use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::herdr_launch::OwnerPort;
#[cfg(unix)]
use crate::services::termination_audit::host_terminate::CloseAuthority;

pub const HERDR_OWNER_PORT: OwnerPort = OwnerPort {
    takeover_ended: super::note_takeover_ended,
    close_unrecorded,
    #[cfg(unix)]
    retire_bound,
};

#[cfg(unix)]
fn close_unrecorded<'a>(
    orphan: &'a HostedExecution,
    holds: BoxFuture<'a, bool>,
) -> BoxFuture<'a, Result<(), String>> {
    Box::pin(async move {
        let closed =
            super::herdr_terminate::close_execution(orphan, holds, CloseAuthority::Operator).await;
        closed.map(drop).map_err(|result| format!("{result:?}"))
    })
}

#[cfg(unix)]
fn retire_bound<'a>(
    pool: &'a sqlx::PgPool,
    row: &'a crate::db::dispatched_sessions::hosted_execution::HostedObservation,
    authority: CloseAuthority,
) -> BoxFuture<'a, Result<(), String>> {
    use super::herdr_terminate::{close_execution, retire_confirmed};
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedRecord, HostedState,
    };
    Box::pin(async move {
        if let CloseAuthority::Replacement(proof) = &authority
            && proof.row() != row
        {
            return Err("codex herdr replacement: observation changed".into());
        }
        let record = match &row.record {
            HostedRecord::Known(record) if record.state == HostedState::Bound => record,
            _ => return Err("expected a bound execution".into()),
        };
        let holds = async {
            let current = crate::services::claude::herdr_turn::load(pool, &record.owner).await;
            matches!(current, HostedLookup::Found(current) if &current == row)
        };
        let _fence = close_execution(record, holds, authority)
            .await
            .map_err(|e| format!("{e:?}"))?;
        retire_confirmed(pool, row, record)
            .await
            .map_err(|e| format!("{e:?}"))
    })
}

/// The terminate service is Unix only; elsewhere an orphan is never closed and the row holds.
#[cfg(not(unix))]
fn close_unrecorded<'a>(
    _: &'a HostedExecution,
    _: BoxFuture<'a, bool>,
) -> BoxFuture<'a, Result<(), String>> {
    Box::pin(async { Err("unsupported on this platform".into()) })
}

#[cfg(unix)]
pub(super) async fn agy_boot_gateway(
    http: &std::sync::Arc<super::serenity::Http>,
    shared: &super::SharedData,
    pool: &sqlx::PgPool,
) -> Option<super::outbound::o_writer_io::GatewayPort> {
    let Ok(Ok(bot)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), http.get_current_user()).await
    else {
        return None;
    };
    Some(
        super::outbound::o_writer_io::GatewayPort::new(http.clone(), bot.id.get())
            .with_owner_scope(
                crate::services::cluster::intake_router_hook::owner_record::output::Scope {
                    pool: pool.clone(),
                    provider: shared.provider.as_str().to_owned(),
                },
            ),
    )
}

#[cfg(unix)]
pub(super) async fn retire_agy_boot_pending(
    shared: &super::SharedData,
    pool: &sqlx::PgPool,
    record: HostedExecution,
    epoch: u64,
) -> Result<bool, String> {
    let channel = record
        .owner
        .channel_id
        .parse::<u64>()
        .map_err(|_| "agy Pending destination is invalid")?;
    let transition = super::session_transition::UnplacedLease::try_acquire(
        shared,
        super::serenity::ChannelId::new(channel),
    )
    .map_err(|_| "agy Pending channel transition busy")?;
    let host = adk_runtime::services::claude::herdr_turn::boot_launch_host()
        .ok_or("agy Pending host unavailable")?;
    crate::services::tui_o::writer::agy_delivery::boot_recovery::retire_unadmitted_pending(
        pool,
        record,
        (transition, epoch, HERDR_OWNER_PORT),
        host,
    )
    .await
}
