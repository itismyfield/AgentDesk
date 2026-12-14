//! An HTTP force cancel's way into the P11 terminate service: the scoped run and its postlude
//! share one detached task, and the postlude runs only while the [`RetiredExclusion`] is held;
//! the owner is woken after its released step.

use futures::FutureExt;
use futures::future::BoxFuture;
use sqlx::PgPool;

use super::{
    ChannelRuntimeLookup, ExplicitProof, HostedObservation, Logged, OperatorTerminate,
    RetiredExclusion, TerminateScope, TerminationResult, runtime_of, terminate_with_scope,
};
use crate::db::dispatched_sessions::hosted_execution::http_force::active_dispatch_pg;
use crate::services::discord::session_transition::SessionTransitionGuard;
use crate::services::session_host::operation_policy::terminate_enabled;
pub use crate::services::turn_orchestrator::{Expected, Released};

/// Runs the scoped terminate bound to `expected`, on a retire `postlude` under the held exclusion
/// and then its released step before the result is logged.
pub async fn terminate_for_http<T, P>(
    registry: &(impl ChannelRuntimeLookup + ?Sized),
    pool: PgPool,
    (request, expected): (OperatorTerminate, Expected),
    reason: &str,
    postlude: P,
) -> (TerminationResult, Option<T>)
where
    T: Released,
    P: for<'a> FnOnce(&'a RetiredExclusion) -> BoxFuture<'a, T> + Send + 'static,
{
    terminate_for_http_with_transition(registry, pool, (request, expected), reason, None, postlude)
        .await
}

pub async fn terminate_for_http_with_transition<T, P>(
    registry: &(impl ChannelRuntimeLookup + ?Sized),
    pool: PgPool,
    (request, expected): (OperatorTerminate, Expected),
    reason: &str,
    transition: Option<(std::sync::Arc<super::SharedData>, SessionTransitionGuard)>,
    postlude: P,
) -> (TerminationResult, Option<T>)
where
    T: Released,
    P: for<'a> FnOnce(&'a RetiredExclusion) -> BoxFuture<'a, T> + Send + 'static,
{
    if !terminate_enabled() {
        return (TerminationResult::Disabled, None);
    }
    let logged = Logged {
        key: request.session_key.clone(),
        nonce: request.execution_nonce.clone(),
        reason: reason.into(),
        verify_by_pane: false,
        started: std::time::Instant::now(),
    };
    let shared = match runtime_of(registry, &pool, &request.session_key).await {
        Ok(shared) => shared,
        Err(result) => {
            logged.write(&result);
            return (result, None);
        }
    };
    let transition = match transition {
        Some((held, guard)) if std::sync::Arc::ptr_eq(&held, &shared) => Some(guard),
        Some(_) => {
            let result = TerminationResult::Refused("resume runtime changed".into());
            logged.write(&result);
            return (result, None);
        }
        None => None,
    };
    let run = tokio::spawn(async move {
        let service = async {
            let scoped = terminate_with_scope(
                request,
                shared,
                &pool,
                TerminateScope {
                    expected: Some(expected),
                    resume_retired: false,
                    proof: ExplicitProof::Recorded,
                    never_started: None,
                    transition,
                },
            );
            match scoped.await {
                Ok((exclusion, wake)) => {
                    #[cfg(any(test, feature = "test-support"))]
                    super::run_probe(&super::BEFORE_POSTLUDE).await;
                    let applied = postlude(&exclusion).await;
                    drop(exclusion);
                    let applied = applied.released().await;
                    wake.after_release().await;
                    (TerminationResult::Retired, Some(applied))
                }
                Err(result) => (result, None),
            }
        };
        let panicked = || {
            (
                TerminationResult::Indeterminate("terminate task panicked".into()),
                None,
            )
        };
        let outcome = std::panic::AssertUnwindSafe(service)
            .catch_unwind()
            .await
            .unwrap_or_else(|_| panicked());
        logged.write(&outcome.0);
        outcome
    });
    let cancelled = TerminationResult::Indeterminate("terminate task cancelled".into());
    run.await.unwrap_or((cancelled, None))
}

/// Whether the row still names the expected dispatch as its active one; no expectation holds.
pub(super) async fn dispatch_holds(
    pool: &PgPool,
    row: &HostedObservation,
    expected: Option<&Expected>,
) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    active_dispatch_pg(pool, row.session_id()).await.as_ref() == Ok(&expected.dispatch)
}
