#[cfg(any(unix, test, feature = "test-support"))]
use futures::future::BoxFuture;

#[cfg(any(unix, test, feature = "test-support"))]
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
#[cfg(unix)]
use crate::services::termination_audit::host_terminate::{CloseAuthority, RetireFailure};

#[cfg(any(unix, test, feature = "test-support"))]
pub(crate) type UnrecordedClose =
    for<'a> fn(&'a HostedExecution, BoxFuture<'a, bool>) -> BoxFuture<'a, Result<(), String>>;

#[cfg(unix)]
pub(crate) type RetireBound = for<'a> fn(
    &'a sqlx::PgPool,
    &'a crate::db::dispatched_sessions::hosted_execution::HostedObservation,
    CloseAuthority,
) -> BoxFuture<'a, Result<(), RetireFailure>>;

#[cfg(any(unix, test, feature = "test-support"))]
#[derive(Clone, Copy)]
pub struct OwnerPort {
    pub close_unrecorded: UnrecordedClose,
    #[cfg(unix)]
    pub retire_bound: RetireBound,
}
