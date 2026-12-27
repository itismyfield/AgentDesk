use super::extract::{Decision, decide_observation};
use super::*;

pub(super) type ObservationIds<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>);

pub(super) fn observe_inner(
    provider: &str,
    tmux_session_name: &str,
    prompt: &str,
    (entry_id, prompt_id, native_turn): ObservationIds<'_>,
    observed_at: DateTime<Utc>,
    hosted_source: Option<hosted_source::HostedSourcePin>,
) -> PromptObservation {
    let Some(key) = PromptKey::valid(provider, tmux_session_name) else {
        return PromptObservation::Ignored;
    };
    let prompt = prompt.trim();
    if prompt.is_empty()
        || is_synthetic_tui_user_prompt_for_provider(&key.provider, prompt)
        || (is_discord_relayed_user_prompt(prompt)
            && !is_user_prefixed_subagent_notification_machine_event(prompt))
    {
        return PromptObservation::Ignored;
    }
    let entry_id = entry_id.map(str::trim).filter(|value| !value.is_empty());
    let prompt_id = prompt_id.map(str::trim).filter(|id| !id.is_empty());
    let native_turn = native_turn.map(str::trim).filter(|turn| !turn.is_empty());
    match claim_injected_steer(&key, prompt, native_turn) {
        Some(Claim::Deferred) => return PromptObservation::InjectedDeferred,
        Some(Claim::Joined { first }) => {
            if let Some(entry_id) = entry_id {
                live_state().record_relayed_entry(&key, entry_id);
            }
            if first {
                live_state().take_or_record_recent(&key, prompt);
            }
            return PromptObservation::InjectedSteer;
        }
        Some(Claim::HandedBefore) => return PromptObservation::SuppressedRecentDuplicate,
        Some(Claim::Handed) | None => {}
    }
    let task = is_start_anchored_task_notification_prompt(prompt);
    let mut generation = SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED;
    let mut hook_prompt_id = None;
    let mut steer_echo = false;
    let result = if task {
        PromptObservation::PublishedTaskNotification
    } else {
        if entry_id.is_some_and(|id| relayed_entry_id_already_seen(&key, id)) {
            return PromptObservation::SuppressedReplayedEntry;
        }
        let local_only = classify_local_only_slash_control(prompt).is_some();
        match decide_observation(&key, prompt, entry_id, native_turn, local_only) {
            Decision::Joined { echo: false } => return PromptObservation::JoinedNativeTurn,
            Decision::Joined { echo: true } => {
                steer_echo = true;
                PromptObservation::JoinedNativeTurn
            }
            Decision::SuppressedRecent => return PromptObservation::SuppressedRecentDuplicate,
            Decision::Own { observation } => {
                generation = observation;
                hook_prompt_id = prompt_id.filter(|_| !local_only).map(str::to_owned);
                PromptObservation::PublishedSshDirect
            }
        }
    };
    let _ = OBSERVED_PROMPTS.send(ObservedTuiPrompt {
        provider: key.provider,
        tmux_session_name: key.key,
        prompt: prompt.to_owned(),
        source_event_id: entry_id.map(str::to_owned),
        observed_at,
        ssh_direct_observation_generation: generation,
        hook_prompt_id,
        native_turn_id: native_turn.filter(|_| !task).map(str::to_owned),
        steer_echo,
        hosted_source,
    });
    result
}

#[cfg(any(test, feature = "test-support"))]
#[path = "tests/observation.rs"]
mod fixtures;
#[cfg(any(test, feature = "test-support"))]
pub use fixtures::*;
