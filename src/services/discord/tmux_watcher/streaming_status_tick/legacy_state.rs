use super::*;

// A TUI execution keeps its body fence through source rotation and read denial.
pub(in crate::services::discord::tmux::tmux_watcher) fn tui_streaming_source(
    session: &str,
    path: &str,
    row: Option<&InflightTurnState>,
) -> bool {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};

    let kind = row
        .filter(|row| {
            row.tmux_session_name.as_deref() == Some(session)
                && row.output_path.as_deref() == Some(path)
        })
        .and_then(|row| row.runtime_kind)
        .or_else(|| {
            crate::services::tui_prompt_dedupe::peek_tmux_runtime_binding(session)
                .filter(|binding| {
                    binding.output_path == path || binding.relay_output_path() == path
                })
                .map(|binding| binding.runtime_kind)
        })
        .or_else(|| crate::services::tmux_common::resolve_tmux_runtime_kind_marker(session));
    matches!(kind, Some(ClaudeTui | CodexTui))
}

pub(super) fn streaming_source(
    ctx: &StreamingStatusTickContext<'_>,
    pin: Option<&crate::services::discord::inflight::InflightTurnIdentity>,
    suppress_tui_body: &mut bool,
) -> (bool, BodySource) {
    let state = crate::services::discord::inflight::load_inflight_state(
        ctx.watcher_provider,
        ctx.channel_id.get(),
    );
    let silent = state.as_ref().is_some_and(|state| state.silent_turn);
    let owner = state.as_ref().filter(|state| {
        pin.is_some_and(|pin| pin.matches_state(state))
            && state.tmux_session_name.as_deref() == Some(ctx.tmux_session_name.as_str())
    });
    *suppress_tui_body =
        *suppress_tui_body || tui_streaming_source(ctx.tmux_session_name, ctx.output_path, owner);
    (silent, watcher_body_source(owner, ctx.source_authority))
}

pub(super) fn inflight_missing_for_streaming(ctx: &StreamingStatusTickContext<'_>) -> bool {
    let watcher_provider = ctx.watcher_provider;
    let channel_id = ctx.channel_id;
    crate::services::discord::inflight::load_inflight_state(&watcher_provider, channel_id.get())
        .is_none()
}

pub(super) fn reacquire_streaming(
    ctx: &StreamingStatusTickContext<'_>,
    turn: &StreamingStatusTickTurn<'_>,
    panel: Option<serenity::MessageId>,
    placeholder: Option<serenity::MessageId>,
    logged: &mut bool,
) -> bool {
    let reacquired = reacquire_from_claude_transcript(
        ctx.shared,
        ctx.channel_id,
        ctx.tmux_session_name,
        ctx.output_path,
        ctx.source_authority,
        turn.data_start_offset..turn.current_offset,
        (panel, placeholder, turn.restored_injected_prompt_message_id),
    );
    if reacquired && !*logged {
        tracing::warn!(
            channel_id = %ctx.channel_id, tmux_session_name = %ctx.tmux_session_name,
            "watcher re-acquired inflight from a current Claude transcript during streaming"
        );
        *logged = true;
    }
    reacquired
}
