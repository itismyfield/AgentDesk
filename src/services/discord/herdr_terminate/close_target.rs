use std::sync::Arc;

use adk_runtime::services::session_host::herdr_gate::placed_pending::PlacedPendingTarget;
use adk_runtime::services::session_host::{HerdrTarget, TerminationFence, herdr_endpoints};
use sqlx::PgPool;

use super::{
    ChannelId, ExplicitProof, HostedObservation, HostedRecord, HostedState, NeverStartedTerminate,
    SharedData, TerminationResult, UnsentClose, guard_child_close, never_started,
};

pub(super) enum CloseTarget {
    Retired,
    Recorded(HerdrTarget),
    Placed(Box<PlacedPendingTarget>, std::time::SystemTime),
}

pub(super) fn same_clear_advance(
    before: &HostedObservation,
    after: &HostedObservation,
    resume_retired: bool,
) -> bool {
    let (HostedRecord::Known(previous), HostedRecord::Known(current)) =
        (&before.record, &after.record)
    else {
        return false;
    };
    let allowed = match (previous.state, current.state) {
        (HostedState::Pending, HostedState::Bound) => true,
        (HostedState::Pending | HostedState::Bound, HostedState::Retired) => resume_retired,
        _ => false,
    };
    let mut advanced = previous.clone();
    advanced.state = current.state;
    allowed
        && before.session_id() == after.session_id()
        && before.session_key() == after.session_key()
        && advanced == *current
}

impl CloseTarget {
    pub(super) async fn fenced(
        pool: &PgPool,
        row: &HostedObservation,
        (shared, channel): (&Arc<SharedData>, ChannelId),
        proof: &ExplicitProof,
        never_started: Option<&NeverStartedTerminate>,
        placed_pending: bool,
    ) -> Result<(Self, Arc<TerminationFence>, UnsentClose), TerminationResult> {
        use TerminationResult::{Indeterminate, Refused};
        guard_child_close(pool, row).await.map_err(Refused)?;
        let HostedRecord::Known(record) = &row.record else {
            return Err(Refused("unknown execution".into()));
        };
        let retired = record.state == HostedState::Retired;
        let (target, fence) = if placed_pending && !retired {
            if let Some(asked) = never_started {
                asked.qualify(shared, channel, true).await?;
            }
            let target = herdr_endpoints()
                .placed_pending_target(record)
                .ok_or_else(|| Refused("missing placed Pending endpoint".into()))?;
            let (fence, created) = never_started::placed_fence(channel, record, &target)?;
            (
                CloseTarget::Placed(Box::new(target), created),
                Arc::new(fence),
            )
        } else if retired {
            let probe = herdr_endpoints()
                .retired_probe(record)
                .ok_or_else(|| Refused("missing retired endpoint".into()))?;
            let (fence, proof) = tokio::task::spawn_blocking(move || probe.confirm())
                .await
                .map_err(|error| Indeterminate(error.to_string()))?
                .map_err(|error| {
                    if error.retryable() {
                        Indeterminate(format!("{error:?}"))
                    } else {
                        Refused(format!("{error:?}"))
                    }
                })?;
            if !proof.matches(record) {
                return Err(Refused("retired execution changed".into()));
            }
            (CloseTarget::Retired, Arc::new(fence))
        } else {
            let target = herdr_endpoints()
                .target(record)
                .ok_or_else(|| Refused("missing launch evidence".into()))?;
            let target = if *proof == ExplicitProof::ByPane {
                target.verified_by_pane()
            } else {
                target
            };
            let shut = match never_started {
                Some(asked) => asked.fence(shared, channel, record, &target).await,
                None => target
                    .termination_fence()
                    .map_err(|error| Refused(format!("{error:?}"))),
            };
            (CloseTarget::Recorded(target), Arc::new(shut?))
        };
        let unsent = UnsentClose((!retired).then(|| fence.clone()));
        #[cfg(any(test, feature = "test-support"))]
        super::run_probe(&super::AFTER_FENCE).await;
        Ok((target, fence, unsent))
    }
}
