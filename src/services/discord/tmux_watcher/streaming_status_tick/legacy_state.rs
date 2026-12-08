use super::*;

pub(super) fn confirmed_tui_source(ctx: &StreamingStatusTickContext<'_>) -> bool {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::cluster::stream_relay::SourceFileIdentity;
    use crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session;

    let read_file = ctx.source_authority.source_file;
    ctx.streaming_source_matches
        && read_file != SourceFileIdentity::Unavailable
        && runtime_binding_for_tmux_session(ctx.tmux_session_name).is_some_and(|binding| {
            matches!(binding.runtime_kind, ClaudeTui | CodexTui)
                && (binding.output_path == *ctx.output_path
                    || binding.relay_output_path() == ctx.output_path.as_str())
                && std::fs::File::open(ctx.output_path)
                    .is_ok_and(|file| SourceFileIdentity::from_open_file(&file) == read_file)
        })
}

pub(super) fn streaming_source(
    ctx: &StreamingStatusTickContext<'_>,
    pin: Option<&crate::services::discord::inflight::InflightTurnIdentity>,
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
