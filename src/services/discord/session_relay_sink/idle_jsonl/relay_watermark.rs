use crate::services::discord::SharedData;
use crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns;
use poise::serenity_prelude::ChannelId;

pub(in crate::services::discord) fn watermark_after_output_regression(
    stored_generation_mtime_ns: i64,
    current_generation_mtime_ns: i64,
    observed_output_end: u64,
) -> u64 {
    let same_wrapper = stored_generation_mtime_ns != 0
        && stored_generation_mtime_ns == current_generation_mtime_ns;
    if same_wrapper { observed_output_end } else { 0 }
}

pub fn reset_relay_watermark_on_generation_change(
    shared: &SharedData,
    channel_id: ChannelId,
    tmux_session_name: &str,
    context: &str,
) -> bool {
    let relay_coord = shared.tmux_relay_coord(channel_id);
    let stored_gen_mtime_ns = relay_coord
        .confirmed_end_generation_mtime_ns
        .load(std::sync::atomic::Ordering::Acquire);
    let current_gen_mtime_ns = read_generation_file_mtime_ns(tmux_session_name);
    let different_wrapper = stored_gen_mtime_ns != 0
        && current_gen_mtime_ns != 0
        && stored_gen_mtime_ns != current_gen_mtime_ns;
    if !different_wrapper {
        return false;
    }
    let watermark = relay_coord
        .confirmed_end_offset
        .load(std::sync::atomic::Ordering::Acquire);
    if watermark == 0 {
        return false;
    }
    if relay_coord.reset_confirmed_frontier_with_generation(
        watermark,
        0,
        Some(current_gen_mtime_ns),
    ) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!(
            "  [{ts}] 👁 Reset relay watermark on wrapper generation change for {} (channel {}, context={}, stale_watermark={}, stored_gen_mtime={}, current_gen_mtime={})",
            tmux_session_name,
            channel_id.get(),
            context,
            watermark,
            stored_gen_mtime_ns,
            current_gen_mtime_ns
        );
        return true;
    }
    false
}

pub fn reset_stale_relay_watermark_if_output_regressed(
    shared: &SharedData,
    channel_id: ChannelId,
    tmux_session_name: &str,
    observed_output_end: u64,
    context: &str,
) -> bool {
    let relay_coord = shared.tmux_relay_coord(channel_id);
    let mut confirmed = relay_coord
        .confirmed_end_offset
        .load(std::sync::atomic::Ordering::Acquire);

    while confirmed != 0 && observed_output_end < confirmed {
        let stored_gen_mtime_ns = relay_coord
            .confirmed_end_generation_mtime_ns
            .load(std::sync::atomic::Ordering::Acquire);
        let current_gen_mtime_ns = read_generation_file_mtime_ns(tmux_session_name);
        let new_watermark = watermark_after_output_regression(
            stored_gen_mtime_ns,
            current_gen_mtime_ns,
            observed_output_end,
        );

        if relay_coord.reset_confirmed_frontier_with_generation(
            confirmed,
            new_watermark,
            Some(current_gen_mtime_ns),
        ) {
            relay_coord
                .last_relay_ts_ms
                .store(0, std::sync::atomic::Ordering::Release);
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] 👁 Reset stale tmux relay watermark for {} (channel {}, context={}, observed_output_end={}, stale_confirmed_end={}, new_watermark={}, generation_mtime_changed={})",
                tmux_session_name,
                channel_id.get(),
                context,
                observed_output_end,
                confirmed,
                new_watermark,
                stored_gen_mtime_ns != current_gen_mtime_ns
            );
            return true;
        }
        let observed = relay_coord
            .confirmed_end_offset
            .load(std::sync::atomic::Ordering::Acquire);
        if observed == confirmed {
            return false;
        }
        confirmed = observed;
    }

    false
}

pub(in crate::services::discord) fn committed_frontier_for_same_generation(
    committed_offset: u64,
    stored_generation_mtime_ns: i64,
    current_generation_mtime_ns: i64,
) -> Option<u64> {
    let same_wrapper = committed_offset != 0
        && stored_generation_mtime_ns != 0
        && current_generation_mtime_ns != 0
        && stored_generation_mtime_ns == current_generation_mtime_ns;
    same_wrapper.then_some(committed_offset)
}

pub fn committed_frontier_for_current_generation(
    shared: &SharedData,
    channel_id: ChannelId,
    tmux_session_name: &str,
) -> Option<u64> {
    use std::sync::atomic::Ordering::Acquire;
    let coord = shared.tmux_relay_coord(channel_id);
    let generation_before = coord.confirmed_end_generation_mtime_ns.load(Acquire);
    let committed_offset = coord.confirmed_end_offset.load(Acquire);
    let generation_after = coord.confirmed_end_generation_mtime_ns.load(Acquire);
    if generation_before != generation_after {
        return None;
    }
    committed_frontier_for_same_generation(
        committed_offset,
        generation_after,
        read_generation_file_mtime_ns(tmux_session_name),
    )
}
