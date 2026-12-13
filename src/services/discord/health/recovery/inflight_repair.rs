use super::*;

/// #3925: finalize the inflight turn-state for a turn whose completed answer was
/// just delivered out-of-band by [`maybe_recover_completed_stale_leak`]. Mirrors
/// the identity-guarded clear the normal turn-completion path uses
/// (`turn_finalizer::do_finalize` step A / the startup recovery branches): a real
/// `user_msg_id` clears via `clear_inflight_state_if_matches` (a newer turn's row
/// yields `UserMsgMismatch` and is preserved); a zero-id-owned recovery /
/// TUI-direct turn clears its own zero-id row via the zero-owned guard.
pub(super) fn clear_recovered_leak_inflight(
    provider: &ProviderKind,
    channel_id: ChannelId,
    state: &discord::inflight::InflightTurnState,
) -> discord::inflight::GuardedClearOutcome {
    let Some(root) = discord::inflight::inflight_runtime_root() else {
        return discord::inflight::GuardedClearOutcome::Missing;
    };
    clear_recovered_leak_inflight_in_root(&root, provider, channel_id, state)
}

/// Root-explicit variant of [`clear_recovered_leak_inflight`] for hermetic unit
/// tests (mirrors inflight.rs's own `_in_root` test convention).
pub(super) fn clear_recovered_leak_inflight_in_root(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: ChannelId,
    state: &discord::inflight::InflightTurnState,
) -> discord::inflight::GuardedClearOutcome {
    if state.user_msg_id != 0 {
        discord::inflight::clear_inflight_state_if_matches_in_root(
            root,
            provider,
            channel_id.get(),
            state.user_msg_id,
        )
    } else {
        discord::inflight::clear_inflight_state_if_matches_zero_owned_in_root(
            root,
            provider,
            channel_id.get(),
        )
    }
}
