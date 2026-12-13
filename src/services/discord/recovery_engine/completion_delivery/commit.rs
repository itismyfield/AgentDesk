use super::*;
use crate::services::agent_protocol::NativeTerminalKind;
use crate::services::turn_orchestrator::captured_ready_delivery::CapturedReadyDeliveryWrite;
use tokio::sync::oneshot;

impl CapturedReadyDeliveryCommit {
    fn commit(mut self, current: Option<&Arc<CancelToken>>) -> Option<Self> {
        if let Some(generation) = self.quiet_restart_generation {
            self.state = adopt_quiet_drain_restart(&self.state, generation, current)?;
            return Some(self);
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
                outcome: crate::db::turns::TerminalOutcome::Failed,
                confirmed_at: chrono::Utc::now(),
            };
            self.state.terminal_receipt.get_or_insert(stamp);
        } else if delivered {
            self.state.terminal_delivery_committed = true;
            self.state.response_sent_offset = self.state.full_response.len();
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
        ) && (withheld || self.state.terminal_delivery_completed()))
        .then_some(self)
    }
}

fn adopt_quiet_drain_restart(
    expected: &inflight::InflightTurnState,
    generation: u64,
    actor: Option<&Arc<CancelToken>>,
) -> Option<inflight::InflightTurnState> {
    let provider = expected.provider_kind()?;
    let mut locked = inflight::lock_inflight_episode(
        &provider,
        expected.channel_id,
        &inflight::InflightEpisodePin::from_state(expected),
    )
    .ok()?;
    let current = locked.state();
    let marker_generation = current.restart_generation?;
    if actor.is_some()
        || current.save_generation != expected.save_generation
        || current.restart_mode != Some(crate::domain::lifecycle::InflightRestartMode::DrainRestart)
        || current.restart_mode != expected.restart_mode
        || current.restart_generation != expected.restart_generation
        || marker_generation == 0
        || marker_generation >= generation
        || current.born_generation == 0
        || current.born_generation >= generation
        || current.user_msg_id == 0
        || current.request_owner_user_id == 0
        || current.rebind_origin
        || current.runtime_kind_unknown_on_disk
        || current.version > inflight::inflight_state_version()
        || current.terminal_receipt.is_some()
        || current.tui_terminal_kind == Some(NativeTerminalKind::Aborted)
        || !current.routine_presentation.quiet(&current.full_response)
    {
        return None;
    }
    let mut adopted = current.clone();
    adopted.replay_receipt_id = expected.replay_receipt_id;
    adopted
        .replay_hold_reasons
        .clone_from(&expected.replay_hold_reasons);
    adopted.clear_restart_mode();
    matches!(
        locked.persist_verified_under_guard(&adopted, "routine_quiet_drain_adoption"),
        inflight::GuardedSaveOutcome::Saved
    )
    .then(|| locked.state().clone())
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
