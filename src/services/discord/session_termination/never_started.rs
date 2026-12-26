use std::sync::Arc;

use sqlx::PgPool;

use super::{
    ChannelId, ExplicitProof, OperatorTerminate, SharedData, TerminationResult, terminate_scoped,
};
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedState};
use crate::services::discord::queue_io::input_owner::drive::Front;
use crate::services::session_host::{self, HostedGateRefusal, TerminationFence};
use crate::services::turn_orchestrator::RetryWaitCause;

pub struct NeverStartedTerminate {
    pub session_key: String,
    pub execution_nonce: String,
    pub session_id: String,
    pub front: Front,
    pub claim_number: u64,
}

impl NeverStartedTerminate {
    pub(super) fn admits(&self, record: &HostedExecution) -> bool {
        record.owner.provider == "claude"
            && record.state == HostedState::Pending
            && record.location.is_some()
    }

    pub(super) async fn qualify(
        &self,
        shared: &Arc<SharedData>,
        channel: ChannelId,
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
                    && !matches!(cause, RetryWaitCause::PendingUnproven { .. })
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

    pub(super) async fn fence(
        &self,
        shared: &Arc<SharedData>,
        channel: ChannelId,
        record: &HostedExecution,
        shut: impl FnOnce() -> Result<TerminationFence, HostedGateRefusal> + Send,
    ) -> Result<TerminationFence, TerminationResult> {
        use TerminationResult::Refused;
        self.qualify(shared, channel).await?;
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
