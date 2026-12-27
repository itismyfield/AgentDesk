use super::{TurnViewState, TurnViewTarget, TurnViewTargetKind};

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
