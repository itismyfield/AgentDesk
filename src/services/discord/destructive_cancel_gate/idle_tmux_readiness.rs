//! Whether a tmux session is ready for input, judged by its inflight row or its pane.

use std::path::Path;

use crate::services::discord;
use crate::services::discord::inflight::{InflightTurnState, load_inflight_state};
use crate::services::provider::ProviderKind;

pub fn idle_tmux_repair_ready_for_input(
    provider: &ProviderKind,
    channel_id: u64,
    tmux_session: &str,
) -> bool {
    idle_tmux_repair_ready_for_input_with_pane_probe(
        provider,
        channel_id,
        tmux_session,
        idle_tmux_repair_pane_ready_for_input,
    )
}

pub fn idle_tmux_repair_state_ready_for_input(
    provider: &ProviderKind,
    channel_id: u64,
    tmux_session: &str,
    state: &InflightTurnState,
) -> bool {
    idle_tmux_repair_snapshot_ready_for_input(
        provider,
        channel_id,
        tmux_session,
        state,
        idle_tmux_repair_pane_ready_for_input,
    )
}

pub fn idle_tmux_repair_pane_ready_for_input(tmux_session: &str, provider: &ProviderKind) -> bool {
    // Used only for providers without structured turn-state evidence.
    crate::services::platform::tmux::capture_pane(tmux_session, -80)
        .map(|pane| {
            crate::services::provider::tmux_capture_indicates_ready_for_input(&pane, provider)
        })
        .unwrap_or(false)
}

pub fn idle_tmux_repair_ready_for_input_with_pane_probe(
    provider: &ProviderKind,
    channel_id: u64,
    tmux_session: &str,
    pane_ready_for_input: impl Fn(&str, &ProviderKind) -> bool,
) -> bool {
    let Some(state) = load_inflight_state(provider, channel_id) else {
        // A Claude pane cannot establish readiness without a turn to match.
        if matches!(provider, ProviderKind::Claude) {
            return false;
        }
        return pane_ready_for_input(tmux_session, provider);
    };
    idle_tmux_repair_snapshot_ready_for_input(
        provider,
        channel_id,
        tmux_session,
        &state,
        pane_ready_for_input,
    )
}

pub fn idle_tmux_repair_snapshot_ready_for_input(
    provider: &ProviderKind,
    _channel_id: u64,
    tmux_session: &str,
    state: &InflightTurnState,
    pane_ready_for_input: impl Fn(&str, &ProviderKind) -> bool,
) -> bool {
    let Some(output_path) = state
        .output_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    else {
        if crate::services::tui_turn_state::provider_runtime_has_structured_jsonl_turn_state(
            provider,
            state.runtime_kind,
        ) {
            return false;
        }
        return pane_ready_for_input(tmux_session, provider);
    };
    let output_path = Path::new(output_path);
    let Some(structured_ready) = crate::services::tui_turn_state::jsonl_ready_for_input(
        provider,
        state.runtime_kind,
        output_path,
        Some(state.last_offset),
    ) else {
        return pane_ready_for_input(tmux_session, provider);
    };

    match structured_ready {
        crate::services::tui_turn_state::TuiReadyState::Ready => true,
        crate::services::tui_turn_state::TuiReadyState::Busy
        | crate::services::tui_turn_state::TuiReadyState::Unknown => false,
    }
}

pub(in crate::services::discord) fn idle_tmux_repair_has_unrelayed_tail_answer(
    state: &InflightTurnState,
) -> bool {
    let Some(output_path) = state
        .output_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    else {
        return false;
    };

    if discord::recovery::success_result_end_offset_after_offset(output_path, state.last_offset)
        .is_none()
    {
        return false;
    }
    let tail = discord::recovery::extract_response_from_output_pub(output_path, state.last_offset);
    !tail.trim().is_empty()
}
