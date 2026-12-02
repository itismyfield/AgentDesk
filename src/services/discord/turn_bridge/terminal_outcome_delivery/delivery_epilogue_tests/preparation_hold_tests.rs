#![cfg(unix)]
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::guarded_outcome;
use crate::services::claude_tui::host_input::{SpyGuard, SpyState};
use crate::services::claude_tui::input::submission::tests::{frame_renderer as renderer, screen};
use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding};

#[tokio::test(flavor = "current_thread")]
async fn a2_cleanup_refusal_then_success_delivers_once_without_requeue() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0);
    let path = driver._temp.path().join("transient.jsonl");
    std::fs::write(&path, "").unwrap();
    let session = format!("a2-transient-{}", uuid::Uuid::new_v4());
    let frame = "[User: test]\ntransient admission";
    driver.inflight.tmux_session_name = Some(session.clone());
    driver.inflight.session_id = Some("transient-sid".into());
    driver.inflight.output_path = Some(path.display().to_string());
    driver.inflight.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
    driver.inflight.user_text = frame.into();
    let cap = inflight::install_managed_submission_boundary(
        &mut driver.inflight,
        &crate::services::turn_host::TurnHost::Tmux,
    )
    .unwrap();
    inflight::clear_inflight_state(&ProviderKind::Claude, driver.inflight.channel_id);
    inflight::save_inflight_state_create_new(&driver.inflight).unwrap();
    tui_prompt_dedupe::register_tmux_runtime_binding(
        &session,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    crate::services::claude_tui::readiness::test_support::pre_source(&session, &path);
    let view = crate::services::claude_tui::input::submission::tests::view;
    let empty = view("", false);
    let mut captures = std::collections::VecDeque::from([Some(view("person draft", false))]);
    captures.extend(std::iter::repeat_n(Some(empty.clone()), 40));
    let spy = SpyGuard::install(SpyState {
        captures,
        ..SpyState::default()
    });
    // The managed attempt reads and types through tmux; Enter records the prompt as Claude does.
    let tmux = crate::services::claude_tui::input::submission::tests::ScriptedTmux::new(&empty);
    let receipt = serde_json::json!({"type":"user", "sessionId":"transient-sid", "message":{"content":frame}});
    tmux.on_enter(&path, &receipt.to_string());
    crate::services::claude_tui::composer_lock::guard_draft(
        &session,
        crate::services::claude_tui::composer_lock::DraftGuard::RecoveryRequired,
    );
    guarded_outcome::with_owner(Some(cap.observer()), || {
        crate::services::claude_tui::submission_fence::with_scope(Some(cap.fence()), || {
            assert!(
                crate::services::claude_tui::input::with_composer_cleanup_lock(
                    &session,
                    || panic!("protected cleanup must not run")
                )
                .is_none()
            );
            assert!(
                cap.preparation_hold().is_some(),
                "the ignored cleanup rejection is recorded"
            );
            crate::services::claude_tui::input::send_prompt_with_readiness(
                &session,
                frame,
                crate::services::claude_tui::input::PromptReadinessKind::FreshTurn,
                Some(&crate::services::provider::CancelToken::new()),
            )
            .unwrap();
            let (sender, _rx) = std::sync::mpsc::channel();
            crate::services::claude::emit_claude_tui_watcher_handoff(
                &sender,
                path.to_str().unwrap(),
                &session,
                &path,
            );
            cap.observer().receipt_finished(&session);
        });
    });
    assert!(
        cap.preparation_hold().is_none(),
        "successful submit clears a transient admission refusal"
    );
    assert!(cap.exact_user_receipt());
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    assert!(!spy.calls().iter().any(|c| c.as_str() == "keys:Enter"));
    drop((spy, tmux));
    let (mut ctx, mut state) = driver.parts();
    ctx.watcher_delivery_pin = None;
    state.user_text_owned = frame.into();
    let output = run_terminal_outcome_delivery(ctx, state).await;
    assert!(output.bridge_should_emit_completion && output.status_panel_terminal_committed);
    assert_eq!(
        driver.completed_publications(),
        1,
        "one accepted attempt delivers once"
    );
    assert!(
        crate::services::discord::mailbox_snapshot(
            &driver.shared,
            ChannelId::new(driver.inflight.channel_id)
        )
        .await
        .intervention_queue
        .is_empty(),
        "accepted input is not requeued"
    );
    tui_prompt_dedupe::clear_tmux_runtime_binding(&session);
}
