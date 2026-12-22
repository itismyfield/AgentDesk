use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;
use crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns;
use poise::serenity_prelude::ChannelId;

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
