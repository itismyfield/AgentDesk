use super::super::*;
use super::*;
use crate::services::codex_tui::host_input::spy::{SpyGuard, SpyState};

const UPDATE_PANE: &str = "  Update available · 0.160.0 → 9.9.9\n\
  Release notes: https://github.com/openai/codex/releases/latest\n\
› 1. Update now (runs `npm install -g @openai/codex`)\n\
  2. Skip\n\
  3. Skip until next version\n\
  enter continue · esc skip";
const STATUS: &str = "gpt-6.1-sol · Fast off · Context 100% left";

#[test]
fn startup_update_modal_blocks_readiness_steering_and_submit_without_keys() {
    let without_composer = UPDATE_PANE.to_string();
    let above_composer = format!("{UPDATE_PANE}\n›\n{STATUS}");
    for pane in [&without_composer, &above_composer] {
        let guard = SpyGuard::install(SpyState {
            captures: vec![Some(pane.clone()); 4].into(),
            ..SpyState::default()
        });
        let snapshot = prompt_readiness_snapshot("startup-update");
        assert!(!snapshot_allows_warm_followup_submit(&snapshot));
        let outcome = submit_codex_followup_prompt("startup-update", "follow-up", None);
        assert!(matches!(
            outcome,
            CodexFollowupPromptSubmitOutcome::NotSubmitted { .. }
        ));
        assert_eq!(guard.0.borrow().sends, 0, "{:?}", guard.calls());
    }
    for header in [
        "Update available · 0.160.0 → 9.9.9",
        "Update now (runs `npm install -g @openai/codex`)",
        "Skip until next version",
    ] {
        let pane = format!("{header}\n›\n{STATUS}");
        assert!(pane_has_codex_interactive_modal_in_pane(&pane));
        assert!(!pane_looks_ready_for_codex_prompt(&pane));
        assert!(!pane_looks_ready_for_codex_prompt_with_ansi(&pane));
    }
    let mut stale_composer = PromptReadinessSnapshot {
        composer_marker_detected: true,
        prompt_draft_detected: false,
        tmux_pane_alive: true,
        capture_available: true,
        pane_tail: UPDATE_PANE.to_string(),
    };
    assert!(!snapshot_allows_warm_followup_submit(&stale_composer));
    stale_composer.pane_tail.clear();
    assert!(snapshot_allows_warm_followup_submit(&stale_composer));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readiness_wait_preserves_visible_user_draft() {
    use crate::config::{TestEnvVarGuard, test_env_lock::acquire_shared_test_env_lock};

    let _shared = acquire_shared_test_env_lock();
    let draft = CODEX_TUI_READY_PANE.replace("▌            ", "human draft ▌");
    for warm_followup in ["0", "1"] {
        let _mode = TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_CODEX_TUI_WARM_FOLLOWUP",
            warm_followup.as_ref(),
        );
        for (pane, has_draft) in [(draft.as_str(), true), (CODEX_TUI_READY_PANE, false)] {
            let session = format!("codex-readiness-draft-{}", uuid::Uuid::new_v4());
            let spy = SpyGuard::install(SpyState {
                captures: vec![Some(pane.to_string()); 8].into(),
                ..SpyState::default()
            });
            let snapshot = prompt_readiness_snapshot(&session);
            assert!(snapshot.capture_available && snapshot.composer_marker_detected);
            assert_eq!(snapshot.prompt_draft_detected, has_draft);
            record_rollout_composer_ready(&session);
            let result = wait_until_codex_tui_input_ready(
                &session,
                PromptReadinessKind::PostTurnHandoff,
                None,
            );
            if has_draft {
                let error = result.expect_err("a visible user draft must block readiness");
                assert!(is_prompt_ready_timeout_error(&error), "{error}");
            } else {
                result.expect("an empty composer must be ready");
            }
            assert_eq!(spy.0.borrow().sends, 0, "{:?}", spy.calls());
        }
    }
}
