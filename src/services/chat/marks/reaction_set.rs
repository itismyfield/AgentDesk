use super::{TurnViewState, TurnViewTarget, TurnViewTargetKind};
use crate::domain::ids::{ChannelId, MessageId};

pub(super) fn intake_marker(target: TurnViewTarget, state: TurnViewState) -> Option<char> {
    if target.kind == TurnViewTargetKind::IntakeUserMessage
        && (state == TurnViewState::Pending || state.is_queue_marker())
    {
        for_state(state).first().copied()
    } else {
        None
    }
}

pub(super) const fn for_state(state: TurnViewState) -> &'static [char] {
    match state {
        TurnViewState::Queued | TurnViewState::QueuedMerged => &['📬'],
        TurnViewState::QueuedReconcile => &['🔄'],
        TurnViewState::Pending => &['⏳'],
        TurnViewState::Joined => &['➕'],
        TurnViewState::Completed => &['✅'],
        TurnViewState::Failed => &['⚠'],
        TurnViewState::Stopped => &['🛑'],
        TurnViewState::None => &[],
    }
}

pub async fn apply_remote_mailbox_mark(
    http: &poise::serenity_prelude::Http,
    channel: ChannelId,
    message: MessageId,
    state: TurnViewState,
) -> bool {
    use crate::services::chat::reaction_lifecycle::{
        ReactionRequest, try_reaction_raw_once_on_channel_detailed,
    };
    let states = [
        TurnViewState::Queued,
        TurnViewState::Pending,
        TurnViewState::Completed,
        TurnViewState::Failed,
    ];
    if !states.contains(&state) {
        return false;
    }
    let at = (channel, channel, message);
    let apply = |emoji, add| {
        try_reaction_raw_once_on_channel_detailed(
            http,
            at,
            ReactionRequest {
                emoji,
                add,
                source: "remote_mailbox",
                observe: true,
            },
        )
    };
    let Some(emoji) = for_state(state).first().copied() else {
        return false;
    };
    if apply(emoji, true).await.is_err() {
        return false;
    }
    let mut complete = true;
    for old in states
        .into_iter()
        .filter(|by| *by != state)
        .flat_map(for_state)
    {
        complete &= apply(*old, false).await.is_ok();
    }
    complete
}
