use super::*;

pub(super) async fn allows(
    shared: &SharedData,
    target: TurnViewTarget,
    current: Option<TurnViewState>,
    source: &'static str,
) -> bool {
    if target.kind != TurnViewTargetKind::IntakeUserMessage {
        return false;
    }
    let Some(mailbox) = shared.mailbox_peek(target.channel_id) else {
        return false;
    };
    let message = target.message_id;
    let queued = current == Some(TurnViewState::Pending)
        && mailbox.v2_has_queued_input(message.get()).await == Ok(true)
        || mailbox
            .snapshot()
            .await
            .intervention_queue
            .iter()
            .any(|item| item.message_id == message || item.source_message_ids.contains(&message));
    if queued {
        tracing::info!(
            channel_id = target.channel_id.get(),
            message = target.message_id.get(),
            target_kind = ?target.kind,
            source,
            current_state = ?current,
            "turn view queue marker repaired over stale view state because mailbox still owns the source message"
        );
    }
    queued
}
