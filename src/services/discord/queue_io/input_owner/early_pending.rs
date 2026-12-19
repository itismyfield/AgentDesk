use std::{collections::HashSet, future::Future, sync::Arc};

use poise::serenity_prelude::{ChannelId, MessageId};

use crate::services::discord::turn_view_reconciler::{
    TurnViewIdentity, TurnViewOwner, TurnViewState, TurnViewTarget,
};
use crate::services::discord::{Intervention, SharedData};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};

pub(super) fn eligible(input: &Intervention) -> bool {
    crate::services::discord::reaction_lifecycle::is_real_discord_message_id(input.message_id)
}

pub(super) async fn note(
    shared: &SharedData,
    channel: ChannelId,
    message: MessageId,
    generation: u64,
    idle_head: bool,
) {
    let target = TurnViewTarget::intake_user_message(channel, message);
    if !idle_head {
        let owner = TurnViewOwner::for_message(channel, message, generation);
        Box::pin(shared.turn_view_reconciler.note_queue_marker_added(
            shared,
            target,
            owner,
            TurnViewIdentity::IntakeShared,
            '📬',
            "owner_queued",
        ))
        .await;
        return;
    }
    let noted = Box::pin(shared.turn_view_reconciler.note_accept_pending(
        shared,
        target,
        "owner_accept_pending",
    ))
    .await;
    if noted {
        // The exit could have happened while the reaction request was in flight.
        clear_left(shared, channel, [message], "owner_accept_pending_left").await;
    }
}

/// Settles the head on every handoff return, including early returns before provider dispatch.
pub async fn after_handoff<E>(
    runtime: Option<Arc<SharedData>>,
    channel: u64,
    message: u64,
    handoff: impl Future<Output = Result<(), E>>,
) -> Result<(), E> {
    let result = handoff.await;
    if let Some(shared) = runtime.as_deref()
        && channel != 0
        && message != 0
    {
        let channel = ChannelId::new(channel);
        let mailbox = shared.mailbox(channel);
        let target = TurnViewTarget::intake_user_message(channel, MessageId::new(message));
        Box::pin(shared.turn_view_reconciler.settle_accept_pending(
            shared,
            target,
            || async {
                match owner_holds(&mailbox, message).await {
                    Ok(true) => Some(TurnViewState::Queued),
                    Ok(false) => Some(TurnViewState::None),
                    Err(_) => None,
                }
            },
            "owner_handoff_accept_pending_settle",
        ))
        .await;
    }
    result
}

pub(crate) async fn clear_left(
    shared: &SharedData,
    channel: ChannelId,
    ids: impl IntoIterator<Item = MessageId>,
    source: &'static str,
) {
    for message in ids {
        let target = TurnViewTarget::intake_user_message(channel, message);
        Box::pin(shared.turn_view_reconciler.settle_accept_pending(
            shared,
            target,
            || async {
                let left = match shared.mailbox_peek(channel) {
                    Some(mailbox) => {
                        matches!(owner_holds(&mailbox, message.get()).await, Ok(false))
                    }
                    None => true,
                };
                left.then_some(TurnViewState::None)
            },
            source,
        ))
        .await;
    }
}

pub async fn sweep_boot(shared: &SharedData, channel: ChannelId) {
    let ids = shared
        .turn_view_reconciler
        .persisted_accept_pending(shared, Some(channel))
        .into_iter()
        .map(|target| target.message_id);
    clear_left(shared, channel, ids, "boot_accept_pending_sweep").await;
}

/// A committed queue exit can leave only the persisted early reaction to recover.
pub async fn sweep_boot_outside_recovery(shared: &SharedData, recovering: &HashSet<ChannelId>) {
    for target in shared
        .turn_view_reconciler
        .persisted_accept_pending(shared, None)
    {
        let channel = target.channel_id;
        if recovering.contains(&channel) {
            continue;
        }
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            shared,
            &shared.provider,
            channel,
        );
        if shared
            .mailbox(channel)
            .v2_adopt_kept_file(&persistence, channel)
            .await
            == Ok(true)
        {
            clear_left(
                shared,
                channel,
                [target.message_id],
                "boot_accept_pending_sweep",
            )
            .await;
        }
    }
}

async fn owner_holds(handle: &ChannelMailboxHandle, message: u64) -> Result<bool, String> {
    handle
        .v2_request(move |slot| {
            let holds = |item: &PendingQueueItem| {
                item.message_id == message || item.source_message_ids.contains(&message)
            };
            Ok(slot.as_ref().is_some_and(|owner| {
                owner.snapshot.items.iter().any(holds)
                    || owner
                        .snapshot
                        .head_injection
                        .as_ref()
                        .is_some_and(|head| head.members().any(holds))
            }))
        })
        .await
}
