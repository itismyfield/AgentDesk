#[cfg(test)]
#[path = "tui_followup/busy_refusal_reply_tests.rs"]
mod busy_refusal_reply_tests;
#[path = "tui_followup/nameless_gate.rs"]
mod nameless_gate;
pub(in crate::services::discord) use nameless_gate::hosted_tui_promote_readiness_blocked;

use super::*;

pub(super) const CLAUDE_TUI_BUSY_FOLLOWUP_NOTICE: &str = "⚠ Claude TUI가 아직 이전 터미널 턴을 처리 중이라 이 메시지를 주입하지 않았습니다. 현재 응답이 끝난 뒤 다시 보내 주세요.";
pub(super) const CLAUDE_TUI_BUSY_FOLLOWUP_ALREADY_QUEUED_NOTICE: &str =
    "📬 이 메시지는 이미 큐에 들어가 있어 추가 적재하지 않았습니다. 큐 결과를 기다려 주세요.";
pub(super) const CLAUDE_TUI_BUSY_FOLLOWUP_ALREADY_ACTIVE_NOTICE: &str =
    "📬 이 메시지는 이미 처리 중이라 추가 적재하지 않았습니다. 현재 결과를 기다려 주세요.";
pub(super) const CLAUDE_TUI_BUSY_FOLLOWUP_DEDUP_NOTICE: &str =
    "📬 방금 동일한 메시지가 큐에 적재되어 중복으로 무시했습니다. 큐 결과를 기다려 주세요.";
pub(super) const CLAUDE_TUI_BUSY_FOLLOWUP_QUEUE_UNREACHABLE_NOTICE: &str =
    "⚠ 내부 처리 큐에 접근하지 못해 이 메시지를 적재하지 못했습니다. 잠시 후 다시 보내 주세요.";
mod busy_notice;
pub(super) use busy_notice::claude_tui_busy_followup_refusal_notice;

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) static HOSTED_TUI_PROMOTE_BUSY_HOOK_FOR_TESTS: std::sync::Mutex<
    Option<bool>,
> = std::sync::Mutex::new(None);

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) struct HostedTuiPromoteBusyHookResetForTests;

#[cfg(any(test, feature = "test-support"))]
impl Drop for HostedTuiPromoteBusyHookResetForTests {
    fn drop(&mut self) {
        *HOSTED_TUI_PROMOTE_BUSY_HOOK_FOR_TESTS
            .lock()
            .expect("hosted tui promote busy hook lock") = None;
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) fn set_hosted_tui_promote_busy_for_tests(
    busy: bool,
) -> HostedTuiPromoteBusyHookResetForTests {
    *HOSTED_TUI_PROMOTE_BUSY_HOOK_FOR_TESTS
        .lock()
        .expect("hosted tui promote busy hook lock") = Some(busy);
    HostedTuiPromoteBusyHookResetForTests
}

/// #4270 A — live-dispatch promote defer: the composite the
/// `DiscordGateway::dispatch_queued_turn` gate runs when
/// [`hosted_tui_promote_readiness_blocked`] says the hosted TUI is busy. The
/// caller (finalize epilogue) already soft-took `intervention` off the queue;
/// put it straight back at the FRONT (order + merged identity preserved; the
/// front-requeue consumes the dispatch reservation/marker) BEFORE any teardown
/// (📬/➕ marker drain, merged queued-card deletion, turn-view ⏳ flip), so the
/// user keeps the steady `📬 Queued` view with zero churn. Only the slow (60s)
/// fail-open backstop is armed — the watcher-idle re-drain delivers the fast
/// edge on TUI Idle. Returns `true` when deferred (caller must return `Ok`:
/// the epilogue's success branch is a no-op after the reservation was
/// consumed, while its `Err` branch would re-arm the fast ~2s kickoff — the
/// exact spin #4270 removes).
pub(in crate::services::discord) async fn defer_promoted_dispatch_if_hosted_tui_busy(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    intervention: &crate::services::turn_orchestrator::Intervention,
    dispatch_lease: Arc<crate::services::turn_orchestrator::DispatchLease>,
) -> bool {
    if !hosted_tui_promote_readiness_blocked(shared, provider, channel_id).await {
        return false;
    }
    // A parked input still goes back to the queue front, but no backstop re-drives it;
    // automatic progression passes over it from then on.
    use super::super::super::busy_followup_retry_store::{RetryClass, input_class};
    let busy_retry_capped = input_class(provider, channel_id, intervention) == RetryClass::Parked;
    let restored = super::super::super::mailbox_restore_dequeued_head(
        shared,
        provider,
        channel_id,
        intervention.clone(),
        dispatch_lease,
    )
    .await;
    if !restored.enqueued {
        tracing::error!(
            provider = provider.as_str(),
            channel_id = channel_id.get(),
            refusal_reason = restored
                .refusal_reason
                .map(|reason| reason.as_str())
                .unwrap_or("none"),
            persistence_error = restored.persistence_error.as_deref().unwrap_or("none"),
            "hosted TUI promote defer rejected dequeued-head restore"
        );
        return false;
    }
    if !busy_retry_capped {
        super::super::super::arm_slow_idle_queue_backstop_if_queue_nonempty(
            shared,
            provider,
            channel_id,
            "hosted_tui_busy_pre_drain_defer",
        )
        .await;
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] 📬 #4270 promote gate: hosted TUI busy — queued turn re-preserved at queue front without teardown (channel {}, msg {})",
        channel_id,
        intervention.message_id
    );
    true
}

/// Restore a dequeued hosted-TUI follow-up at the queue front.
///
/// The item was the earliest dispatchable soft intervention before the busy
/// pre-submit failure. Front restoration preserves its position relative to
/// interventions that arrived later; a tail enqueue would reverse FIFO order.
#[allow(clippy::too_many_arguments)]
pub(super) async fn enqueue_busy_tui_followup_for_retry(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    request_owner: serenity::UserId,
    user_msg_id: serenity::MessageId,
    user_text: &str,
    preserve_on_cancel: bool,
    reply_context: Option<String>,
    has_reply_boundary: bool,
    merge_consecutive: bool,
    pending_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> MailboxEnqueueOutcome {
    super::super::super::mailbox_requeue_intervention_front(
        shared,
        provider,
        channel_id,
        build_race_requeued_intervention(
            request_owner,
            user_msg_id,
            user_text,
            preserve_on_cancel,
            reply_context,
            has_reply_boundary,
            merge_consecutive,
            pending_uploads,
        ),
    )
    .await
}

#[cfg(test)]
mod busy_retry_fifo_tests {
    use super::*;

    struct RuntimeRootGuard(Option<std::ffi::OsString>);

    impl Drop for RuntimeRootGuard {
        fn drop(&mut self) {
            unsafe {
                match self.0.take() {
                    Some(value) => std::env::set_var("AGENTDESK_ROOT_DIR", value),
                    None => std::env::remove_var("AGENTDESK_ROOT_DIR"),
                }
            }
        }
    }

    fn intervention(author: u64, message: u64, text: &str, author_is_bot: bool) -> Intervention {
        let mut intervention = build_race_requeued_intervention(
            serenity::UserId::new(author),
            serenity::MessageId::new(message),
            text,
            false,
            None,
            false,
            false,
            Vec::new(),
        );
        intervention.author_is_bot = author_is_bot;
        intervention
    }

    // SAFETY: holds shared_test_env_lock across await to serialize the
    // AGENTDESK_ROOT_DIR mutation (RuntimeRootGuard tempdir) against parallel
    // tests. Test-only; the guard is a process-wide test serializer that cannot
    // deadlock a live task. Releasing it before the mailbox awaits would let a
    // concurrent test stomp the runtime root while this one is mid-flight.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread")]
    async fn busy_retry_restores_dequeued_head_without_reversing_fifo_4795() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let temp = tempfile::tempdir().expect("temporary runtime root");
        let _root_guard = RuntimeRootGuard(std::env::var_os("AGENTDESK_ROOT_DIR"));
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };

        let shared = make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = serenity::ChannelId::new(4_795_100);
        let first = intervention(4_795_101, 4_795_111, "human A", false);
        let second = intervention(4_795_102, 4_795_112, "bot B", true);
        let persistence =
            crate::services::discord::queue_persistence_context(&shared, &provider, channel_id);
        shared
            .mailbox(channel_id)
            .replace_queue(vec![first.clone(), second.clone()], persistence.clone())
            .await;

        let dequeued = shared
            .mailbox(channel_id)
            .take_next_soft(persistence.clone())
            .await
            .intervention
            .expect("A is dequeued first");
        assert_eq!(dequeued.message_id, first.message_id);
        let _ = crate::services::discord::mailbox_clear_pending_dispatch_reservation(
            &shared,
            &provider,
            channel_id,
            dequeued.message_id,
        )
        .await;

        let retry = enqueue_busy_tui_followup_for_retry(
            &shared,
            &provider,
            channel_id,
            dequeued.author_id,
            dequeued.message_id,
            &dequeued.text,
            dequeued.preserve_on_cancel(),
            dequeued.reply_context,
            dequeued.has_reply_boundary,
            dequeued.merge_consecutive,
            dequeued.pending_uploads,
        )
        .await;
        assert!(retry.enqueued, "busy retry is restored at the queue front");

        let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel_id).await;
        let order: Vec<_> = snapshot
            .intervention_queue
            .iter()
            .map(|item| item.message_id)
            .collect();
        assert_eq!(order, vec![first.message_id, second.message_id]);
        assert!(!snapshot.intervention_queue[0].author_is_bot);
        assert!(snapshot.intervention_queue[1].author_is_bot);

        let retried_first = shared
            .mailbox(channel_id)
            .take_next_soft(persistence.clone())
            .await
            .intervention
            .expect("A retries before B");
        let _ = crate::services::discord::mailbox_abandon_pending_dispatch(
            &shared,
            &provider,
            channel_id,
            retried_first.message_id,
        )
        .await;
        let later_second = shared
            .mailbox(channel_id)
            .take_next_soft(persistence.clone())
            .await
            .intervention
            .expect("B remains second");
        assert_eq!(retried_first.message_id, first.message_id);
        assert_eq!(later_second.message_id, second.message_id);
        let _ = crate::services::discord::mailbox_abandon_pending_dispatch(
            &shared,
            &provider,
            channel_id,
            later_second.message_id,
        )
        .await;

        shared
            .mailbox(channel_id)
            .replace_queue(vec![first.clone(), second.clone()], persistence.clone())
            .await;
        let normal_first = shared
            .mailbox(channel_id)
            .take_next_soft(persistence.clone())
            .await
            .intervention
            .expect("normal FIFO returns A");
        let _ = crate::services::discord::mailbox_abandon_pending_dispatch(
            &shared,
            &provider,
            channel_id,
            normal_first.message_id,
        )
        .await;
        let normal_second = shared
            .mailbox(channel_id)
            .take_next_soft(persistence)
            .await
            .intervention
            .expect("normal FIFO returns B");
        assert_eq!(normal_first.message_id, first.message_id);
        assert_eq!(normal_second.message_id, second.message_id);
    }

    #[test]
    fn busy_retry_treats_pending_or_active_source_as_already_processing_4797() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let temp = tempfile::tempdir().expect("temporary runtime root");
        let _root_guard = RuntimeRootGuard(std::env::var_os("AGENTDESK_ROOT_DIR"));
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");

        runtime.block_on(async {
            let shared = make_shared_data_for_tests();
            let provider = ProviderKind::Claude;
            let channel_id = serenity::ChannelId::new(4_797_301);
            let first = intervention(4_797_302, 4_797_303, "pending A", false);
            let persistence =
                crate::services::discord::queue_persistence_context(&shared, &provider, channel_id);
            shared
                .mailbox(channel_id)
                .replace_queue(vec![first.clone()], persistence.clone())
                .await;
            let dequeued = shared
                .mailbox(channel_id)
                .take_next_soft(persistence)
                .await
                .intervention
                .expect("A is pending dispatch");

            let retry = enqueue_busy_tui_followup_for_retry(
                &shared,
                &provider,
                channel_id,
                dequeued.author_id,
                dequeued.message_id,
                &dequeued.text,
                dequeued.preserve_on_cancel(),
                dequeued.reply_context,
                dequeued.has_reply_boundary,
                dequeued.merge_consecutive,
                dequeued.pending_uploads,
            )
            .await;

            assert!(!retry.enqueued);
            assert_eq!(
                retry.refusal_reason,
                Some(
                    crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdPendingOrActive
                )
            );
            assert!(super::super::busy_retry::present_or_accepted(&retry));
            let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel_id).await;
            assert!(snapshot.intervention_queue.is_empty());
            assert_eq!(snapshot.pending_user_dispatch, Some(first.message_id));
        });
    }
}

#[cfg(unix)]
pub(super) async fn apply_tui_busy_enqueue_refusal(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    provider: &crate::services::provider::ProviderKind,
    (channel_id, user_msg_id, placeholder_msg_id): (ChannelId, MessageId, Option<MessageId>),
    session_retry_context: Option<
        &crate::services::discord::router::turn_start::FormattedSessionRetryContext,
    >,
    wip_warning: Option<&str>,
    refusal_reason: Option<crate::services::turn_orchestrator::EnqueueRefusalReason>,
) {
    put_back_session_retry_context(
        shared,
        channel_id,
        session_retry_context,
        refusal_reason.map(|reason| reason.as_str()),
    )
    .await;
    put_back_turn_end_wip_warning(
        shared,
        provider,
        channel_id,
        wip_warning,
        refusal_reason.map(|reason| reason.as_str()),
    )
    .await;
    let notice = claude_tui_busy_followup_refusal_notice(refusal_reason);
    let Some(placeholder_msg_id) = placeholder_msg_id else {
        // Without a placeholder the dropped input still learns why, as a reply to it.
        let _ = crate::services::discord::outbound::serenity_reference::send_referenced_lifecycle_notice(
            http.clone(),
            shared.clone(),
            channel_id,
            user_msg_id,
            notice,
            format!("busy-refusal:{}", user_msg_id.get()),
            "busy_followup_refusal".into(),
        )
        .await;
        return;
    };
    let _ = super::super::super::http::edit_channel_message(
        http,
        channel_id,
        placeholder_msg_id,
        notice,
    )
    .await;
}
