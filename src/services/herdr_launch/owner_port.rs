#[cfg(any(unix, test, feature = "test-support"))]
use futures::future::BoxFuture;

#[cfg(unix)]
use crate::services::termination_audit::host_terminate::{CloseAuthority, RetireFailure};

#[cfg(unix)]
pub(crate) type RetireBound = for<'a> fn(
    &'a sqlx::PgPool,
    &'a crate::db::dispatched_sessions::hosted_execution::HostedObservation,
    CloseAuthority,
) -> BoxFuture<'a, Result<(), RetireFailure>>;

#[cfg(any(unix, test, feature = "test-support"))]
#[derive(Clone, Copy)]
pub struct OwnerPort {
    #[cfg(unix)]
    pub retire_bound: RetireBound,
}
