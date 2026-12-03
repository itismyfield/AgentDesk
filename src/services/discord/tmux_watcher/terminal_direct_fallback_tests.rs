use super::*;

#[test]
fn committed_cleanup_preserves_tracking_until_delete_commits_4508() {
    use std::cell::Cell;

    use super::terminal_send::committed_placeholder_cleanup::reconcile_committed_placeholder_cleanup;
    use crate::services::discord::placeholder_cleanup::PlaceholderCleanupOutcome;

    fn run(
        outcome: Option<&PlaceholderCleanupOutcome>,
    ) -> (bool, Option<MessageId>, bool, String, bool) {
        let mut placeholder_msg_id = Some(MessageId::new(45_080_900));
        let mut restored = true;
        let mut last_edit_text = "streamed body".to_string();
        let orphan_dropped = Cell::new(false);
        let committed = reconcile_committed_placeholder_cleanup(
            outcome,
            &mut placeholder_msg_id,
            &mut restored,
            &mut last_edit_text,
            || orphan_dropped.set(true),
        );
        (
            committed,
            placeholder_msg_id,
            restored,
            last_edit_text,
            orphan_dropped.get(),
        )
    }

    let preserved = run(Some(&PlaceholderCleanupOutcome::failed(
        "transient delete failure",
    )));
    assert_eq!(
        preserved,
        (
            false,
            Some(MessageId::new(45_080_900)),
            true,
            "streamed body".to_string(),
            false,
        ),
        "uncommitted cleanup must retain local and durable orphan tracking"
    );

    for committed_outcome in [
        PlaceholderCleanupOutcome::Succeeded,
        PlaceholderCleanupOutcome::AlreadyGone,
    ] {
        assert_eq!(
            run(Some(&committed_outcome)),
            (true, None, false, String::new(), true),
            "committed delete is the sole authority to clear lifecycle tracking"
        );
    }
    assert!(!run(None).0);
}
