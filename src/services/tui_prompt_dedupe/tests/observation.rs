use super::*;

pub fn observe_prompt_by_provider_session(
    provider: &str,
    provider_session_id: &str,
    prompt: &str,
) -> PromptObservation {
    let observed_at = Utc::now();
    let tmux_session_name = resolve_tmux_session_name(provider, provider_session_id)
        .unwrap_or_else(|| provider_session_id.trim().to_string());
    observe_prompt_by_tmux_with_entry_id_at(provider, &tmux_session_name, prompt, None, observed_at)
}

pub fn observe_prompt_by_tmux(
    provider: &str,
    tmux_session_name: &str,
    prompt: &str,
) -> PromptObservation {
    observe_prompt_by_tmux_with_entry_id_at(provider, tmux_session_name, prompt, None, Utc::now())
}

pub fn observe_prompt_by_tmux_with_entry_id_at(
    provider: &str,
    tmux_session_name: &str,
    prompt: &str,
    entry_id: Option<&str>,
    observed_at: DateTime<Utc>,
) -> PromptObservation {
    observe_prompt_candidates_by_tmux_inner(
        provider,
        tmux_session_name,
        &[prompt.to_string()],
        (entry_id, None, None),
        PromptObservationEffect::NotifyAndLease,
        observed_at,
    )
}

pub fn observe_hook_prompt_by_tmux_with_prompt_id_at(
    provider: &str,
    tmux_session_name: &str,
    prompt: &str,
    prompt_id: Option<&str>,
    observed_at: DateTime<Utc>,
) -> PromptObservation {
    observe_prompt_candidates_by_tmux_inner(
        provider,
        tmux_session_name,
        &[prompt.to_string()],
        (None, prompt_id.map(ClaudePromptId::HookSubmit), None),
        PromptObservationEffect::NotifyAndLease,
        observed_at,
    )
}

pub fn observe_prompt_by_tmux_with_row_ids_at(
    provider: &str,
    tmux_session_name: &str,
    prompt: &str,
    entry_id: Option<&str>,
    prompt_id: Option<&str>,
    observed_at: DateTime<Utc>,
) -> PromptObservation {
    observe_prompt_candidates_by_tmux_inner(
        provider,
        tmux_session_name,
        &[prompt.to_string()],
        (entry_id, prompt_id.map(ClaudePromptId::TranscriptRow), None),
        PromptObservationEffect::NotifyAndLease,
        observed_at,
    )
}

pub fn record_external_input_relay_lease(
    provider: &str,
    tmux_session_name: &str,
    channel_id: Option<u64>,
) {
    record_external_input_turn_lease(
        provider,
        tmux_session_name,
        ExternalInputRelayLease::unassigned(channel_id),
    );
}

pub fn clear_external_input_relay_lease(
    provider: &str,
    tmux_session_name: &str,
    channel_id: u64,
) -> bool {
    clear_scoped_external_input_relay_lease(provider, tmux_session_name, channel_id, |_| true)
}

#[cfg(test)]
pub(crate) mod unit_fixtures {
    use super::*;

    pub(crate) fn observe_prompt_by_provider_session_with_prompt_id_at(
        provider: &str,
        provider_session_id: &str,
        prompt: &str,
        prompt_id: Option<&str>,
        observed_at: DateTime<Utc>,
    ) -> PromptObservation {
        let tmux_session_name = resolve_tmux_session_name(provider, provider_session_id)
            .unwrap_or_else(|| provider_session_id.trim().to_string());
        observe_hook_prompt_by_tmux_with_prompt_id_at(
            provider,
            &tmux_session_name,
            prompt,
            prompt_id,
            observed_at,
        )
    }

    pub(crate) fn with_external_input_relay_lease_if_matches<R, E>(
        provider: &str,
        tmux_session_name: &str,
        channel_id: u64,
        expected: Option<&ExternalInputRelayLease>,
        operation: impl FnOnce() -> Result<R, E>,
    ) -> Option<Result<R, E>> {
        let mut result = None;
        clear_scoped_external_input_relay_lease(provider, tmux_session_name, channel_id, |lease| {
            if Some(lease) != expected {
                return false;
            }
            let outcome = operation();
            let success = outcome.is_ok();
            result = Some(outcome);
            success
        });
        result
    }
}
