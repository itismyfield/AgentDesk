use super::*;

impl SharedData {
    pub(crate) fn queue_fixture_parts(&self) -> (&ChannelMailboxRegistry, &str) {
        (&self.mailboxes, &self.token_hash)
    }
}

struct ScopedRuntimeRoot {
    _lock: std::sync::MutexGuard<'static, ()>,
    _temp: tempfile::TempDir,
    prev: Option<std::ffi::OsString>,
}

impl Drop for ScopedRuntimeRoot {
    fn drop(&mut self) {
        unsafe {
            match self.prev.take() {
                Some(value) => std::env::set_var("AGENTDESK_ROOT_DIR", value),
                None => std::env::remove_var("AGENTDESK_ROOT_DIR"),
            }
        }
    }
}

#[must_use]
fn scoped_runtime_root() -> ScopedRuntimeRoot {
    let lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let prev = std::env::var_os("AGENTDESK_ROOT_DIR");
    let temp = tempfile::tempdir().expect("create temp runtime dir for feedback test");
    unsafe {
        std::env::set_var(
            "AGENTDESK_ROOT_DIR",
            temp.path().to_str().expect("temp path must be valid utf-8"),
        );
    }
    ScopedRuntimeRoot {
        _lock: lock,
        _temp: temp,
        prev,
    }
}

fn queue_exit_intervention(message_id: MessageId) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id,
        queued_generation: 91,
        source_message_ids: vec![message_id],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "queued text".to_string(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[tokio::test]
async fn apply_queue_exit_feedback_adds_feedback_reaction_through_reconciler() {
    let _root = scoped_runtime_root();
    let shared = make_shared_data_for_tests();
    let _ = shared
        .http
        .cached_bot_token
        .set("Bot test-token".to_string());
    let channel_id = ChannelId::new(100_000_000_000_231);
    let cases = [
        (
            MessageId::new(100_000_000_000_232),
            QueueExitKind::Cancelled,
        ),
        (MessageId::new(100_000_000_000_233), QueueExitKind::Expired),
        (
            MessageId::new(100_000_000_000_234),
            QueueExitKind::Superseded,
        ),
        (MessageId::new(100_000_000_000_235), QueueExitKind::Overflow),
    ];

    for (message_id, kind) in cases {
        let event = QueueExitEvent {
            intervention: queue_exit_intervention(message_id),
            kind,
        };
        apply_queue_exit_feedback(&shared, channel_id, &[event]).await;
        let emoji = queue_exit_feedback_emoji(kind);

        assert!(
            shared.turn_view_reconciler.ops().iter().any(|op| {
                op.target.channel_id == channel_id
                    && op.target.message_id == message_id
                    && op.add
                    && op.emoji == emoji
            }),
            "{emoji} queue-exit feedback must route through the reconciler"
        );
    }
}
