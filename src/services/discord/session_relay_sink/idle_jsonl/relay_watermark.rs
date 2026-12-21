use crate::services::discord::SharedData;
use crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns;
use poise::serenity_prelude::ChannelId;

/// Decide what watermark a stale-output regression (current EOF lower than
/// `confirmed`) should land on, based on whether the wrapper instance is
/// the same one that advanced the watermark in the first place.
///
/// - Same wrapper (`.generation` mtime unchanged): mid-flight rotation
///   (`truncate_jsonl_head_safe` rename). The byte stream beyond the
///   surviving content is genuinely new, so we pin to `observed_output_end`
///   to avoid re-relaying surviving content (PR #1256 intent).
/// - Different wrapper (mtime changed, mtime missing, or first observation
///   with stored mtime == 0): cancel→respawn or any fresh spawn. The
///   current file is fully new content — reset to 0 so the watcher walks
///   it from the beginning (#1270 regression fix).
pub(in crate::services::discord) fn watermark_after_output_regression(
    stored_generation_mtime_ns: i64,
    current_generation_mtime_ns: i64,
    observed_output_end: u64,
) -> u64 {
    let same_wrapper = stored_generation_mtime_ns != 0
        && stored_generation_mtime_ns == current_generation_mtime_ns;
    if same_wrapper { observed_output_end } else { 0 }
}

/// Reset the shared relay watermark when the `.generation` mtime has CHANGED
/// since the watermark was committed (#3016 #3017 codex r6/r7). This is the
/// "different wrapper → reset to 0" case that
/// `reset_stale_relay_watermark_if_output_regressed` MISSES: that helper only
/// resets when the current EOF is LOWER than the stored watermark, but a
/// respawned same-named wrapper whose fresh JSONL has already grown PAST the
/// previous wrapper's watermark never trips the EOF-regression check. Both the
/// tmux watcher and the idle-JSONL relay call this before consulting the
/// committed offset for the no-inflight dedup, so a fresh wake/background result
/// whose consumed end is below the stale watermark is not wrongly suppressed.
///
/// Returns `true` when it reset the watermark. No-op (returns `false`) when the
/// wrapper identity is unchanged, the watermark is already 0, or either
/// `.generation` mtime is unavailable (0) — in which case the EOF-regression
/// path remains the authority.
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
            // An admitted frontier mutation currently owns this incarnation.
            // Yield this tick rather than spin on the async executor thread;
            // the next watcher tick will retry the still-observable regression.
            return false;
        }
        confirmed = observed;
    }

    false
}

/// #3358 round 2 — gate the committed relay frontier on same-generation identity
/// for the synthetic-inflight carry-forward. Returns `Some(committed)` ONLY when
/// the watermark provably belongs to the CURRENT wrapper instance: it is non-zero
/// AND its `confirmed_end_generation_mtime_ns` snapshot equals the live
/// `.generation` mtime (both non-zero) — the same wrapper-identity rule
/// `watermark_after_output_regression` / `reset_relay_watermark_on_generation_change`
/// use. On a generation mismatch (post-restart) or unprovable identity it returns
/// `None`, so a STALE frontier never clamps a freshly-reset synthetic forward (the
/// content-skip risk). Pure for unit testing.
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

/// #3358 round 2 — read the committed relay frontier for `channel_id`, gated on
/// same-generation identity (`committed_frontier_for_same_generation`). `Some`
/// only when the watermark belongs to the CURRENT wrapper for `tmux_session_name`,
/// else `None` (the synthetic carry-forward's sole input — see
/// `synthetic_start_offset_carry_forward`).
pub fn committed_frontier_for_current_generation(
    shared: &SharedData,
    channel_id: ChannelId,
    tmux_session_name: &str,
) -> Option<u64> {
    use std::sync::atomic::Ordering::Acquire;
    let coord = shared.tmux_relay_coord(channel_id);
    // #3358 r2 review P1 (TOCTOU): the (offset, generation) pair lives in two
    // atomics — a concurrent commit between the loads could pair an OLD offset
    // with the NEW wrapper's generation stamp and resurrect the stale clamp.
    // Double-read fence: the generation stamp must agree on both sides of the
    // offset load; a mid-transition mismatch returns None (no clamp — the
    // content-skip-safe direction, same tradeoff as the stale-generation path).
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
