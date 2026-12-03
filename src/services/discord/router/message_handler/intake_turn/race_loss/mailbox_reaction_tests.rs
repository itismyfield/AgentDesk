use super::*;

struct ScopedRuntimeRoot {
    _lock: std::sync::MutexGuard<'static, ()>,
    _temp: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
}

impl Drop for ScopedRuntimeRoot {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

fn scoped_runtime_root() -> ScopedRuntimeRoot {
    let lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
    let temp = tempfile::tempdir().expect("temp runtime root");
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    ScopedRuntimeRoot {
        _lock: lock,
        _temp: temp,
        previous,
    }
}

fn user_intervention(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(id),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "race loss mailbox repair".to_string(),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn busy_result_warns_without_claiming_queue_reaction() {
    use crate::services::discord::router::intake_gate::busy_inject::test_support::open_gate;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(455_400_000_000_084);
    let message = MessageId::new(455_400_000_000_085);
    let generation = 71;
    let original: crate::services::turn_orchestrator::PendingQueueItem =
        serde_json::from_value(serde_json::json!({
            "author_id": 7,
            "message_id": message.get(),
            "queued_generation": generation,
            "text": "private queue input",
        }))
        .unwrap();
    let originals = [original.clone(), original];
    shared.mailboxes.insert_unreachable_for_test(channel);
    crate::logging::test_capture::pin_callsite_interest();

    for (_gate, error, reason) in [
        (
            Some(open_gate(channel.get())),
            "NotSent(private busy error)",
            "busy_inject_queue_lookup_failed",
        ),
        (None, "private busy error", "busy_inject_result_not_routed"),
    ] {
        let output = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .without_time()
            .with_writer(std::sync::Mutex::new(output.reopen().unwrap()))
            .finish();
        await_within(
            super::super::super::busy_retry::note_busy_result(
                &shared,
                &ProviderKind::Claude,
                channel,
                &originals,
                &[],
                &Err(error.to_owned()),
            )
            .with_subscriber(subscriber),
            WAIT_CAP,
        )
        .await;

        assert!(!shared.turn_view_reconciler.ops().iter().any(|op| op.add));
        let logs = std::fs::read_to_string(output.path()).unwrap();
        assert_eq!(logs.lines().count(), 1, "{reason}: {logs:?}");
        assert!(logs.trim_start().starts_with("WARN "), "{logs}");
        for field in [
            format!("reason=\"{reason}\""),
            format!("channel_id={}", channel.get()),
            format!("message_id={}", message.get()),
            format!("queued_generation={generation}"),
        ] {
            assert!(logs.contains(&field), "missing {field}: {logs}");
        }
        assert!(!logs.contains("private queue input"), "{logs}");
        assert!(!logs.contains("private busy error"), "{logs}");
    }
}

