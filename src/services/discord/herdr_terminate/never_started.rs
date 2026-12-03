//! The automatic end of a Claude Pending execution that never started: asked only by the front
//! that waited a due on it, it closes nothing once a start is logged or any turn holds the channel.
use std::{future::Future, sync::Arc};

use sqlx::PgPool;

use super::{ChannelId, OperatorTerminate, SharedData, TerminationResult, terminate_scoped};
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedState};
use crate::services::discord::queue_io::input_owner::drive::Front;
use crate::services::session_host::herdr_gate::placed_pending::PlacedPendingTarget;
use crate::services::session_host::{HerdrTarget, TerminationFence};
use crate::services::turn_orchestrator::RetryWaitCause;

/// One front's request to end the execution its wait named; nothing here is an operator's word.
pub struct NeverStartedTerminate {
    pub session_key: String,
    pub execution_nonce: String,
    /// The native session the launch named, whose logged start means the execution started.
    pub session_id: String,
    pub front: Front,
    pub claim_number: u64,
}

impl NeverStartedTerminate {
    /// Only a placed Claude Pending can be ended this way.
    pub(super) fn admits(&self, record: &HostedExecution) -> bool {
        record.owner.provider == "claude"
            && record.state == HostedState::Pending
            && record.location.is_some()
    }

    /// Shuts the execution's fence only when the log was read and holds no start. The read and the
    /// shut share the pane's source authority with every writer of a start, so one wins whole.
    pub(super) async fn fence(
        &self,
        shared: &Arc<SharedData>,
        channel: ChannelId,
        record: &HostedExecution,
        target: &HerdrTarget,
    ) -> Result<TerminationFence, TerminationResult> {
        self.qualify(shared, channel, false).await?;
        let logical = record.owner.logical_key.as_str();
        crate::services::tmux_common::with_tmux_source_authority(logical, |_| {
            let (nonce, session) = (&self.execution_nonce, &self.session_id);
            let read = crate::services::claude::herdr_turn::start_log_read;
            match read(channel.get(), logical, nonce, session) {
                Ok(false) => {}
                Ok(true) => return Err(TerminationResult::Refused("execution started".into())),
                Err(error) => {
                    return Err(TerminationResult::Refused(format!(
                        "start log unreadable: {error}"
                    )));
                }
            }
            target
                .termination_fence()
                .map_err(|error| TerminationResult::Refused(format!("{error:?}")))
        })
    }

    pub(super) async fn qualify(
        &self,
        shared: &Arc<SharedData>,
        channel: ChannelId,
        unproven: bool,
    ) -> Result<(), TerminationResult> {
        use TerminationResult::Refused;
        let (front, number) = (self.front.clone(), self.claim_number);
        let asked = self.execution_nonce.clone();
        let Some(mailbox) = shared.mailbox_peek(channel) else {
            return Err(Refused("claim no longer qualifies".into()));
        };
        let qualified = mailbox.v2_request(move |slot| {
            let named = slot
                .as_ref()
                .and_then(|owner| owner.never_started_close_cause((&front, number)));
            Ok(named.is_some_and(|cause| {
                cause.nonce() == Some(asked.as_str())
                    && unproven == matches!(cause, RetryWaitCause::PendingUnproven { .. })
            }))
        });
        if qualified.await != Ok(true) {
            return Err(Refused("claim no longer qualifies".into()));
        }
        Ok(())
    }
}

/// The log and fence share the source authority with the start writer.
pub(super) fn placed_fence(
    channel: ChannelId,
    record: &HostedExecution,
    target: &PlacedPendingTarget,
) -> Result<(TerminationFence, std::time::SystemTime), TerminationResult> {
    use crate::services::tui_prompt_dedupe::{binding_context, binding_events};
    use TerminationResult::Refused;
    let logical = &record.owner.logical_key;
    let nonce = &record.execution_nonce;
    crate::services::tmux_common::with_tmux_source_authority(logical, |_| {
        let context = binding_context::execution_context("claude", nonce).map_err(Refused)?;
        if context.tmux_session != *logical
            || context.channel_id != Some(channel.get())
            || context.owner_runtime_root != record.owner.runtime_root
            || context.expected_native_session_id.is_none()
            || binding_context::observe_spawn_nonce_marker(logical)
                != binding_context::SpawnNonceMarker::Known(nonce.clone())
            || crate::services::herdr_launch::unplaced::launch_in_flight(nonce)
        {
            return Err(Refused("placed Pending launch context not ready".into()));
        }
        let unreadable = |detail| Refused(format!("start log unreadable: {detail}"));
        let log = binding_events::records_strict(channel.get())
            .map_err(|error| unreadable(error.to_string()))?
            .map_err(|error| unreadable(format!("{error:?}")))?;
        if log.iter().any(|event| {
            event.tmux_session == *logical
                && event.provider == "claude"
                && event.execution_nonce.as_deref() == Some(nonce.as_str())
                && !matches!(event.new, binding_events::BindingTarget::Rejected { .. })
        }) {
            return Err(Refused("execution started".into()));
        }
        let fence = target
            .fence()
            .map_err(|error| Refused(format!("{error:?}")))?;
        Ok((fence, context.created_at.into()))
    })
}

pub(super) async fn end_placed(
    target: PlacedPendingTarget,
    created: std::time::SystemTime,
    fence: &Arc<TerminationFence>,
    unsent: super::UnsentClose,
    may_close: bool,
    current: impl Future<Output = Result<(), TerminationResult>>,
) -> Result<(), TerminationResult> {
    use TerminationResult::{Indeterminate, Refused};
    let (target, warrant) = tokio::task::spawn_blocking(move || {
        let warrant = target.observe(created);
        (target, warrant)
    })
    .await
    .map_err(|error| Indeterminate(error.to_string()))?;
    current.await?;
    if !super::terminate_enabled() {
        return Err(TerminationResult::Disabled);
    }
    if let Some(warrant) = warrant.map_err(Refused)? {
        if !may_close {
            return Err(Refused("retired placed Pending pane is present".into()));
        }
        let held = fence.clone();
        unsent.disarm();
        let result = tokio::task::spawn_blocking(move || {
            super::terminate_herdr_once(super::OperatorTerminateWarrant::issue_placed(
                warrant, &held,
            ))
        })
        .await
        .map_err(|error| Indeterminate(error.to_string()))?;
        super::sent_close(result, fence)?;
        #[cfg(any(test, feature = "test-support"))]
        super::run_probe(&super::AFTER_CLOSE).await;
        let ended = tokio::task::spawn_blocking(move || target.observe(created))
            .await
            .map_err(|error| Indeterminate(error.to_string()))?
            .map_err(Indeterminate)?;
        if ended.is_some() {
            return Err(Indeterminate("placed Pending pane still present".into()));
        }
    } else {
        unsent.disarm();
    }
    Ok(())
}

/// Ends the execution `request` names if it still never started; `Retired` only once its pane and
/// provider are gone. No turn is captured or settled, and the asking drive is not woken.
pub async fn terminate_never_started(
    request: NeverStartedTerminate,
    shared: Arc<SharedData>,
    pool: &PgPool,
) -> TerminationResult {
    let scoped = OperatorTerminate {
        session_key: request.session_key.clone(),
        execution_nonce: request.execution_nonce.clone(),
    };
    match terminate_scoped(
        scoped,
        shared,
        pool,
        None,
        false,
        (false, false),
        Some(&request),
    )
    .await
    {
        Ok((exclusion, _wake)) => {
            drop(exclusion);
            TerminationResult::Retired
        }
        Err(result) => result,
    }
}
