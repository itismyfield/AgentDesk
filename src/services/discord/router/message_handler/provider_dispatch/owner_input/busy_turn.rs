use super::*;

/// Uses the running turn's writer only when the selected session belongs to this channel. A
/// restart's greeting and a fresh routine open their own session, so they never join a running one.
pub(super) async fn can_join(
    mailbox: &ChannelMailboxHandle,
    (provider, channel): (&ProviderKind, u64),
    shared: Option<&Shared>,
    context: Option<&Value>,
) -> Result<bool, crate::services::turn_orchestrator::MailboxUnreachable> {
    use crate::services::discord::inflight::{TurnSource, load_inflight_state_read_only};
    use crate::services::discord::recovery_engine::herdr_row_end::owner::holds_rest;
    if let Some(context) = context
        && opens_own_session(context)
    {
        return Ok(false);
    }
    if let (Some(shared), Some(context)) = (shared, context)
        && super::super::super::headless_turn::owner_channel_start_key(
            shared,
            ChannelId::new(channel),
            context,
        )
        .await
        .is_none()
    {
        return Ok(false);
    }
    if mailbox.has_active_turn().await? {
        return Ok(true);
    }
    Ok(
        load_inflight_state_read_only(provider, channel).is_some_and(|row| {
            row.turn_source != TurnSource::Managed && row.tmux_session_name.is_some()
        }) && !holds_rest(provider, channel),
    )
}

/// A restart's greeting or a fresh routine: an input whose turn is a new session of its own.
pub(super) fn opens_own_session(context: &Value) -> bool {
    InputOrigin::from_context(Some(context)) == InputOrigin::RestartSeed
        || super::super::super::headless_turn::owner_start_fresh(context)
}

pub(super) fn build<'a>(
    pool: Option<&'a sqlx::PgPool>,
    runtime: Option<&'a Shared>,
    provider: &'a ProviderKind,
    payload: &'a str,
    session: &'a str,
    host: &'a TurnHost,
    channel: u64,
) -> StreamingTurn<'a> {
    StreamingTurn {
        pool,
        registration_origin: None,
        agy_foreground: None,
        shared: runtime,
        provider,
        prompt: payload,
        session_id: None,
        working_dir: "",
        system_prompt: None,
        allowed_tools: &[],
        cancel: std::sync::Arc::new(CancelToken::new()),
        codex_observation: None,
        tmux_session_name: Some(session),
        teardown: None,
        host,
        channel_id: channel,
        model: None,
        native_fast_mode: None,
        effort: None,
        codex_goals: None,
        compact_percent: None,
        compact_lower_bound_tokens: 0,
        compact_token_limit: None,
        dispatch_type: None,
        force_fresh: false,
        submission: None,
    }
}
