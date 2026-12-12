//! Inflight-state derivation helpers for recovery (#3479 item-2 split).
//!
//! Behavior-preserving extraction from `recovery_engine.rs`: the helpers that
//! derive recovery inputs from an `InflightTurnState` — the stale/interrupted
//! handoff message text, the ready-for-input probes, the worktree path/branch/
//! dispatch-id accessors, the worktree-info reconstruction (git + canonicalize),
//! and the spawn-cwd / session-worktree wiring that those feed. They depend only
//! on the parent module's re-exported types (`InflightTurnState`, `ProviderKind`,
//! `WorktreeInfo`, `DiscordSession`, `GitCommand`, …), pulled in via
//! `use super::*`, so this cluster lives in a leaf module. The handoff helper is
//! re-exported by the root module because `recovery_paths::restart` calls it; the
//! remaining members are re-imported so existing call sites stay byte-identical.

use super::*;

pub(super) enum RecoveryPayload<'a> {
    Text(&'a str),
    #[cfg(unix)]
    LiveExecutionEnded,
}

impl<'a, T: AsRef<str> + ?Sized> From<&'a T> for RecoveryPayload<'a> {
    fn from(text: &'a T) -> Self {
        Self::Text(text.as_ref())
    }
}

impl RecoveryPayload<'_> {
    pub(super) fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            #[cfg(unix)]
            Self::LiveExecutionEnded => "",
        }
    }

    pub(super) fn marker(
        &self,
        state: &inflight::InflightTurnState,
        owned: bool,
    ) -> Option<String> {
        match self {
            Self::Text(_) if !owned => None,
            #[cfg(unix)]
            Self::LiveExecutionEnded if state.restart_mode.is_none() => Some(
                "⚠️ 공급자 프로세스가 종료되어 진행 중이던 응답을 이어붙이지 못했습니다."
                    .to_owned(),
            ),
            _ => Some(interrupted_recovery_message(state, "")),
        }
    }
}

pub(super) fn interrupted_recovery_message(
    state: &inflight::InflightTurnState,
    saved_response: &str,
) -> String {
    state
        .restart_mode
        .map(|mode| super::turn_bridge::handoff_interrupted_message(mode, saved_response))
        .unwrap_or_else(|| stale_inflight_message(saved_response))
}

/// WARN-only trace (160-char response tail) — writes NOTHING to disk. The
/// durable full-response artifact for force-clears is
/// `recovery_paths::restart::persist_force_clear_report` (#3297 finding 3).
pub(in crate::services::discord) fn save_missing_session_handoff(
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    best_response: &str,
) {
    let partial = best_response.trim();
    let partial_summary = if partial.is_empty() {
        "partial response unavailable".to_string()
    } else {
        tail_with_ellipsis(partial, 160)
    };
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::warn!(
        "  [{ts}] ⚠ recovery: suppressed auto post-restart handoff for channel {} (provider={}, user_msg_id={}, partial={})",
        state.channel_id,
        provider.as_str(),
        state.user_msg_id,
        partial_summary
    );
}

fn claude_tui_output_path_missing(state: &inflight::InflightTurnState) -> bool {
    crate::services::tui_turn_state::claude_tui_output_path_missing(
        state.runtime_kind,
        state.output_path.as_deref(),
    )
}

fn inflight_ready_for_input_without_tui_pane(
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    require_consumed: bool,
) -> Option<crate::services::tui_turn_state::TuiReadyState> {
    if claude_tui_output_path_missing(state) {
        return Some(crate::services::tui_turn_state::TuiReadyState::Unknown);
    }
    let output_path = state
        .output_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())?;
    crate::services::tui_turn_state::jsonl_ready_for_input(
        provider,
        state.runtime_kind,
        std::path::Path::new(output_path),
        require_consumed.then_some(state.last_offset),
    )
}

fn inflight_or_legacy_tmux_ready_from_structured_state(
    structured_state: Option<crate::services::tui_turn_state::TuiReadyState>,
    pane_fallback_ready: impl FnOnce() -> bool,
) -> bool {
    structured_state
        .map(crate::services::tui_turn_state::TuiReadyState::is_ready)
        .unwrap_or_else(pane_fallback_ready)
}

pub(super) fn inflight_or_legacy_tmux_ready_for_input(
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    tmux_session_name: &str,
    require_consumed: bool,
) -> bool {
    let structured_state =
        inflight_ready_for_input_without_tui_pane(provider, state, require_consumed);
    inflight_or_legacy_tmux_ready_from_structured_state(structured_state, || {
        crate::services::provider::tmux_session_fallback_ready_for_input(
            tmux_session_name,
            provider,
            state.runtime_kind,
        )
        .is_some_and(crate::services::pane_readiness::FallbackPaneReadiness::is_ready)
    })
}

fn recovery_worktree_path(state: &inflight::InflightTurnState) -> Option<&str> {
    state
        .worktree_path
        .as_deref()
        .filter(|path| !path.trim().is_empty())
}

fn recovery_worktree_branch(state: &inflight::InflightTurnState) -> Option<&str> {
    state
        .worktree_branch
        .as_deref()
        .map(str::trim)
        .filter(|branch| !branch.is_empty())
}

fn recovery_dispatch_id(state: &inflight::InflightTurnState) -> Option<&str> {
    state
        .dispatch_id
        .as_deref()
        .map(str::trim)
        .filter(|dispatch_id| !dispatch_id.is_empty())
}

pub(super) fn recovery_output_path_with_tmux_fallback(
    state: &inflight::InflightTurnState,
    fallback_output: String,
) -> Option<String> {
    if state.routine_presentation.process_thread.is_some() {
        return None;
    }
    state
        .output_path
        .clone()
        .filter(|path| !path.is_empty())
        .or_else(|| (!fallback_output.is_empty()).then_some(fallback_output))
}

pub(super) fn restore_tmux_session_name(
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
) -> Option<String> {
    if state.routine_presentation.process_thread.is_some() {
        return None;
    }
    state.tmux_session_name.clone().or_else(|| {
        state
            .channel_name
            .as_ref()
            .map(|name| provider.build_tmux_session_name(name))
    })
}

pub(super) fn restart_report_output_path(
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
) -> Option<String> {
    if state.routine_presentation.process_thread.is_some() {
        return None;
    }
    state
        .output_path
        .clone()
        .filter(|path| !path.is_empty())
        .or_else(|| {
            state.channel_name.as_ref().map(|name| {
                crate::services::discord::turn_bridge::tmux_runtime_paths(
                    &provider.build_tmux_session_name(name),
                )
                .0
            })
        })
}

pub(super) fn recovery_tmux_session_name(
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
) -> Option<String> {
    if state.routine_presentation.process_thread.is_some() {
        return None;
    }
    state
        .tmux_session_name
        .as_deref()
        .or_else(|| state.channel_name.as_deref())
        .map(|name| {
            if name.starts_with(&format!(
                "{}-",
                crate::domain::provider::naming::tmux_session_prefix()
            )) {
                name.to_string()
            } else {
                provider.build_tmux_session_name(name)
            }
        })
}

fn recovery_requires_worktree_context(state: &inflight::InflightTurnState) -> bool {
    recovery_worktree_branch(state).is_some()
        || state
            .base_commit
            .as_deref()
            .is_some_and(|commit| !commit.trim().is_empty())
}

fn recovery_git_stdout(repo_path: &str, args: &[&str]) -> Option<String> {
    let output = GitCommand::new()
        .repo(repo_path)
        .args(args)
        .run_output()
        .ok()?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        return None;
    }
    Some(stdout)
}

fn recovery_worktree_original_path(worktree_path: &str) -> Option<String> {
    let git_common_dir = recovery_git_stdout(worktree_path, &["rev-parse", "--git-common-dir"])?;
    let common_dir = {
        let candidate = std::path::PathBuf::from(&git_common_dir);
        if candidate.is_absolute() {
            candidate
        } else {
            std::path::Path::new(worktree_path).join(candidate)
        }
    };
    let canonical = std::fs::canonicalize(common_dir).ok()?;
    canonical.parent()?.to_str().map(str::to_string)
}

fn recovery_worktree_info(state: &inflight::InflightTurnState) -> Option<WorktreeInfo> {
    let worktree_path = recovery_worktree_path(state)?;
    if !std::path::Path::new(worktree_path).is_dir() {
        return None;
    }

    let branch_name = recovery_worktree_branch(state)
        .map(str::to_string)
        .or_else(|| recovery_git_stdout(worktree_path, &["branch", "--show-current"]))?;
    let original_path = recovery_worktree_original_path(worktree_path)?;

    Some(WorktreeInfo {
        original_path,
        worktree_path: worktree_path.to_string(),
        branch_name,
    })
}

pub(super) fn restore_recovered_session_worktree(
    session: &mut DiscordSession,
    state: &inflight::InflightTurnState,
) {
    if let Some(worktree) = recovery_worktree_info(state) {
        if session.current_path.is_none() {
            session.current_path = Some(worktree.worktree_path.clone());
        }
        session.worktree = Some(worktree);
    }
}

pub(super) fn recovery_spawn_adk_cwd(
    state: &inflight::InflightTurnState,
    persisted_session_path: Option<String>,
) -> Result<Option<String>, String> {
    if let Some(worktree_path) = recovery_worktree_path(state) {
        if std::path::Path::new(worktree_path).is_dir() {
            return Ok(Some(worktree_path.to_string()));
        }
        return Err(format!(
            "recovery blocked: inflight worktree missing for channel {}: {}",
            state.channel_id, worktree_path
        ));
    }

    if recovery_requires_worktree_context(state) {
        let dispatch_suffix = recovery_dispatch_id(state)
            .map(|dispatch_id| format!(" (dispatch {dispatch_id})"))
            .unwrap_or_default();
        return Err(format!(
            "recovery blocked: inflight worktree state missing for channel {}{}",
            state.channel_id, dispatch_suffix
        ));
    }

    Ok(persisted_session_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_ready_state_skips_pane_fallback_evaluation() {
        assert!(inflight_or_legacy_tmux_ready_from_structured_state(
            Some(crate::services::tui_turn_state::TuiReadyState::Ready),
            || panic!("structured readiness must not probe pane fallback"),
        ));
    }

    #[test]
    fn claude_tui_without_runtime_output_path_stays_not_ready() {
        let mut state = inflight::InflightTurnState::new(
            ProviderKind::Claude,
            4_997_001,
            None,
            1,
            2,
            3,
            "pending ClaudeTui runtime handoff".to_string(),
            None,
            Some("AgentDesk-claude-4997".to_string()),
            None,
            Some("/runtime/input.fifo".to_string()),
            0,
        );
        state.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
        assert_eq!(
            inflight_ready_for_input_without_tui_pane(&ProviderKind::Claude, &state, true),
            Some(crate::services::tui_turn_state::TuiReadyState::Unknown)
        );
        assert!(
            !inflight_or_legacy_tmux_ready_from_structured_state(
                inflight_ready_for_input_without_tui_pane(&ProviderKind::Claude, &state, true),
                || true,
            ),
            "missing ClaudeTui runtime output must override a ready pane fallback"
        );
    }
}
