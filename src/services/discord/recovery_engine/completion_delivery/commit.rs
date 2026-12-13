use super::*;
use crate::services::scheduled_messages::turn_completion::ScheduledTurnOutcome;
use crate::services::turn_orchestrator::captured_ready_delivery::CapturedReadyDeliveryWrite;
use tokio::sync::oneshot;

impl CapturedReadyDeliveryCommit {
    fn commit(mut self, current: Option<&Arc<CancelToken>>) -> Option<Self> {
        if let Some(generation) = self.quiet_restart_generation {
            self.state = super::super::restore_inflight::adopt_quiet_drain_restart(
                &self.state,
                generation,
                current,
            )?;
            return Some(self);
        }
        let notice = self.state.native_terminal_notice().is_some();
        if notice
            && (!self.delivery.body_withheld
                || crate::services::provider::cancel_requested(current.map(Arc::as_ref)))
        {
            return None;
        }
        if let Some(pending) = self.delivery.pending_anchor.take()
            && !matches!(
                pending.bind_after_actor_check(&self.shared, &mut self.state),
                inflight::GuardedSaveOutcome::Saved
            )
        {
            return None;
        }
        let delivered = self.delivery.outcome.delivered();
        let optional_notice = self.delivery.outcome == RecoveryRelayOutcome::NoticeOnly
            && self.state.tui_terminal_error.is_none();
        let withheld = self.delivery.body_withheld && (delivered || optional_notice);
        if withheld {
            let stamp = inflight::TerminalReceiptStamp {
                codex_quota_ack: self.delivery.codex_quota_ack,
                outcome: crate::db::turns::TerminalOutcome::Failed,
                confirmed_at: chrono::Utc::now(),
            };
            if notice {
                self.state.terminal_receipt = Some(stamp);
                if !self.state.failed_notice_ack() {
                    return None;
                }
                self.state
                    .scheduled
                    .set_outcome(Some(ScheduledTurnOutcome::ProviderError));
            } else {
                self.state.terminal_receipt.get_or_insert(stamp);
            }
        } else if delivered {
            self.state.terminal_delivery_committed = true;
            self.state.response_sent_offset = self.state.full_response.len();
            let outcome = crate::services::discord::scheduled_turn::recovery_delivered_outcome(
                &self.state,
                &self.state.full_response,
            );
            self.state.scheduled.set_outcome(outcome);
        } else {
            self.state.recovery_relay_attempts =
                self.state.recovery_relay_attempts.saturating_add(1);
        }
        (matches!(
            inflight::save_inflight_state_if_identity_unchanged(
                &mut self.state,
                "recovery_idle_captured_response",
            ),
            inflight::GuardedSaveOutcome::Saved
        ) && (withheld || (!notice && self.state.terminal_delivery_completed())))
        .then_some(self)
    }
}

struct CapturedDeliveryWrite {
    payload: CapturedReadyDeliveryCommit,
    reply: oneshot::Sender<Box<CapturedReadyDeliveryCommit>>,
}

impl CapturedReadyDeliveryWrite for CapturedDeliveryWrite {
    fn expected_actor(&self) -> Option<&Arc<CancelToken>> {
        self.payload.actor.as_ref()
    }

    fn commit(self: Box<Self>, current: Option<&Arc<CancelToken>>) {
        let Self { payload, reply } = *self;
        if let Some(committed) = payload.commit(current) {
            let _ = reply.send(Box::new(committed));
        }
    }
}

pub(in super::super) async fn commit_captured_ready_delivery(
    mailbox: &ChannelMailboxHandle,
    payload: CapturedReadyDeliveryCommit,
) -> Option<CapturedReadyDeliveryCommit> {
    let (reply, answer) = oneshot::channel();
    mailbox
        .enqueue_captured_ready_delivery(Box::new(CapturedDeliveryWrite { payload, reply }))
        .ok()?;
    answer.await.ok().map(|committed| *committed)
}
