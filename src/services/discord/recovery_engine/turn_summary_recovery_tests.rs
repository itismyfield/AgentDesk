use super::super::*;
use crate::services::discord::turn_end_summary::tests::{Isolation, row};

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn actual_recovery_old_panel_edit_is_exercised_without_posting_a_terminal_summary() {
    let _isolation = Isolation::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let channel = 586_505;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let recorder = super::super::o_cut_recorder::start(channel).await;
    let mut state = row(channel, 0, "recovery-positive-panel");
    state.status_message_id = Some(101);
    assert_ne!(state.effective_finalizer_turn_id(), 0);
    let _ = complete_recovery_visible_turn(
        &recorder.http,
        &shared,
        &ProviderKind::Claude,
        &state,
        false,
        "turn_summary_recovery_positive_test",
    )
    .await;
    let mut writes = recorder.calls();
    writes.retain(|call| !call.route.starts_with("GET "));
    let [edit] = writes.as_slice() else {
        panic!("expected one old-panel edit and no summary POST: {writes:?}");
    };
    assert!(edit.route.starts_with("PATCH "));
    assert!(
        edit.route
            .ends_with(&format!("/channels/{channel}/messages/101"))
    );
    assert_eq!(
        edit.content.as_deref().unwrap().lines().next(),
        Some("-# ✅ 완료")
    );
}
