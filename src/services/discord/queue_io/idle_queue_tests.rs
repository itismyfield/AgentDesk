use super::*;

struct EnvReset(Option<std::ffi::OsString>);

impl Drop for EnvReset {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

fn pending_record(
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> super::super::tui_direct_pending_start::TuiDirectPendingStart {
    super::super::tui_direct_pending_start::TuiDirectPendingStart {
        hosted_source: None,
        hosted_source_checked: false,
        provider: provider.as_str().to_string(),
        channel_id: channel_id.get(),
        tmux_session_name: format!("tmux-{}", channel_id.get()),
        prompt_text: "/loop tick".to_string(),
        anchor_message_id: 9_333_300,
        lease_relay_owner: "bridge_adapter".to_string(),
        lease_runtime_kind: Some("claude_tui".to_string()),
        lease_turn_id: None,
        lease_session_key: None,
        generation: 0,
        created_at_ms: 0,
        observed_at_ms: 0,
        state: super::super::tui_direct_pending_start::PendingStartState::Waiting,
        attempt_count: super::super::tui_direct_pending_start::PENDING_START_MAX_CLAIM_ATTEMPTS,
        captured_source: None,
        native_turn_id: None,
    }
}

fn user_intervention(id: u64, text: &str) -> Intervention {
    Intervention {
        author_id: UserId::new(id),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: text.to_string(),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

async fn yield_backstop_tasks() {
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
}

/// #3005: the finalize-completed immediate path must skip the 2s
/// INITIAL_DELAY pre-sleep on the first attempt, while every other caller
/// keeps the full delay (restart-window spin guard). The INITIAL_DELAY
/// constant itself must remain 2s — only the immediate flag bypasses it.
#[test]
fn immediate_once_skips_initial_presleep() {
    assert_eq!(
        deferred_idle_queue_initial_presleep(true),
        std::time::Duration::ZERO,
        "finalize-completed immediate path must not pre-sleep"
    );
    assert_eq!(
        deferred_idle_queue_initial_presleep(false),
        DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY,
        "non-immediate callers keep the full INITIAL_DELAY"
    );
    // Guard against silently lowering the shared constant (issue rule).
    assert_eq!(
        DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY,
        std::time::Duration::from_secs(2)
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn deferred_kickoff_coalesces_per_channel_while_task_is_live() {
    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_024_280);

    schedule_deferred_idle_queue_kickoff(
        shared.clone(),
        provider.clone(),
        channel_id,
        "coalesce-test",
    );
    schedule_deferred_idle_queue_kickoff(shared.clone(), provider, channel_id, "coalesce-test");

    assert_eq!(
        shared
            .restart
            .deferred_hook_backlog
            .load(std::sync::atomic::Ordering::Relaxed),
        1,
        "duplicate deferred kicks for one channel must share one live task"
    );
    assert!(
        shared
            .restart
            .deferred_hook_channels
            .contains_key(&channel_id),
        "the live per-channel guard must remain registered while the task is sleeping"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn coalesced_immediate_kick_notifies_existing_slow_task() {
    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_024_281);
    let notify = Arc::new(BackstopSlot::new());
    shared
        .restart
        .deferred_hook_channels
        .insert(channel_id, notify.clone());

    schedule_deferred_idle_queue_kickoff_immediate(
        shared,
        provider,
        channel_id,
        "coalesced-immediate-test",
    );

    tokio::time::timeout(std::time::Duration::from_millis(1), notify.wake.notified())
        .await
        .expect("immediate coalesce should wake the existing task");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_held_queue_does_not_schedule_its_own_retry() {
    let _root = scoped_runtime_root();
    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(4_048_201);
    let message = MessageId::new(4_048_202);
    shared
        .mailbox(channel)
        .replace_queue(
            vec![user_intervention(message.get(), "still held")],
            queue_persistence_context(&shared, &provider, channel),
        )
        .await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let _hook = set_idle_queue_kick_hook_for_tests(Arc::new(move |_, _, at, _| {
        let tx = tx.clone();
        Box::pin(async move {
            if at != channel {
                return None;
            }
            tx.send(()).unwrap();
            Some(IdleQueueKickoffChannelOutcome { started: false })
        })
    }));
    schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider.clone(),
        channel,
        "edge",
    );
    rx.recv().await.unwrap();
    tokio::time::advance(std::time::Duration::from_secs(121)).await;
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(
        mailbox_snapshot(&shared, channel).await.intervention_queue[0].message_id,
        message
    );
    schedule_deferred_idle_queue_kickoff_immediate(shared, provider, channel, "source_released");
    rx.recv().await.unwrap();
}

#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "current_thread")]
async fn hosted_tui_followup_busy_retry_release_then_enqueue_redelivers_active_message_4107() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let tmp = tempfile::tempdir().expect("temp runtime root");
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", tmp.path()) };

    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_107_300);
    let user_msg = MessageId::new(4_107_301);
    let owner = UserId::new(4_107_302);

    assert!(
        mailbox_try_start_turn(
            &shared,
            channel_id,
            Arc::new(CancelToken::new()),
            owner,
            user_msg,
        )
        .await,
        "hosted-TUI pre-submit path starts as the active message first"
    );

    let finish = mailbox_finish_turn(&shared, &provider, channel_id).await;
    assert!(
        !finish.has_pending,
        "release happens before retry enqueue, so the active guard cannot refuse self-requeue"
    );

    let kick_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hook_calls = kick_calls.clone();
    let _hook =
        set_idle_queue_kick_hook_for_tests(Arc::new(move |shared, provider, channel, reason| {
            let hook_calls = hook_calls.clone();
            Box::pin(async move {
                if channel != channel_id {
                    return None;
                }
                hook_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                assert_eq!(reason, "post_enqueue_idle_snapshot");
                let taken = shared
                    .mailbox(channel)
                    .take_next_soft(queue_persistence_context(&shared, &provider, channel))
                    .await;
                let intervention = taken
                    .intervention
                    .expect("busy retry should remain queued for redispatch");
                assert_eq!(intervention.message_id, user_msg);
                let started = mailbox_try_start_turn(
                    &shared,
                    channel,
                    Arc::new(CancelToken::new()),
                    intervention.author_id,
                    intervention.message_id,
                )
                .await;
                assert!(started, "post-enqueue kick must redispatch the retry");
                Some(IdleQueueKickoffChannelOutcome { started })
            })
        }));

    let enqueue = mailbox_enqueue_intervention(
        &shared,
        &provider,
        channel_id,
        user_intervention(user_msg.get(), "retry after hosted TUI busy pre-submit"),
    )
    .await;
    assert!(enqueue.enqueued);
    assert_eq!(
        mailbox_snapshot(&shared, channel_id)
            .await
            .intervention_queue
            .len(),
        1,
        "same message id must be durably queued after release"
    );

    yield_backstop_tasks().await;
    assert_eq!(
        kick_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "retry enqueue must schedule one redispatch kick"
    );
    let snapshot = mailbox_snapshot(&shared, channel_id).await;
    assert_eq!(snapshot.active_user_message_id, Some(user_msg));
    assert!(
        snapshot.intervention_queue.is_empty(),
        "redispatch consumes the retry queue entry"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn transition_lock_release_kicks_immediately_without_backstop() {
    let _root = scoped_runtime_root();
    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(4_794_210);
    let message = MessageId::new(4_794_211);
    let p = queue_persistence_context(&shared, &provider, channel);
    shared
        .mailbox(channel)
        .replace_queue(vec![user_intervention(message.get(), "held")], p)
        .await;
    let held = shared.session_transition_locks.lock(channel);
    let guard = held.clone().lock_owned().await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let _hook = set_idle_queue_kick_hook_for_tests(Arc::new(move |shared, provider, at, _| {
        let tx = tx.clone();
        Box::pin(async move {
            if at != channel {
                return None;
            }
            let taken = shared
                .mailbox(at)
                .take_next_soft(queue_persistence_context(&shared, &provider, at))
                .await;
            let msg = taken.intervention.unwrap().message_id;
            let accepted = shared
                .mailbox(at)
                .abandon_pending_dispatch_if_lease_matches(
                    msg,
                    taken.dispatch_lease.unwrap(),
                    queue_persistence_context(&shared, &provider, at),
                )
                .await;
            assert!(accepted);
            tx.send(msg).unwrap();
            Some(IdleQueueKickoffChannelOutcome { started: true })
        })
    }));
    for _ in 0..3 {
        schedule_race_loss_requeue_post_enqueue_idle_recheck(
            shared.clone(),
            provider.clone(),
            channel,
        );
    }
    yield_backstop_tasks().await;
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(
        mailbox_snapshot(&shared, channel).await.intervention_queue[0].message_id,
        message
    );
    let before = tokio::time::Instant::now();
    drop(guard);
    let contender = held.try_lock_owned().ok();
    drop(contender);
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_millis(20), rx.recv())
            .await
            .unwrap(),
        Some(message)
    );
    assert_eq!(tokio::time::Instant::now(), before);
    assert!(
        mailbox_snapshot(&shared, channel)
            .await
            .intervention_queue
            .is_empty()
    );
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

// Sync test + explicit block_on: the std-mutex test-env guards live only in
// this sync scope and never span an await, so no await_holding_lock allow is
// needed (#3034 ratchet stays frozen at its baseline).
#[test]
fn abandoned_presence_auto_reconcile_releases_idle_queue_gate_but_keeps_durable_record() {
    let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let tmp = tempfile::tempdir().expect("temp runtime root");
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", tmp.path()) };

    super::super::tui_direct_pending_start::reset_present_for_tests();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    rt.block_on(async {
            let shared = make_shared_data_for_tests();
            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(3_333_300);
            shared
                .mailbox(channel_id)
                .replace_queue(
                    vec![user_intervention(3_333_301, "queued after abandoned claim")],
                    queue_persistence_context(&shared, &provider, channel_id),
                )
                .await;

            let record = pending_record(&provider, channel_id);
            super::super::tui_direct_pending_start::persist(&record).unwrap();
            assert!(
                super::super::tui_direct_pending_start::pending_synthetic_start_present(
                    provider.as_str(),
                    channel_id.get(),
                ),
                "the retained pending-start presence starts out blocking the idle queue"
            );
            let snapshot = mailbox_snapshot(&shared, channel_id).await;
            assert!(
                idle_queue_snapshot_has_kickable_backlog(&shared, &provider, channel_id, &snapshot),
                "#3691: abandoned retry-exhausted presence must self-clear so the queued item is kickable"
            );
            assert!(
                !super::super::tui_direct_pending_start::pending_synthetic_start_present(
                    provider.as_str(),
                    channel_id.get(),
                ),
                "#3691: only the in-memory presence is cleared"
            );
            assert!(
                super::super::tui_direct_pending_start::pending_synthetic_start_abandoned(
                    provider.as_str(),
                    channel_id.get(),
                ),
                "the durable record remains retained for restart retry; only the in-memory gate is cleared"
            );
        });

    super::super::tui_direct_pending_start::reset_present_for_tests();
}

/// #4270 — env-lock + temp runtime root held inside a struct so the guard
/// is not a local binding across `.await` (keeps the repo-wide
/// `await_holding_lock` allow ratchet flat; same pattern as
/// `queue_marker.rs::ScopedRuntimeRoot`).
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

fn scoped_runtime_root() -> ScopedRuntimeRoot {
    let lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let prev = std::env::var_os("AGENTDESK_ROOT_DIR");
    let temp = tempfile::tempdir().expect("temp runtime root");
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

#[tokio::test(flavor = "current_thread")]
async fn busy_promotion_leaves_the_same_head_until_ready() {
    let _root = scoped_runtime_root();
    let mut shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(4_270_200);
    let message = MessageId::new(4_270_201);
    Arc::get_mut(&mut shared)
        .unwrap()
        .router_ports
        .promote_readiness_blocked = |_, _, _| Box::pin(async { true });
    shared
        .mailbox(channel)
        .replace_queue(
            vec![user_intervention(message.get(), "busy")],
            queue_persistence_context(&shared, &provider, channel),
        )
        .await;
    for _ in 0..3 {
        let guard = shared
            .session_transition_locks
            .lock(channel)
            .lock_owned()
            .await;
        let blocked = super::super::queue_dispatch::mailbox_take_next_automatic_under_transition(
            &shared, &provider, channel, guard,
        )
        .await;
        assert!(blocked.intervention.is_none());
        let snapshot = mailbox_snapshot(&shared, channel).await;
        assert_eq!(snapshot.pending_user_dispatch, None);
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert_eq!(snapshot.intervention_queue[0].message_id, message);
    }
}

/// #4270 pin #4 — TUI Idle transition: once the promote gate has re-preserved
/// the follow-up at the queue front (production defer sequence), the
/// watcher-idle drain (soft-take → claim) dispatches it EXACTLY once and
/// empties the queue.
#[tokio::test(flavor = "current_thread")]
async fn idle_drain_after_promote_defer_dispatches_exactly_once_4270() {
    let _root = scoped_runtime_root();

    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_270_400);
    let user_msg = MessageId::new(4_270_401);
    let owner = UserId::new(4_270_402);

    with_post_enqueue_idle_queue_kick_suppressed(mailbox_enqueue_intervention(
        &shared,
        &provider,
        channel_id,
        user_intervention(user_msg.get(), "deferred until TUI idle"),
    ))
    .await;
    let taken = shared
        .mailbox(channel_id)
        .take_next_soft(queue_persistence_context(&shared, &provider, channel_id))
        .await;
    let intervention = taken.intervention.expect("promote once");
    let dispatch_lease = taken
        .dispatch_lease
        .expect("the soft promote must hand back its dispatch lease");
    let restored =
        mailbox_restore_dequeued_head(&shared, &provider, channel_id, intervention, dispatch_lease)
            .await;
    assert!(
        restored.enqueued,
        "the promote gate's lease-authorized restore must re-preserve the follow-up \
             (refusal={:?})",
        restored.refusal_reason
    );

    // Watcher-idle drain: the TUI reached Idle, so the drain soft-takes and
    // claims. It must start exactly once and leave the queue empty.
    let drain = shared
        .mailbox(channel_id)
        .take_next_soft(queue_persistence_context(&shared, &provider, channel_id))
        .await;
    let drained = drain
        .intervention
        .expect("idle drain re-promotes the preserved follow-up");
    let started = mailbox_try_start_turn(
        &shared,
        channel_id,
        Arc::new(CancelToken::new()),
        owner,
        drained.message_id,
    )
    .await;
    assert!(started, "on TUI Idle the follow-up claims exactly once");
    let snapshot = mailbox_snapshot(&shared, channel_id).await;
    assert_eq!(snapshot.active_user_message_id, Some(user_msg));
    assert!(
        snapshot.intervention_queue.is_empty(),
        "the idle dispatch consumes the single queued follow-up"
    );
}
