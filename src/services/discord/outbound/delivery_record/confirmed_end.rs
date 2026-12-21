use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;
use crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns;
use poise::serenity_prelude::ChannelId;

/// Monotonic-CAS advance of the channel's `confirmed_end_offset` watermark to
/// `committed_end_offset`, pairing the pre-CAS `.generation` mtime on a real
/// advance and recording the `tmux_confirmed_end_monotonic` invariant. #3041
/// P1-1 makes this `pub(in crate::services::discord)`. The watcher commits its
/// delivery lease and then calls this to advance the watermark INLINE
/// (synchronously) on a `Delivered` outcome — the lease commit + this inline
/// advance are the single thing that advances the watermark for the watcher
/// terminal path (§5.2). (The `TurnFinalizer` actor's `CommitDelivery`/
/// `ReleaseDelivery` handlers are DORMANT — retained for a later phase, NOT the
/// live watcher path after the R2 revert.) The monotonic CAS keeps the advance
/// idempotent: a second `Delivered` commit of an already-confirmed range
/// observes `cur >= committed_end_offset` and does not move (and does not
/// refresh the mtime), so no double-advance.
pub fn advance_watcher_confirmed_end(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    tmux_session_name: &str,
    committed_end_offset: u64,
    context: &'static str,
) {
    let generation_mtime_ns = read_generation_file_mtime_ns(tmux_session_name);
    let _ = advance_watcher_confirmed_end_inner(
        WatcherDeliveryTarget {
            shared,
            provider,
            channel_id,
            tmux_session_name,
        },
        committed_end_offset,
        (generation_mtime_ns != 0).then_some(generation_mtime_ns),
        context,
    );
}

/// Advance a delivery range only for the immutable source generation captured
/// with its bytes. Callers hold the relay-frontier mutation guard, so reset
/// incarnation is stable while this validates and advances.
pub(in crate::services::discord) fn advance_watcher_confirmed_end_for_generation(
    target: WatcherDeliveryTarget<'_>,
    committed_end_offset: u64,
    source_generation_mtime_ns: i64,
    context: &'static str,
) -> bool {
    if source_generation_mtime_ns == 0
        || read_generation_file_mtime_ns(target.tmux_session_name) != source_generation_mtime_ns
    {
        return false;
    }
    advance_watcher_confirmed_end_inner(
        target,
        committed_end_offset,
        Some(source_generation_mtime_ns),
        context,
    )
}

/// The `(shared state, provider, channel, tmux session)` tuple every watcher
/// delivery advance is scoped to. Bundled so the guarded funnel's helpers stay
/// within the argument-count ratchet instead of carrying an `allow`.
#[derive(Clone, Copy)]
pub struct WatcherDeliveryTarget<'a> {
    pub shared: &'a SharedData,
    pub provider: &'a ProviderKind,
    pub channel_id: ChannelId,
    pub tmux_session_name: &'a str,
}

fn advance_watcher_confirmed_end_inner(
    target: WatcherDeliveryTarget<'_>,
    committed_end_offset: u64,
    mtime_at_attempt: Option<i64>,
    context: &'static str,
) -> bool {
    let WatcherDeliveryTarget {
        shared,
        provider,
        channel_id,
        tmux_session_name,
    } = target;
    let relay_coord = shared.tmux_relay_coord(channel_id);
    let confirmed_end =
        relay_coord.advance_untyped_frontier(committed_end_offset, mtime_at_attempt);
    let confirmed_reached_current = confirmed_end >= committed_end_offset;
    record_watcher_invariant(
        confirmed_reached_current,
        Some(provider),
        channel_id,
        "tmux_confirmed_end_monotonic",
        context,
        "watcher confirmed_end_offset must reach the committed tmux output end",
        serde_json::json!({
            "current_offset": committed_end_offset,
            "confirmed_end": confirmed_end,
            "tmux_session_name": tmux_session_name,
        }),
    );
    debug_assert!(
        confirmed_reached_current,
        "watcher confirmed_end_offset must reach committed output end"
    );
    confirmed_reached_current
}

pub(in crate::services::discord) fn record_watcher_invariant(
    condition: bool,
    provider: Option<&ProviderKind>,
    channel_id: ChannelId,
    invariant: &'static str,
    code_location: &'static str,
    message: &'static str,
    details: serde_json::Value,
) -> bool {
    crate::services::observability::record_invariant_check(
        condition,
        crate::services::observability::InvariantViolation {
            provider: provider.map(ProviderKind::as_str),
            channel_id: Some(channel_id.get()),
            dispatch_id: None,
            session_key: None,
            turn_id: None,
            invariant,
            code_location,
            message,
            details,
        },
    )
}

#[cfg(all(test, unix))]
mod relay_state_contract_refs {
    #[test]
    fn contract_symbols_exist() {
        let _ = super::advance_watcher_confirmed_end;
    }
}
