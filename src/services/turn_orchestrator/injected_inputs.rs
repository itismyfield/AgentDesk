use super::*;
use crate::services::discord::inject_disposition as disposition;

pub(crate) enum InjectionMsg {
    Head(super::queued_head::HeadMsg),
    /// A held boot restore's settle probe; see `dispatch_reservation/held_settle.rs`.
    Held(super::dispatch_reservation::held_settle::HeldSettleMsg),
}

impl InjectionMsg {
    pub(super) fn refuse(self, error: String) -> &'static str {
        match self {
            Self::Head(msg) => {
                msg.refuse(error);
                "QueuedHead"
            }
            Self::Held(msg) => {
                msg.refuse(error);
                "HeldSettle"
            }
        }
    }
}

pub(super) fn step(state: &mut ChannelMailboxState, channel_id: ChannelId, msg: InjectionMsg) {
    match msg {
        InjectionMsg::Head(msg) => super::queued_head::step(state, channel_id, msg),
        InjectionMsg::Held(msg) => msg.step(state, channel_id),
    }
}

pub(super) fn head_withheld(state: &ChannelMailboxState) -> TakeNextSoftResult {
    let queue = &state.intervention_queue;
    TakeNextSoftResult {
        selection_stale: false,
        intervention: None,
        dispatch_lease: None,
        has_more: queue.iter().any(|item| item.mode == InterventionMode::Soft),
        queue_len_after: queue.len(),
        queue_exit_events: Vec::new(),
        persistence_error: None,
    }
}

/// The provider this actor last persisted for; `None` on an actor that has not persisted yet.
pub(super) fn actor_provider(state: &ChannelMailboxState) -> Option<&ProviderKind> {
    state
        .last_persistence
        .as_ref()
        .map(|persistence| &persistence.provider)
}

pub(super) fn owns(provider: Option<&ProviderKind>, message: MessageId) -> bool {
    disposition::terminal(provider, message, std::time::Instant::now()).is_some()
}

pub(super) fn enqueue_refusal(
    state: &ChannelMailboxState,
    intervention: &Intervention,
) -> Option<EnqueueRefusalReason> {
    let sources = &intervention.source_message_ids;
    let provider = actor_provider(state);
    if sources.is_empty() || !sources.iter().all(|source| owns(provider, *source)) {
        return None;
    }
    tracing::info!(
        message_id = intervention.message_id.get(),
        label = "injected_terminal",
        "injected input refused"
    );
    Some(EnqueueRefusalReason::AlreadyActiveTurn)
}

#[cfg(test)]
#[path = "injected_inputs_tests.rs"]
mod tests;
