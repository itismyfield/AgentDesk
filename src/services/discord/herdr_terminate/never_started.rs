//! The automatic end of a Claude Pending execution that never started: asked only by the front
//! that waited a due on it, it closes nothing once a start is logged or any turn holds the channel.
use std::{future::Future, sync::Arc, time::SystemTime};

use sqlx::PgPool;

use super::{
    ChannelId, ExplicitProof, OperatorTerminate, OperatorTerminateWarrant, SharedData,
    TerminationResult, UnsentClose, terminate_herdr_once, terminate_scoped,
};
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedState};
use crate::services::discord::queue_io::input_owner::drive::Front;
use crate::services::session_host::herdr_gate::placed_pending::PlacedPendingTarget;
use crate::services::session_host::{self, HerdrGateRefusal, TerminationFence};
use crate::services::tui_prompt_dedupe::{binding_context, binding_events};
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
    /// The requested nonce must still be a placed Claude Pending.
    pub(super) fn admits(&self, record: &HostedExecution) -> bool {
        record.owner.provider == "claude"
            && record.state == HostedState::Pending
            && record.location.is_some()
    }

    pub(super) async fn qualify(
        &self,
        shared: &Arc<SharedData>,
        channel: ChannelId,
        unproven: bool,
    ) -> Result<(), TerminationResult> {
        let refused = || TerminationResult::Refused("claim no longer qualifies".into());
        let mailbox = shared.mailbox_peek(channel).ok_or_else(refused)?;
        let (front, number) = (self.front.clone(), self.claim_number);
        let nonce = self.execution_nonce.clone();
        let qualified = mailbox.v2_request(move |slot| {
            let cause = slot
                .as_ref()
                .and_then(|owner| owner.never_started_close_cause((&front, number)));
            Ok(cause.is_some_and(|cause| {
                cause.nonce() == Some(nonce.as_str())
                    && unproven == matches!(cause, RetryWaitCause::PendingUnproven { .. })
            }))
        });
        if qualified.await != Ok(true)
            || shared
                .mailbox_peek(channel)
                .is_none_or(|current| !current.same_actor(&mailbox))
        {
            return Err(refused());
        }
        Ok(())
    }

    /// Shuts the execution's fence only when the log was read and holds no start. The read and the
    /// shut share the pane's source authority with every writer of a start, so one wins whole.
    pub(super) async fn fence(
        &self,
        shared: &Arc<SharedData>,
        channel: ChannelId,
        record: &HostedExecution,
        shut: impl FnOnce() -> Result<TerminationFence, HerdrGateRefusal> + Send,
    ) -> Result<TerminationFence, TerminationResult> {
        use TerminationResult::Refused;
        self.qualify(shared, channel, false).await?;
        let logical = record.owner.logical_key.as_str();
        session_host::with_tmux_source_authority(logical, |_| {
            let (nonce, session) = (&self.execution_nonce, &self.session_id);
            let read = crate::services::tui_prompt_dedupe::binding_events::start_log_read;
            match read(channel.get(), logical, nonce, session) {
                Ok(false) => {}
                Ok(true) => return Err(Refused("execution started".into())),
                Err(error) => return Err(Refused(format!("start log unreadable: {error}"))),
            }
            shut().map_err(|error| Refused(format!("{error:?}")))
        })
    }
}

/// Take the fence under the same source authority used by the start writer.
pub(super) fn placed_fence(
    channel: ChannelId,
    record: &HostedExecution,
    target: &PlacedPendingTarget,
) -> Result<(TerminationFence, SystemTime), TerminationResult> {
    use TerminationResult::Refused;
    let logical = &record.owner.logical_key;
    let nonce = &record.execution_nonce;
    session_host::with_tmux_source_authority(logical, |_| {
        let provider = record.owner.provider.as_str();
        let kind = crate::services::tui_o::cutover::intake_route::provider_kind(provider)
            .ok_or_else(|| Refused("missing TUI execution".into()))?;
        let context = binding_context::execution_context(provider, nonce).map_err(Refused)?;
        let first_input = matches!(
            kind,
            crate::services::agent_protocol::RuntimeHandoffKind::CodexTui
        );
        if context.tmux_session != *logical
            || context.channel_id != Some(channel.get())
            || context.owner_runtime_root != record.owner.runtime_root
            || (!first_input && context.expected_native_session_id.is_none())
            || binding_context::observe_spawn_nonce_marker(logical)
                != binding_context::SpawnNonceMarker::Known(nonce.clone())
            || crate::services::herdr_launch::unplaced::launch_in_flight(nonce)
        {
            return Err(Refused("placed Pending launch context not ready".into()));
        }
        let log = binding_events::records_strict(channel.get())
            .map_err(|error| Refused(format!("start log unreadable: {error}")))?
            .map_err(|error| Refused(format!("start log unreadable: {error:?}")))?;
        if log.iter().any(|event| {
            event.tmux_session == *logical
                && event.provider == provider
                && event.execution_nonce.as_deref() == Some(nonce.as_str())
                && (first_input
                    || !matches!(event.new, binding_events::BindingTarget::Rejected { .. }))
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
    created: SystemTime,
    fence: &Arc<TerminationFence>,
    unsent: UnsentClose,
    current: impl Future<Output = Result<(), TerminationResult>>,
) -> Result<(), TerminationResult> {
    use TerminationResult::{Indeterminate, Refused};
    let (target, observed) = tokio::task::spawn_blocking(move || {
        let observed = target.observe(created);
        (target, observed)
    })
    .await
    .map_err(|error| Indeterminate(error.to_string()))?;
    let warrant = observed.map_err(Refused)?;
    current.await?;
    if !super::terminate_enabled() {
        return Err(TerminationResult::Disabled);
    }
    unsent.disarm();
    if let Some(warrant) = warrant {
        let held = fence.clone();
        let result = tokio::task::spawn_blocking(move || {
            terminate_herdr_once(OperatorTerminateWarrant::issue_placed(warrant, &held))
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
        ExplicitProof::Recorded,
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
