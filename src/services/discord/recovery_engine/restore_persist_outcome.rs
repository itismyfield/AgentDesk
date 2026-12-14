//! Persist-outcome handling for restart-path inflight recovery.
//!
//! Behavior-preserving extraction from `restore_inflight.rs`: resolve Codex TUI
//! rollout fallbacks and handle guarded persist outcomes before watcher spawn.

use super::*;
use crate::services::session_host::with_tmux_source_authority;
use adk_base::domain::failure_policy::{Failure, resolve};

pub(super) enum RestorePersistOutcome {
    UseOutputPath(String),
    SkipWatcher,
}

pub(super) fn restore_codex_rollout_output_path(
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    output_path: String,
) -> RestorePersistOutcome {
    // #2795 — codex_tui writes its rollout transcript directly to
    // `~/.codex/sessions/...`; the inflight's stored `output_path` is
    // the AgentDesk-side relay JSONL which may not exist on disk yet
    // when dcserver quick-exits mid-turn (e.g. agent ran deploy from
    // inside its own turn). Without a falling-back lookup the
    // `metadata` check below silently fails and recovery never spawns
    // a watcher, leaving the live codex pane permanently un-relayed.
    // Resolve the actual rollout via the inflight `session_id` and
    // persist the corrected path so subsequent restarts also find it.
    let mut output_path = output_path;
    let canary = crate::services::codex_tui::canary::CANARY_TMUX;
    let channel_requires_proof = state.channel_id
        == crate::services::codex_tui::canary::CANARY_CHANNEL
        && crate::services::tui_prompt_dedupe::codex_verified_requires_proof(canary);
    let requires_proof = channel_requires_proof
        || state
            .tmux_session_name
            .as_deref()
            .is_some_and(crate::services::tui_prompt_dedupe::codex_verified_requires_proof);
    if channel_requires_proof && state.tmux_session_name.as_deref() != Some(canary) {
        return skip_watcher(
            provider,
            state,
            "canary_session_unproved",
            Failure::IntegrityUnproved,
        );
    }
    if requires_proof
        && std::fs::metadata(&output_path).is_ok()
        && !verified_restore_output_allowed(state, &output_path)
    {
        return skip_watcher(
            provider,
            state,
            "recorded_source_unproved",
            Failure::IntegrityUnproved,
        );
    }
    if std::fs::metadata(&output_path).is_err()
        && matches!(
            state.runtime_kind,
            Some(crate::services::agent_protocol::RuntimeHandoffKind::CodexTui)
        )
    {
        if let Some(session_id) = state.session_id.as_deref() {
            if let Some(rollout) =
                crate::services::codex_tui::rollout_tail::find_rollout_by_session_id(session_id)
            {
                let rollout_str = rollout.display().to_string();
                if requires_proof && !verified_restore_output_allowed(state, &rollout_str) {
                    return skip_watcher(
                        provider,
                        state,
                        "fallback_source_unproved",
                        Failure::IntegrityUnproved,
                    );
                }
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ↻ recovery: codex rollout fallback for channel {} — {} → {}",
                    state.channel_id,
                    output_path,
                    rollout_str
                );
                let persist_outcome =
                    inflight::persist_recovery_output_path_if_matches_identity_locked(
                        provider,
                        state.channel_id,
                        &inflight::InflightTurnIdentity::from_state(state),
                        rollout_str.clone(),
                    );
                match persist_outcome {
                    inflight::GuardedSaveOutcome::Saved => {
                        output_path = rollout_str;
                    }
                    inflight::GuardedSaveOutcome::SuccessorOwned
                    | inflight::GuardedSaveOutcome::RowAbsent => {
                        return skip_watcher(
                            provider,
                            state,
                            "superseded_scan",
                            Failure::IsolatedItem,
                        );
                    }
                    inflight::GuardedSaveOutcome::AuthorityPinned
                    | inflight::GuardedSaveOutcome::Unnameable => {
                        return skip_watcher(
                            provider,
                            state,
                            "authority_unproved",
                            Failure::IntegrityUnproved,
                        );
                    }
                    inflight::GuardedSaveOutcome::IoError if requires_proof => {
                        return skip_watcher(
                            provider,
                            state,
                            "source_persist_failed",
                            Failure::IntegrityUnproved,
                        );
                    }
                    inflight::GuardedSaveOutcome::IoError => {
                        // Durable state is unknown after an I/O error. Keep the
                        // previous best-effort restore behavior so a live rollout
                        // can still regain relay coverage from memory.
                        tracing::warn!(
                            provider = %provider.as_str(),
                            channel_id = state.channel_id,
                            stale_user_msg_id = state.user_msg_id,
                            stale_output_path = %output_path,
                            recovered_output_path = %rollout_str,
                            persist_outcome = ?persist_outcome,
                            "recovery restore could not persist Codex rollout fallback; proceeding best-effort with in-memory output path"
                        );
                        output_path = rollout_str;
                    }
                }
            }
        }
    }

    if requires_proof && !verified_restore_output_allowed(state, &output_path) {
        return skip_watcher(
            provider,
            state,
            "source_unproved",
            Failure::IntegrityUnproved,
        );
    }
    RestorePersistOutcome::UseOutputPath(output_path)
}

fn skip_watcher(
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    reason: &'static str,
    failure: Failure,
) -> RestorePersistOutcome {
    resolve(failure, |alarm| {
        tracing::warn!(
            provider = provider.as_str(),
            channel_id = state.channel_id,
            reason,
            ?alarm,
            "recovery did not attach the Codex rollout watcher"
        )
    });
    RestorePersistOutcome::SkipWatcher
}

fn verified_restore_output_allowed(state: &inflight::InflightTurnState, path: &str) -> bool {
    let Some(tmux) = state.tmux_session_name.as_deref() else {
        return false;
    };
    with_tmux_source_authority(tmux, |authority| {
        use crate::services::tui_prompt_dedupe as dedupe;
        if !dedupe::codex_verified_channel_allowed_under_source_authority(
            authority,
            state.channel_id,
        ) {
            return false;
        }
        let Some(binding) =
            dedupe::runtime_binding_for_tmux_session_under_source_authority(authority)
        else {
            return false;
        };
        (binding.output_path == path || binding.relay_output_path.as_deref() == Some(path))
            && dedupe::codex_verified_source_allowed_under_source_authority(
                authority,
                &binding.output_path,
                state.session_id.as_deref(),
            )
    })
}

#[cfg(any(test, feature = "test-support"))]
pub use test_support::codex_restart_output_for_tests;

#[cfg(any(test, feature = "test-support"))]
mod test_support {
    use super::*;
    #[cfg(any(test, feature = "test-support"))]
    pub fn codex_restart_output_for_tests(
        tmux: &str,
        channel: u64,
        session_id: Option<String>,
        output_path: String,
    ) -> Option<String> {
        let mut state = inflight::InflightTurnState::new(
            ProviderKind::Codex,
            channel,
            None,
            1,
            2,
            3,
            String::new(),
            session_id,
            Some(tmux.to_string()),
            Some(output_path.clone()),
            None,
            0,
        );
        state.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::CodexTui);
        match restore_codex_rollout_output_path(&ProviderKind::Codex, &state, output_path) {
            RestorePersistOutcome::UseOutputPath(path) => Some(path),
            RestorePersistOutcome::SkipWatcher => None,
        }
    }
}
