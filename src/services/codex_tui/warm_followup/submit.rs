use super::*;

#[cfg(unix)]
pub fn settle_submit(
    tmux_session_name: &str,
    outcome: CodexFollowupPromptSubmitOutcome,
    rollout_path: &Path,
    rollout_len_before_submit: u64,
    prompt: &str,
    report_channel_id: Option<u64>,
) -> Option<CodexWarmFollowupOutcome> {
    let rollout_len = || {
        std::fs::metadata(rollout_path)
            .ok()
            .map(|metadata| metadata.len())
    };
    let settled = match outcome {
        CodexFollowupPromptSubmitOutcome::Submitted => {
            crate::services::codex_tui::execution_end::producer::warm_bound(
                report_channel_id,
                tmux_session_name,
            );
            return None;
        }
        CodexFollowupPromptSubmitOutcome::NotSubmitted { error } => {
            if !pre_enter_failure_allows_fallback(rollout_len_before_submit, rollout_len()) {
                return Some(CodexWarmFollowupOutcome::Terminal(Err(format!(
                    "Codex TUI warm follow-up failed before Enter but rollout advanced; refusing replay: {error}"
                ))));
            }
            crate::services::tui_prompt_dedupe::remove_discord_originated_prompt(
                ProviderKind::Codex.as_str(),
                tmux_session_name,
                prompt,
            );
            let reason = CodexWarmFallbackReason::SubmitFailed;
            log_fallback(
                tmux_session_name,
                reason,
                &format!("prompt delivery failed before Enter: {error}"),
            );
            CodexWarmFollowupOutcome::Fallback(reason)
        }
        CodexFollowupPromptSubmitOutcome::Cancelled => CodexWarmFollowupOutcome::Terminal(Ok(())),
        CodexFollowupPromptSubmitOutcome::Unconfirmed { error, snapshot } => {
            tracing::error!(
                tmux_session_name,
                error,
                tmux_pane_alive = snapshot.tmux_pane_alive,
                capture_available = snapshot.capture_available,
                composer_marker_detected = snapshot.prompt_marker_detected,
                "Codex TUI warm follow-up submit unconfirmed; refusing cold replay"
            );
            CodexWarmFollowupOutcome::Terminal(Err(error))
        }
        CodexFollowupPromptSubmitOutcome::Refused { run } => {
            CodexWarmFollowupOutcome::Terminal(Err(host_input::LEGACY_INPUT.refusal(&run)))
        }
    };
    Some(settled)
}

/// Settles one submit for the warm follow-up test mounted in the discord-layer test host.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use crate::services::codex_tui::execution_end::attempt;

    use crate::services::tui_o::store::codex_end::{self, CodexEnd, ContextSnapshot, EndBasis};

    pub fn install_clear_end(channel: u64, pane: &str) -> CodexEnd {
        use crate::services::tui_o::shadow::SourceId;
        let root = crate::config::runtime_root().unwrap();
        let old_nonce = "a".repeat(32);
        let now = chrono::Utc::now();
        let provider_root = root.join("codex");
        let context = ContextSnapshot {
            schema: 1,
            provider: "codex".into(),
            created_at: now,
            execution_nonce: old_nonce.clone(),
            tmux_session: pane.to_owned(),
            channel_id: Some(channel),
            owner_runtime_root: root.display().to_string(),
            host: Some("warm-test".into()),
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: Some(provider_root.clone()),
            first_prompt_digest: None,
            source_policy: Some("shadow".into()),
        };
        let end = CodexEnd {
            end_id: "warm-clear-end".into(),
            channel,
            provider: "codex".into(),
            tmux_session: pane.to_owned(),
            execution_nonce: old_nonce,
            host: "warm-test".into(),
            owner_runtime_root: root.display().to_string(),
            provider_root: provider_root.clone(),
            source: SourceId {
                session_id: "old-source".into(),
                path: provider_root.join("old-source.jsonl"),
                dev: 1,
                ino: 2,
            },
            binding_seq: 1,
            captured_at: now,
            ended_at: now,
            basis: EndBasis::ExplicitClear,
            context,
            successor: None,
        };
        codex_end::append(&root, &end).unwrap();
        crate::services::session_host::with_tmux_source_authority(pane, |authority| {
            let epoch = attempt::generation(channel, authority);
            assert!(attempt::install_ticket(
                channel,
                authority,
                epoch,
                &end.end_id
            ));
        });
        end
    }
}

#[cfg(all(test, unix))]
#[path = "verified_warm_tests.rs"]
mod verified_warm_tests;
