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
    observation::observe_inner(
        provider,
        tmux_session_name,
        &[prompt.to_string()],
        (entry_id, None, None),
        observed_at,
        None,
    )
}

pub fn observe_codex_prompt_in_turn_at(
    tmux_session_name: &str,
    prompt: &str,
    entry_id: Option<&str>,
    native_turn: Option<&str>,
    observed_at: DateTime<Utc>,
) -> PromptObservation {
    observation::observe_inner(
        "codex",
        tmux_session_name,
        &[prompt.to_string()],
        (entry_id, None, native_turn),
        observed_at,
        None,
    )
}
