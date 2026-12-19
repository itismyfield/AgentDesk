//! What a Herdr launch and an unplaced resolution hand back to the channel owner's runtime.

#[cfg(any(unix, test, feature = "test-support"))]
use futures::future::BoxFuture;

#[cfg(any(unix, test, feature = "test-support"))]
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;

/// Closes `orphan`, an execution no row records, if `holds` still reads true once its fence is
/// shut; `Ok` only when its pane and provider are gone.
#[cfg(any(unix, test, feature = "test-support"))]
pub(crate) type UnrecordedClose =
    for<'a> fn(&'a HostedExecution, BoxFuture<'a, bool>) -> BoxFuture<'a, Result<(), String>>;

#[cfg(unix)]
pub enum RetireFailure {
    Refused(String),
    Unconfirmed(String),
    Ended(String),
}

#[cfg(unix)]
pub(crate) type RetireBound = for<'a> fn(
    &'a sqlx::PgPool,
    &'a crate::db::dispatched_sessions::hosted_execution::HostedObservation,
    crate::services::termination_audit::host_terminate::CloseAuthority,
) -> BoxFuture<'a, Result<(), RetireFailure>>;

/// The owner runtime's side of a launch; the runtime that owns the channel supplies it.
#[cfg(any(unix, test, feature = "test-support"))]
#[derive(Clone, Copy)]
pub struct OwnerPort {
    pub close_unrecorded: UnrecordedClose,
    #[cfg(unix)]
    pub retire_bound: RetireBound,
}
