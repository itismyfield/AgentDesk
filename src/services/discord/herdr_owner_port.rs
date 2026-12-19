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
        super::herdr_terminate::guard_child_close(pool, row).await?;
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
pub(super) type BootOwner = (
    OwnerPort,
    std::sync::Arc<dyn crate::services::herdr_launch::HerdrLaunchHost>,
);

#[cfg(unix)]
pub(super) fn agy_boot_host() -> Result<BootOwner, String> {
    crate::services::claude::herdr_turn::boot_launch_host()
        .map(|host| (HERDR_OWNER_PORT, host))
        .ok_or_else(|| "agy Pending host unavailable".into())
}
