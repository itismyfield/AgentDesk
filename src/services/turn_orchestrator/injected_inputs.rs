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

/// `TakeNextSoft`'s answer while a head is withheld: none leaves the queue.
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

/// Whether the mailbox already holds `message`: queued, handed out to a live dispatch, or in the
/// turn. A dispatch whose lease was dropped no longer holds it.
fn mailbox_holds(state: &ChannelMailboxState, message: MessageId) -> bool {
    let queued = (state.intervention_queue.iter())
        .any(|item| item.message_id == message || item.source_message_ids.contains(&message));
    let dispatching =
        state.pending_user_dispatch == Some(message) && !pending_dispatch_lease_is_orphaned(state);
    queued
        || dispatching
        || state.active_user_message_id == Some(message)
        || state.active_absorbed_source_ids.contains(&message)
}

/// The provider this actor last persisted for; `None` on an actor that has not persisted yet.
pub(super) fn actor_provider(state: &ChannelMailboxState) -> Option<&ProviderKind> {
    state
        .last_persistence
        .as_ref()
        .map(|persistence| &persistence.provider)
}

/// Whether an injection owns `message` under `provider` (`None`: any provider), live or ended; a
/// claim of it yields. Another channel's injection does not own a message this mailbox holds.
pub(super) fn owns(
    state: &ChannelMailboxState,
    provider: Option<&ProviderKind>,
    message: MessageId,
) -> bool {
    let now = std::time::Instant::now();
    let elsewhere =
        || disposition::in_progress(provider, message, now) && !mailbox_holds(state, message);
    disposition::terminal(provider, message, now).is_some() || elsewhere()
}

/// Refuses an enqueue of injected input: every source ended in a pane, or one is mid-injection.
pub(super) fn enqueue_refusal(
    state: &ChannelMailboxState,
    intervention: &Intervention,
) -> Option<EnqueueRefusalReason> {
    let sources = &intervention.source_message_ids;
    let now = std::time::Instant::now();
    let provider = actor_provider(state);
    let ended = |source: &MessageId| disposition::terminal(provider, *source, now).is_some();
    let (reason, label) = if !sources.is_empty() && sources.iter().all(ended) {
        (EnqueueRefusalReason::AlreadyActiveTurn, "injected_terminal")
    } else if sources
        .iter()
        .any(|source| disposition::in_progress(provider, *source, now))
    {
        (
            EnqueueRefusalReason::ClaimedSinceObservation,
            "injection_in_progress",
        )
    } else {
        return None;
    };
    tracing::info!(
        message_id = intervention.message_id.get(),
        label,
        "injected input refused"
    );
    Some(reason)
}

#[cfg(test)]
#[path = "injected_inputs_tests.rs"]
mod tests;
