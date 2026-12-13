use super::*;

pub(in crate::services::discord::turn_bridge) fn terminal_error_event(
    events: &[SessionTranscriptEvent],
) -> bool {
    events
        .iter()
        .rev()
        .find(|event| event.kind != SessionTranscriptEventKind::System)
        .is_some_and(|event| event.kind == SessionTranscriptEventKind::Error)
}

pub(super) async fn capture(_turn: (&ProviderKind, &InflightTurnState, &str)) {
    #[cfg(unix)]
    {
        let (provider, row, answer) = _turn;
        let mut captured = row.clone();
        captured.full_response = answer.to_owned();
        super::super::super::outbound::completed_turn_ledger::o_pending::capture(
            provider, &captured,
        )
        .await;
    }
}

pub(super) async fn terminal_body(
    channel: ChannelId,
    turn: (&ProviderKind, &InflightTurnState, &str),
    direct: bool,
    preserve: &mut bool,
) -> Result<bool, cutover::IdentityError> {
    let (provider, row, answer) = turn;
    let decision = bridge_o_body_peek_decision(channel, row, direct);
    if decision == Err(cutover::IdentityError::ChildDeliveryHeld)
        && *provider == ProviderKind::Claude
        && row.tmux_session_name.is_some()
        && !row.has_native_herdr_input()
        && row.routine_presentation.process_thread.is_none()
        && row.output_path.is_some()
        && !answer.trim().is_empty()
    {
        if cutover::claude_thread::accept_held_body(channel.get()).await {
            capture(turn).await;
            return Ok(true);
        }
        *preserve = true;
    }
    decision
}

pub(super) fn input_confirmed(
    provider: &ProviderKind,
    state: &InflightTurnState,
    answer: &str,
) -> bool {
    if *provider != ProviderKind::Claude
        || state.runtime_kind
            != Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui)
    {
        return true;
    }
    if state.has_native_herdr_input() {
        return true;
    }
    if answer.trim().is_empty() {
        return false;
    }
    if external_native_input_confirmed(state) {
        return true;
    }
    state
        .managed_submission_capability()
        .is_some_and(|attempt| attempt.matches_attempt(state) && attempt.exact_user_receipt())
}

pub(super) fn waiting(
    state: &InflightTurnState,
) -> Option<crate::services::claude_tui::input::PreparationHold> {
    if state.provider_kind() != Some(ProviderKind::Claude)
        || state.runtime_kind
            != Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui)
    {
        return None;
    }
    let attempt = state.managed_submission_capability()?;
    if !attempt.matches_attempt(state) {
        return None;
    }
    attempt
        .preparation_hold()
        .filter(|hold| state.tmux_session_name.as_deref() == Some(hold.target.as_str()))
}

fn external_native_input_confirmed(state: &InflightTurnState) -> bool {
    #[cfg(unix)]
    {
        use crate::services::discord::inflight::TurnSource;
        let (Some(session), Some(start), Some(source), Some(generation)) = (
            state.tmux_session_name.as_deref(),
            state.turn_start_offset,
            state.tui_terminal_source_file_identity,
            state.tui_terminal_generation_mtime_ns,
        ) else {
            return false;
        };
        if state.turn_source != TurnSource::ExternalInput
            || generation <= 0
            || crate::services::discord::outbound::delivery_record::current_generation_mtime_ns(
                session,
            ) != generation
        {
            return false;
        }
        let confirmed = crate::services::claude_tui::input::UserReceipt::from_native_range(
            session,
            &state.user_text,
            state.session_id.as_deref(),
            (start, state.last_offset),
            source,
        )
        .is_some_and(|mut receipt| receipt.confirmed());
        confirmed
            && crate::services::discord::outbound::delivery_record::current_generation_mtime_ns(
                session,
            ) == generation
    }
    #[cfg(not(unix))]
    {
        let _ = state;
        false
    }
}

/// The turn ran to its own end: no stop, failure, retry, requeue or unsent input keeps it open.
#[cfg(unix)]
pub(super) fn ran_to_end(
    ctx: &TerminalOutcomeDeliveryContext,
    state: &InflightTurnState,
    held: bool,
) -> bool {
    !(ctx.cancelled || ctx.transport_error || ctx.is_prompt_too_long || ctx.recovery_retry)
        && !ctx.transcript_terminal_error
        && !ctx.claude_tui_followup_pre_submit_requeue_candidate
        && !ctx.tui_error_classification.input_not_submitted()
        && !held
        && waiting(state).is_none()
}
